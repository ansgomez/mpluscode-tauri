//! Navigation and IPC rules. The main webview only ever shows the app itself: deck HTML
//! (served by the `mpc` scheme, which Tauri treats as a local origin) must never load there,
//! where it would get the app's permissions. Deck HTML runs in its own webview (`deck`, see
//! `deck`), which has no permissions and may only show `mpc` pages.

use tauri::Url;

/// The app's own origins: the bundled app (`tauri://localhost`, `http(s)://tauri.localhost`)
/// and, in debug builds, the dev server.
pub fn app_origins(dev_url: Option<&Url>) -> Vec<Url> {
    let mut v: Vec<Url> = ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"]
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    v.extend(dev_url.cloned());
    v
}

/// A main-frame navigation to `url` is allowed: the app's own pages (and `about:blank`) only.
pub fn is_allowed_main_navigation(url: &Url, app_origins: &[Url]) -> bool {
    if url.scheme() == "about" {
        return url.path() == "blank";
    }
    app_origins.iter().any(|a| same_origin(a, url))
}

/// Scheme, host and port match (also for custom schemes such as `tauri://localhost`, whose
/// `Url::origin` is opaque).
pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.host_str().is_some()
        && a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// The main webview's label (the app page; the only one with app permissions).
pub const MAIN: &str = "main";
/// The deck webview's label (HTML decks; no permissions, no commands).
pub const DECK: &str = "deck";

/// An IPC request may run an app command: it comes from the main webview. The label is the
/// one Tauri gave the webview the request arrived from (Rust side); page script cannot set it.
pub fn is_allowed_invoke(webview_label: &str) -> bool {
    webview_label == MAIN
}

/// A deck URL: a file served by the `mpc` scheme (`mpc://localhost/…`, on Windows
/// `http://mpc.localhost/…`).
pub fn is_deck_url(url: &Url) -> bool {
    match url.scheme() {
        "mpc" => url.host_str() == Some("localhost"),
        "http" => url.host_str() == Some("mpc.localhost"),
        _ => false,
    }
}

/// A deck page: an `.html`/`.htm` file served by `mpc`.
pub fn is_deck_page(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    is_deck_url(url) && (path.ends_with(".html") || path.ends_with(".htm"))
}

/// The deck webview may show `url`: deck pages and `about:blank` (no deck) only.
pub fn is_allowed_deck_navigation(url: &Url) -> bool {
    is_deck_page(url) || (url.scheme() == "about" && url.path() == "blank")
}

/// An external page to show in the system browser instead.
pub fn is_external(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !ip.is_loopback();
    }
    host != "localhost" && !host.ends_with(".localhost")
}

/// The app's start page (where a blocked main-frame navigation returns to).
pub fn app_url(dev_url: Option<&Url>) -> Url {
    dev_url.cloned().unwrap_or_else(|| {
        let base = if cfg!(windows) { "http://tauri.localhost/" } else { "tauri://localhost/" };
        base.parse().expect("app URL")
    })
}

/// The main webview's guard as a plugin (plugins see every webview; the deck webview has its
/// own guard, `is_allowed_deck_navigation`, set on its builder).
///
/// - The navigation hook enforces `is_allowed_main_navigation` on every platform. The main page
///   has no frames (its CSP has `frame-src 'none'`), so on WebKit, where the hook also sees
///   subframe navigations, nothing legitimate is refused.
/// - The page-load hook sends any other page that still starts loading back to the app, and
///   hides the deck view whenever a main page starts loading.
///
/// External http(s) links that reach the main webview open in the system browser.
pub fn guard<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    use tauri::webview::PageLoadEvent;
    use tauri::Manager;
    use tauri_plugin_opener::OpenerExt;
    // The dev server counts in debug builds (`tauri dev`) only.
    fn dev<R: tauri::Runtime>(w: &tauri::Webview<R>) -> Option<Url> {
        if cfg!(debug_assertions) {
            w.app_handle().config().build.dev_url.clone()
        } else {
            None
        }
    }
    fn open<R: tauri::Runtime>(w: &tauri::Webview<R>, url: &Url) {
        if is_external(url) {
            let _ = w.app_handle().opener().open_url(url.as_str(), None::<&str>);
        }
    }
    tauri::plugin::Builder::new("nav-guard")
        .on_navigation(|webview, url| {
            if webview.label() != MAIN || is_allowed_main_navigation(url, &app_origins(dev(webview).as_ref())) {
                return true;
            }
            open(webview, url);
            false
        })
        .on_page_load(|webview, payload| {
            // A new main page (a reload, F5) has no deck slot until its UI reports one: the
            // deck view must not stay over it.
            if webview.label() == MAIN && payload.event() == PageLoadEvent::Started {
                if let Some(deck) = webview.app_handle().try_state::<std::sync::Arc<crate::deck::Deck>>() {
                    deck.main_page_loading();
                }
            }
            let dev = dev(webview);
            if webview.label() != MAIN || payload.event() != PageLoadEvent::Started || is_allowed_main_navigation(payload.url(), &app_origins(dev.as_ref())) {
                return;
            }
            eprintln!("M+Code: blocked the main window from showing {}", payload.url());
            open(webview, payload.url());
            let _ = webview.navigate(app_url(dev.as_ref()));
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        s.parse().unwrap()
    }

    #[test]
    fn only_the_app_may_be_the_main_frame() {
        let dev = u("http://localhost:5173/");
        let o = app_origins(Some(&dev));
        let ok = |s: &str| is_allowed_main_navigation(&u(s), &o);
        assert!(ok("http://localhost:5173/"));
        assert!(ok("http://localhost:5173/index.html#x"));
        assert!(ok("tauri://localhost/"));
        assert!(ok("http://tauri.localhost/index.html"));
        assert!(ok("about:blank"));
        // Deck files (both scheme forms), other local ports, external and file URLs.
        assert!(!ok("mpc://localhost/l/a/a.html"));
        assert!(!ok("http://mpc.localhost/l/a/a.html"));
        assert!(!ok("http://localhost:5174/"));
        assert!(!ok("https://example.com/"));
        assert!(!ok("file:///etc/passwd"));
        assert!(!ok("about:srcdoc"));
        // Without a dev server, its origin is not the app's.
        let o = app_origins(None);
        assert!(!is_allowed_main_navigation(&dev, &o));
        assert!(is_allowed_main_navigation(&u("tauri://localhost/"), &o));
    }

    /// App commands run only for the main webview, by the label Tauri gives the webview the
    /// request came from: never for the deck webview (or any other).
    #[test]
    fn invoke_only_from_the_main_webview() {
        assert!(is_allowed_invoke("main"));
        assert!(!is_allowed_invoke("deck"));
        assert!(!is_allowed_invoke(""));
        assert!(!is_allowed_invoke("Main"));
        assert!(!is_allowed_invoke("main "));
    }

    /// The deck webview stays on `mpc` (both scheme forms) or `about:blank`.
    #[test]
    fn the_deck_may_only_show_mpc_pages() {
        let ok = |s: &str| is_allowed_deck_navigation(&u(s));
        assert!(ok("mpc://localhost/l/a/a.html"));
        assert!(ok("mpc://localhost/l/a/a.html?v=1#3"));
        assert!(ok("http://mpc.localhost/l/a/a.html#2"));
        assert!(ok("about:blank"));
        assert!(!ok("about:srcdoc"));
        assert!(!ok("https://mpc.localhost/a.html"));
        assert!(!ok("mpc://evil/a.html"));
        assert!(!ok("http://mpc.localhost.evil.example/a.html"));
        assert!(!ok("tauri://localhost/"));
        assert!(!ok("http://tauri.localhost/"));
        assert!(!ok("http://localhost:5173/"));
        assert!(!ok("https://example.com/"));
        assert!(!ok("file:///etc/passwd"));
        assert!(!ok("data:text/html,x"));
        assert!(is_deck_url(&u("mpc://localhost/a.html")));
        assert!(!is_deck_url(&u("about:blank")));
    }

    /// Only HTML pages may be the deck's top document: a script-bearing SVG, XHTML or XML file
    /// in the course would run on the `mpc` origin without the deck CSP; other files would
    /// download.
    #[test]
    fn the_deck_may_only_show_html_pages() {
        let ok = |s: &str| is_allowed_deck_navigation(&u(s));
        assert!(ok("mpc://localhost/l/a/a.html"));
        assert!(ok("mpc://localhost/l/a/A.HTM?v=2#4"));
        assert!(ok("http://mpc.localhost/l/a/a.htm"));
        for bad in [
            "mpc://localhost/x/evil.svg",
            "http://mpc.localhost/x/evil.svg",
            "mpc://localhost/x/evil.xhtml",
            "mpc://localhost/x/evil.xml",
            "mpc://localhost/x/evil.svg?a.html",
            "mpc://localhost/x/evil.svg#a.html",
            "mpc://localhost/AGENTS.md",
            "mpc://localhost/l/a/a.pdf",
            "mpc://localhost/l/a/",
            "mpc://localhost/l/a/html",
            "mpc://localhost/x/a.ht%6Dl",
        ] {
            assert!(!ok(bad), "{bad}");
            assert!(!is_deck_page(&u(bad)), "{bad}");
        }
        assert!(is_deck_page(&u("mpc://localhost/l/a/a.html")));
        assert!(!is_deck_page(&u("about:blank")));
    }

    #[test]
    fn external_links() {
        assert!(is_external(&u("https://example.com/x")));
        assert!(is_external(&u("http://example.com/")));
        assert!(!is_external(&u("http://mpc.localhost/a.html")));
        assert!(!is_external(&u("http://tauri.localhost/")));
        assert!(!is_external(&u("http://localhost:5173/")));
        assert!(!is_external(&u("http://127.0.0.1:8080/")));
        assert!(!is_external(&u("mpc://localhost/a.html")));
        assert!(!is_external(&u("file:///etc/passwd")));
    }
}
