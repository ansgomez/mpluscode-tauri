//! Main-window navigation guard: the window only ever shows the app itself. Deck HTML (served
//! by the `mpc` scheme, which Tauri treats as a local origin) must never become the main
//! frame, where it would get the app's IPC.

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

/// An IPC request may run an app command: its `Origin` header (set by the webview, not by page
/// script) is one of the app's own origins. The deck iframe (opaque origin: `null`) and any
/// request without the header are refused.
pub fn is_app_ipc_origin(origin: Option<&str>, app_origins: &[Url]) -> bool {
    origin.and_then(|o| Url::parse(o).ok()).is_some_and(|o| app_origins.iter().any(|a| same_origin(a, &o)))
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

/// The guard as a plugin.
///
/// - Windows (WebView2): the navigation hook sees main-frame navigations only, so it enforces
///   `is_allowed_main_navigation` directly.
/// - macOS and Linux (WebKit): the hook also sees the deck iframe's navigations (its `mpc` page,
///   embedded videos), which must go through. There the deck iframe's `sandbox` (no top
///   navigation, no popups) keeps deck pages out of the main frame, and the page-load hook (main
///   frame only) sends any other main-frame page back to the app before it runs.
///
/// External http(s) links that reach the main frame open in the system browser.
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
            if !cfg!(windows) || is_allowed_main_navigation(url, &app_origins(dev(webview).as_ref())) {
                return true;
            }
            open(webview, url);
            false
        })
        .on_page_load(|webview, payload| {
            let dev = dev(webview);
            if payload.event() != PageLoadEvent::Started || is_allowed_main_navigation(payload.url(), &app_origins(dev.as_ref())) {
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

    /// App commands run only for requests whose `Origin` header is the app's own page: never
    /// for the deck iframe (`null` without allow-same-origin, `mpc` with it), never without one.
    #[test]
    fn ipc_only_from_the_app_origin() {
        let dev = u("http://localhost:5173/");
        let o = app_origins(Some(&dev));
        let ok = |s: Option<&str>| is_app_ipc_origin(s, &o);
        assert!(ok(Some("http://localhost:5173")));
        assert!(ok(Some("tauri://localhost")));
        assert!(ok(Some("http://tauri.localhost")));
        assert!(!ok(Some("null")));
        assert!(!ok(Some("mpc://localhost")));
        assert!(!ok(Some("http://mpc.localhost")));
        assert!(!ok(Some("http://localhost:5174")));
        assert!(!ok(Some("https://example.com")));
        assert!(!ok(Some("")));
        assert!(!ok(Some("not a url")));
        assert!(!ok(None));
        // Without a dev server (release builds) its origin is foreign.
        assert!(!is_app_ipc_origin(Some("http://localhost:5173"), &app_origins(None)));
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
