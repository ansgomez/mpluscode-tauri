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

/// What the deck state drives: the deck webview (`Webview`), or a fake in tests.
pub trait View: Send + Sync + 'static {
    fn navigate(&self, url: Url);
    /// Shows the view at `b`.
    fn place(&self, b: Bounds);
    fn hide(&self);
    fn eval(&self, js: String);
}

impl View for Webview {
    fn navigate(&self, url: Url) {
        let _ = Webview::navigate(self, url);
    }
    fn place(&self, b: Bounds) {
        let _ = self.set_position(LogicalPosition::new(b.x, b.y));
        let _ = self.set_size(LogicalSize::new(b.width, b.height));
        let _ = self.show();
    }
    fn hide(&self) {
        let _ = Webview::hide(self);
    }
    fn eval(&self, js: String) {
        let _ = Webview::eval(self, js);
    }
}

fn blank() -> Url {
    "about:blank".parse().expect("about:blank")
}

struct Inner<V> {
    webview: Option<V>,
    /// The deck page shown (without fragment); None: `about:blank`.
    url: Option<Url>,
    bounds: Option<Bounds>,
    /// The main page's load count (`main_page_loading`): reports from an older page are dropped.
    epoch: u64,
}

impl<V> Default for Inner<V> {
    fn default() -> Self {
        Inner { webview: None, url: None, bounds: None, epoch: 0 }
    }
}

/// The deck webview and what it shows.
///
/// Locking: `state` is taken briefly, never across a wait for the main thread (creating the
/// webview waits for it, and the main thread's page-load hook takes `state`). `creating`
/// serialises loads that may create the webview; the main thread never takes it.
pub struct Deck<V: View = Webview> {
    state: Mutex<Inner<V>>,
    creating: Mutex<()>,
}

impl<V: View> Default for Deck<V> {
    fn default() -> Self {
        Deck { state: Mutex::new(Inner::default()), creating: Mutex::new(()) }
    }
}

fn without_fragment(u: &Url) -> Url {
    let mut u = u.clone();
    u.set_fragment(None);
    u
}

impl<V: View> Inner<V> {
    /// Where the webview shows: its bounds when it has a page and a place, else hidden (None).
    fn shown(&self) -> Option<Bounds> {
        self.url.as_ref().and(self.bounds)
    }

    /// The main page (re)started loading (a reload, F5): its deck slot is gone until the UI
    /// reports it again, so the deck view hides and unloads; reports from the old page no
    /// longer count.
    fn main_page_loading(&mut self) {
        if let (Some(w), Some(_)) = (&self.webview, &self.url) {
            w.navigate(blank());
        }
        self.url = None;
        self.bounds = None;
        self.epoch += 1;
        self.apply();
    }

    /// Shows the webview at its bounds when it has a page and a place, else hides it.
    fn apply(&self) {
        let Some(w) = &self.webview else { return };
        match self.shown() {
            Some(b) => w.place(b),
            None => w.hide(),
        }
    }

    fn goto(&self, slide: u32) {
        if let (Some(w), Some(_), Some(js)) = (&self.webview, &self.url, goto_script(slide)) {
            w.eval(js);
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

/// Creates the deck webview in the main window, showing `url` (waits for the main thread).
pub fn create(app: &AppHandle, url: &Url, bounds: Option<Bounds>) -> Result<Webview, String> {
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

impl<V: View> Deck<V> {
    fn st(&self) -> std::sync::MutexGuard<'_, Inner<V>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current main page's epoch (the page asks once at startup and sends it along).
    pub fn epoch(&self) -> u64 {
        self.st().epoch
    }

    /// Shows the deck page `url` (an `mpc` HTML page) at `slide`; None shows nothing. The same
    /// page again only moves to `slide`. `create` makes the webview the first time (it may wait
    /// for the main thread). A report from an older main page (`epoch`) is dropped.
    pub fn load(&self, epoch: u64, url: Option<&str>, slide: u32, create: impl FnOnce(&Url, Option<Bounds>) -> Result<V, String>) -> Result<(), String> {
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
        // One creation at a time (worker threads only; the main thread never takes this).
        let _creating = self.creating.lock().unwrap_or_else(|e| e.into_inner());
        let (u, target, bounds) = {
            let mut inner = self.st();
            if inner.epoch != epoch {
                return Ok(());
            }
            match url {
                None => {
                    if let (Some(w), Some(_)) = (&inner.webview, &inner.url) {
                        w.navigate(blank());
                    }
                    inner.url = None;
                    inner.apply();
                    return Ok(());
                }
                Some(u) if inner.url.as_ref() == Some(&u) => {
                    inner.goto(slide);
                    inner.apply();
                    return Ok(());
                }
                Some(u) => {
                    let mut target = u.clone();
                    if slide >= 1 {
                        target.set_fragment(Some(&slide.to_string()));
                    }
                    if let Some(w) = &inner.webview {
                        w.navigate(target);
                        inner.url = Some(u);
                        inner.apply();
                        return Ok(());
                    }
                    (u, target, inner.bounds)
                }
            }
        };
        // Created without the state lock: this waits for the main thread, whose page-load hook
        // takes that lock.
        let w = create(&target, bounds)?;
        let mut inner = self.st();
        if inner.epoch == epoch {
            inner.url = Some(u);
        } else {
            // The main page reloaded meanwhile: the new page has not asked for this deck.
            w.navigate(blank());
        }
        inner.webview = Some(w);
        inner.apply();
        Ok(())
    }

    /// Moves the shown deck to `slide`.
    pub fn goto(&self, slide: u32) {
        self.st().goto(slide);
    }

    /// The main page (re)started loading: hide and unload until its UI reports again.
    pub fn main_page_loading(&self) {
        self.st().main_page_loading();
    }

    /// Places the deck over `rect`; None (or an empty rectangle) hides it. A report from an
    /// older main page (`epoch`) is dropped.
    pub fn set_bounds(&self, epoch: u64, rect: Option<ViewerRect>) {
        let mut inner = self.st();
        if inner.epoch != epoch {
            return;
        }
        inner.bounds = rect.as_ref().and_then(webview_bounds);
        inner.apply();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    fn r(x: f64, y: f64, width: f64, height: f64) -> ViewerRect {
        ViewerRect { x, y, width, height }
    }

    /// After a main-page reload the deck view stays hidden (and unloaded) until the new page
    /// reports a deck and a rectangle again.
    #[test]
    fn a_main_page_reload_hides_the_deck_until_reported_again() {
        let b = Bounds { x: 1.0, y: 2.0, width: 3.0, height: 4.0 };
        let mut i: Inner<Fake> = Inner { url: Some("mpc://localhost/a.html".parse().unwrap()), bounds: Some(b), ..Default::default() };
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

    /// A fake deck view: records what it is told.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Vec<String>>>);
    impl Fake {
        fn log(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    impl View for Fake {
        fn navigate(&self, url: Url) {
            self.0.lock().unwrap().push(format!("navigate {url}"));
        }
        fn place(&self, b: Bounds) {
            self.0.lock().unwrap().push(format!("place {} {} {} {}", b.x, b.y, b.width, b.height));
        }
        fn hide(&self) {
            self.0.lock().unwrap().push("hide".into());
        }
        fn eval(&self, js: String) {
            self.0.lock().unwrap().push(format!("eval {js}"));
        }
    }

    const A: &str = "mpc://localhost/l/a/a.html";
    fn rect() -> Option<ViewerRect> {
        Some(r(10.0, 20.0, 300.0, 200.0))
    }

    /// S1a: the main thread's page-load hook must not wait for a load that waits for the main
    /// thread (creating the webview). Here the "main thread" is held until the hook returns.
    #[test]
    fn a_reload_during_deck_creation_does_not_deadlock() {
        let deck: Arc<Deck<Fake>> = Arc::new(Deck::default());
        let fake = Fake::default();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (main_tx, main_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
        let (d, f) = (deck.clone(), fake.clone());
        let e = deck.epoch();
        std::thread::spawn(move || {
            let res = d.load(e, Some(A), 2, |_, _| {
                entered_tx.send(()).unwrap();
                // Waits for the main thread, which is busy in the page-load hook.
                main_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "main thread never came".to_string())?;
                Ok(f)
            });
            done_tx.send(res).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // The "main thread": the hook runs, then the main thread gets to the creation.
        let (hook_tx, hook_rx) = mpsc::channel();
        let d = deck.clone();
        std::thread::spawn(move || {
            d.main_page_loading();
            hook_tx.send(()).unwrap();
        });
        assert!(hook_rx.recv_timeout(Duration::from_secs(2)).is_ok(), "the page-load hook hung on the deck lock");
        main_tx.send(()).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).expect("the load hung"), Ok(()));
        // The reload came first: the old page's deck is not shown.
        assert_eq!(deck.st().shown(), None);
        assert_eq!(deck.st().url, None);
        assert!(fake.log().iter().any(|l| l == "navigate about:blank"), "{:?}", fake.log());
        assert_eq!(fake.log().last().map(String::as_str), Some("hide"), "{:?}", fake.log());
    }

    /// S1b: a deck load or rectangle report sent by the old page before a reload, arriving
    /// after it, is dropped; the new page's reports (with the new epoch) count.
    #[test]
    fn reports_from_an_older_main_page_are_dropped() {
        let deck: Deck<Fake> = Deck::default();
        let fake = Fake::default();
        let old = deck.epoch();
        deck.set_bounds(old, rect());
        deck.load(old, Some(A), 1, |_, _| Ok(fake.clone())).unwrap();
        assert!(deck.st().shown().is_some());
        deck.main_page_loading();
        let new = deck.epoch();
        assert_ne!(new, old);
        // Late reports of the old page.
        deck.set_bounds(old, rect());
        deck.load(old, Some(A), 3, |_, _| panic!("no second webview")).unwrap();
        assert_eq!(deck.st().shown(), None, "{:?}", fake.log());
        assert_eq!(deck.st().bounds, None);
        assert_eq!(fake.log().last().map(String::as_str), Some("hide"));
        // The new page's reports.
        deck.set_bounds(new, rect());
        deck.load(new, Some(A), 3, |_, _| panic!("no second webview")).unwrap();
        assert_eq!(deck.st().shown(), Some(Bounds { x: 10.0, y: 20.0, width: 300.0, height: 200.0 }));
        assert_eq!(fake.log().last().map(String::as_str), Some("place 10 20 300 200"));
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
