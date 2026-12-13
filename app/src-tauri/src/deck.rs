//! The deck webview: HTML decks (the user's or a colleague's Marp HTML, served by `mpc`) run in
//! a child webview of the main window, labelled `deck`, laid over the viewer area.
//!
//! - It has no capability (the capability names the `main` webview only) and the invoke handler
//!   refuses every app command from it (`nav::is_allowed_invoke`). Tauri's IPC script is still
//!   injected (it is the top frame of its own webview), but nothing answers it.
//! - It reports its slide without IPC: the script the `mpc` scheme injects requests
//!   `/__mpc/slide?n=<hash>` (`serve::slide_beacon`).
//! - It goes to a slide by `location.hash = '#n'` (`goto_script`, an integer only).
//! - Its navigation guard keeps it on `mpc`; external links open in the system browser.
//! - The main page reports the viewer's rectangle (`deck_bounds`); the webview is hidden when
//!   there is none (PDF mode, no deck, a dialog over the viewer).

use crate::nav;
use serde::Deserialize;
use std::sync::Mutex;
use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl};

/// The viewer area in the main page, in CSS pixels (`getBoundingClientRect`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ViewerRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The deck webview's bounds in logical pixels, relative to the window's client area (where
/// the main webview, which fills it, has its CSS origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Largest side accepted (logical pixels); anything bigger is a bogus report.
const MAX_SIDE: f64 = 100_000.0;

/// The webview bounds for a viewer rectangle: whole logical pixels, the origin clamped to the
/// window; None (hide) for an empty, absurd or non-finite rectangle.
pub fn webview_bounds(r: &ViewerRect) -> Option<Bounds> {
    let finite = [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite());
    if !finite || r.width > MAX_SIDE || r.height > MAX_SIDE {
        return None;
    }
    let (x, y, width, height) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    // Left of or above the window: the part inside it.
    let (width, height) = (width + x.min(0.0), height + y.min(0.0));
    let (x0, y0) = (x.max(0.0), y.max(0.0));
    (width >= 1.0 && height >= 1.0).then_some(Bounds { x: x0, y: y0, width, height })
}

/// The script that moves the deck to slide `n` (Marp's `#n` fragment). Only an integer gets in;
/// 0 is no slide.
pub fn goto_script(n: u32) -> Option<String> {
    (n >= 1).then(|| format!("location.hash = '#{n}'"))
}

#[derive(Default)]
struct Inner {
    webview: Option<Webview>,
    /// The deck page shown (without fragment); None: `about:blank`.
    url: Option<Url>,
    bounds: Option<Bounds>,
}

/// The deck webview and what it shows.
#[derive(Default)]
pub struct Deck(Mutex<Inner>);

fn without_fragment(u: &Url) -> Url {
    let mut u = u.clone();
    u.set_fragment(None);
    u
}

impl Inner {
    /// Where the webview shows: its bounds when it has a page and a place, else hidden (None).
    fn shown(&self) -> Option<Bounds> {
        self.url.as_ref().and(self.bounds)
    }

    /// The main page (re)started loading (a reload, F5): its deck slot is gone until the UI
    /// reports it again, so the deck view hides and unloads.
    fn main_page_loading(&mut self) {
        if let (Some(w), Some(_)) = (&self.webview, &self.url) {
            let _ = w.navigate("about:blank".parse().expect("about:blank"));
        }
        self.url = None;
        self.bounds = None;
        self.apply();
    }

    /// Shows the webview at its bounds when it has a page and a place, else hides it.
    fn apply(&self) {
        let Some(w) = &self.webview else { return };
        match self.shown() {
            Some(b) => {
                let _ = w.set_position(LogicalPosition::new(b.x, b.y));
                let _ = w.set_size(LogicalSize::new(b.width, b.height));
                let _ = w.show();
            }
            None => {
                let _ = w.hide();
            }
        }
    }

    fn goto(&self, slide: u32) {
        if let (Some(w), Some(_), Some(js)) = (&self.webview, &self.url, goto_script(slide)) {
            let _ = w.eval(js);
        }
    }
}

/// Opens an external http(s) link in the system browser (anything else is dropped).
fn open_external(app: &AppHandle, url: &Url) {
    use tauri_plugin_opener::OpenerExt;
    if nav::is_external(url) {
        let _ = app.opener().open_url(url.as_str(), None::<&str>);
    }
}

fn create(app: &AppHandle, url: &Url, bounds: Option<Bounds>) -> Result<Webview, String> {
    let window = app.get_window(nav::MAIN).ok_or("The main window is gone.")?;
    let (nav_app, popup_app) = (app.clone(), app.clone());
    let builder = WebviewBuilder::new(nav::DECK, WebviewUrl::CustomProtocol(url.clone()))
        .focused(false)
        .on_navigation(move |u| {
            if nav::is_allowed_deck_navigation(u) {
                return true;
            }
            eprintln!("M+Code: blocked the deck view from showing {u}");
            open_external(&nav_app, u);
            false
        })
        .on_new_window(move |u, _| {
            open_external(&popup_app, &u);
            NewWindowResponse::Deny
        });
    let b = bounds.unwrap_or(Bounds { x: 0.0, y: 0.0, width: 1.0, height: 1.0 });
    window
        .add_child(builder, LogicalPosition::new(b.x, b.y), LogicalSize::new(b.width, b.height))
        .map_err(|e| format!("Could not create the deck view: {e}"))
}

impl Deck {
    /// Shows the deck page `url` (an `mpc` URL) at `slide`; None shows nothing. The same page
    /// again only moves to `slide`.
    pub fn load(&self, app: &AppHandle, url: Option<&str>, slide: u32) -> Result<(), String> {
        let url = match url {
            Some(s) => {
                let u = Url::parse(s).map_err(|e| format!("Bad deck URL: {e}"))?;
                if !nav::is_deck_page(&u) {
                    return Err("Not a deck URL.".into());
                }
                Some(without_fragment(&u))
            }
            None => None,
        };
        let mut inner = self.0.lock().unwrap();
        match url {
            None => {
                if let Some(w) = &inner.webview {
                    if inner.url.is_some() {
                        let _ = w.navigate("about:blank".parse().expect("about:blank"));
                    }
                }
                inner.url = None;
            }
            Some(u) if inner.url.as_ref() == Some(&u) => inner.goto(slide),
            Some(u) => {
                let mut target = u.clone();
                if slide >= 1 {
                    target.set_fragment(Some(&slide.to_string()));
                }
                match &inner.webview {
                    Some(w) => w.navigate(target).map_err(|e| e.to_string())?,
                    None => {
                        let w = create(app, &target, inner.bounds)?;
                        inner.webview = Some(w);
                    }
                }
                inner.url = Some(u);
            }
        }
        inner.apply();
        Ok(())
    }

    /// Moves the shown deck to `slide`.
    pub fn goto(&self, slide: u32) {
        self.0.lock().unwrap().goto(slide);
    }

    /// The main page (re)started loading: hide and unload until its UI reports again.
    pub fn main_page_loading(&self) {
        self.0.lock().unwrap().main_page_loading();
    }

    /// Places the deck over `rect`; None (or an empty rectangle) hides it.
    pub fn set_bounds(&self, rect: Option<ViewerRect>) {
        let mut inner = self.0.lock().unwrap();
        inner.bounds = rect.as_ref().and_then(webview_bounds);
        inner.apply();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, width: f64, height: f64) -> ViewerRect {
        ViewerRect { x, y, width, height }
    }

    /// After a main-page reload the deck view stays hidden (and unloaded) until the new page
    /// reports a deck and a rectangle again.
    #[test]
    fn a_main_page_reload_hides_the_deck_until_reported_again() {
        let b = Bounds { x: 1.0, y: 2.0, width: 3.0, height: 4.0 };
        let mut i = Inner { url: Some("mpc://localhost/a.html".parse().unwrap()), bounds: Some(b), ..Default::default() };
        assert_eq!(i.shown(), Some(b));
        i.main_page_loading();
        assert_eq!(i.shown(), None);
        assert_eq!(i.url, None);
        assert_eq!(i.bounds, None);
        // The new page reports its rectangle first: still hidden until it loads a deck.
        i.bounds = Some(b);
        assert_eq!(i.shown(), None);
        i.url = Some("mpc://localhost/a.html".parse().unwrap());
        assert_eq!(i.shown(), Some(b));
    }

    #[test]
    fn viewer_rect_to_webview_bounds() {
        let b = |x, y, width, height| Some(Bounds { x, y, width, height });
        assert_eq!(webview_bounds(&r(261.0, 64.0, 640.0, 480.0)), b(261.0, 64.0, 640.0, 480.0));
        // Fractional CSS pixels: whole logical pixels.
        assert_eq!(webview_bounds(&r(260.6, 63.4, 639.5, 480.2)), b(261.0, 63.0, 640.0, 480.0));
        // An origin left of or above the window is clamped; the size shrinks by as much.
        assert_eq!(webview_bounds(&r(-10.0, -5.0, 100.0, 50.0)), b(0.0, 0.0, 90.0, 45.0));
        // Nothing to show: hidden.
        assert_eq!(webview_bounds(&r(0.0, 0.0, 0.0, 480.0)), None);
        assert_eq!(webview_bounds(&r(0.0, 0.0, 640.0, 0.4)), None);
        assert_eq!(webview_bounds(&r(-200.0, 0.0, 100.0, 50.0)), None);
        assert_eq!(webview_bounds(&r(0.0, 0.0, -5.0, 50.0)), None);
        assert_eq!(webview_bounds(&r(f64::NAN, 0.0, 10.0, 10.0)), None);
        assert_eq!(webview_bounds(&r(0.0, 0.0, f64::INFINITY, 10.0)), None);
        assert_eq!(webview_bounds(&r(0.0, 0.0, 1e9, 10.0)), None);
    }

    /// The script evaluated in the deck webview is built from an integer only (the command
    /// argument is a `u32`: anything else does not deserialize).
    #[test]
    fn goto_script_takes_an_integer_only() {
        assert_eq!(goto_script(3).as_deref(), Some("location.hash = '#3'"));
        assert_eq!(goto_script(12).as_deref(), Some("location.hash = '#12'"));
        assert_eq!(goto_script(0), None);
        assert!(serde_json::from_value::<u32>(serde_json::json!("3'; alert(1); '")).is_err());
        assert!(serde_json::from_value::<u32>(serde_json::json!(2.5)).is_err());
        assert!(serde_json::from_value::<u32>(serde_json::json!(-1)).is_err());
        assert_eq!(serde_json::from_value::<u32>(serde_json::json!(7)).unwrap(), 7);
    }

    /// A capability pattern (Tauri's are globs) that matches `label`.
    fn matches(pattern: &str, label: &str) -> bool {
        fn go(p: &[char], l: &[char]) -> bool {
            match p.split_first() {
                None => l.is_empty(),
                Some(('*', rest)) => (0..=l.len()).any(|i| go(rest, &l[i..])),
                Some(('?', rest)) => !l.is_empty() && go(rest, &l[1..]),
                // Character classes: assume they could match (be strict).
                Some(('[', _)) => true,
                Some((c, rest)) => l.first() == Some(c) && go(rest, &l[1..]),
            }
        }
        go(&pattern.chars().collect::<Vec<_>>(), &label.chars().collect::<Vec<_>>())
    }

    /// No capability reaches the deck webview: none names a window (a window entry covers every
    /// webview in it, the deck's included) and none names a webview pattern that matches `deck`.
    /// The main webview keeps its permissions, without the clipboard (written from Rust).
    #[test]
    fn capabilities_grant_nothing_to_the_deck() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let mut main_permissions = Vec::new();
        let mut files = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            files += 1;
            let cap: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let list = |k: &str| -> Vec<String> {
                cap.get(k).and_then(|v| v.as_array()).map(|a| a.iter().map(|x| x.as_str().unwrap().to_string()).collect()).unwrap_or_default()
            };
            assert!(list("windows").is_empty(), "{}: names windows {:?}", path.display(), list("windows"));
            let webviews = list("webviews");
            assert!(!webviews.is_empty(), "{}: no webviews (applies to nothing)", path.display());
            for w in &webviews {
                assert!(!matches(w, nav::DECK), "{}: {w:?} matches the deck webview", path.display());
            }
            assert!(cap.get("remote").is_none(), "{}: remote URLs", path.display());
            if webviews.iter().any(|w| matches(w, nav::MAIN)) {
                main_permissions.extend(cap["permissions"].as_array().unwrap().iter().map(|p| p.to_string()));
            }
        }
        assert!(files > 0);
        assert!(main_permissions.iter().any(|p| p.contains("core:default")), "{main_permissions:?}");
        assert!(main_permissions.iter().any(|p| p.contains("dialog:allow-open")), "{main_permissions:?}");
        assert!(!main_permissions.iter().any(|p| p.contains("clipboard")), "{main_permissions:?}");
        // The matcher itself.
        assert!(matches("*", "deck") && matches("d*", "deck") && matches("de?k", "deck") && !matches("main", "deck"));
    }
}
