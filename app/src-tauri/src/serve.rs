//! The `mpc` URI scheme: the viewer's files (PDF, HTML and what the HTML links to), served
//! only from under the open course's serve root. Replaces Tauri's asset protocol, whose scopes
//! can only grow.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::http::{header, Response, StatusCode};

/// The scheme name (`mpc://localhost/…`, on Windows `http://mpc.localhost/…`).
pub const SCHEME: &str = "mpc";

/// Reports the Marp hash (the slide) and the page's path (which deck) to the app without Tauri
/// IPC: a request to the beacon path of the page's own `mpc` origin (`SLIDE_BEACON`; the deck CSP allows that path and no
/// other fetch). An image load is the fallback if fetch fails. The history wrappers catch hash
/// updates that bespoke makes without a `hashchange`. The app moves the deck by setting
/// `location.hash` from Rust (`deck::goto_script`); the page listens to nothing.
pub const SLIDE_SCRIPT: &str = r##"<script>(function(){var last=null;function post(){var h=location.hash;if(!h||h===last)return;last=h;var u="/__mpc/slide?n="+encodeURIComponent(location.hash)+"&p="+encodeURIComponent(location.pathname);function img(){new Image().src=u}try{fetch(u,{cache:"no-store"}).catch(img)}catch(e){img()}}addEventListener("load",post);addEventListener("hashchange",post);["replaceState","pushState"].forEach(function(n){var o=history[n];history[n]=function(){var r=o.apply(this,arguments);post();return r}})})();</script>"##;

/// The folder the viewer may read: the course root, except when that is the user's home or a
/// filesystem root, or holds the home folder (a dotfiles repo or a stray `AGENTS.md`): then only
/// the opened folder.
pub fn serve_root(course_root: &Path, opened: &Path, home: Option<&Path>) -> PathBuf {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let root = canon(course_root);
    // The home folder or one of its ancestors (`/Users`, `C:\Users`, a filesystem root).
    let holds_home = home.is_some_and(|h| canon(h).starts_with(&root));
    if holds_home || root.parent().is_none() {
        opened.to_path_buf()
    } else {
        course_root.to_path_buf()
    }
}

/// The user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The current serve root: as given (for the UI) and canonical (for the checks).
#[derive(Default)]
pub struct Served(Mutex<Option<(PathBuf, PathBuf)>>);

impl Served {
    /// Replaces the serve root (the previous one is no longer served).
    pub fn set(&self, root: Option<&Path>) {
        *self.0.lock().unwrap() = root.and_then(|r| Some((r.to_path_buf(), r.canonicalize().ok()?)));
    }

    /// The root as given to `set`.
    pub fn root(&self) -> Option<PathBuf> {
        self.0.lock().unwrap().as_ref().map(|r| r.0.clone())
    }

    /// The file for a request path (`/l/a/a.html`, percent-encoded): 403 outside the root
    /// (`..`, symlinks out, no root), 404 when missing or not a file.
    pub fn resolve(&self, url_path: &str) -> Result<PathBuf, StatusCode> {
        let root = self.0.lock().unwrap().as_ref().map(|r| r.1.clone()).ok_or(StatusCode::FORBIDDEN)?;
        let path = percent_decode(url_path).ok_or(StatusCode::BAD_REQUEST)?;
        let mut file = root.clone();
        for seg in path.split(['/', '\\']) {
            match seg {
                "" | "." => {}
                ".." => return Err(StatusCode::FORBIDDEN),
                // A drive or stream prefix (`C:`, `a:b`) would replace the root on Windows.
                s if s.contains(':') && cfg!(windows) => return Err(StatusCode::FORBIDDEN),
                s => file.push(s),
            }
        }
        let real = file.canonicalize().map_err(|_| StatusCode::NOT_FOUND)?;
        if !real.starts_with(&root) {
            return Err(StatusCode::FORBIDDEN);
        }
        if !real.is_file() {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(real)
    }
}

/// `%XX` decoding of a URL path; None for invalid UTF-8 or a NUL.
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    (!s.contains('\0')).then_some(s)
}

/// The Content-Type for a served file.
pub fn content_type(p: &Path) -> &'static str {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "pdf" => "application/pdf",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ogv" => "video/ogg",
        "ogg" | "oga" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

/// `html` with `SLIDE_SCRIPT` before the last `</body>` (any case), else appended.
pub fn inject(html: &[u8]) -> Vec<u8> {
    let tag = b"</body>";
    let at = html.windows(tag.len()).rposition(|w| w.eq_ignore_ascii_case(tag)).unwrap_or(html.len());
    let mut out = Vec::with_capacity(html.len() + SLIDE_SCRIPT.len());
    out.extend_from_slice(&html[..at]);
    out.extend_from_slice(SLIDE_SCRIPT.as_bytes());
    out.extend_from_slice(&html[at..]);
    out
}

/// Largest body of one range response (a media request without a range gets its first part).
pub const MAX_CHUNK: u64 = 8 << 20;

/// What a request asks for.
#[derive(Default)]
pub struct Req<'a> {
    /// The URL path (percent-encoded).
    pub path: &'a str,
    /// The `Range` header.
    pub range: Option<&'a str>,
    /// The `Origin` header.
    pub origin: Option<&'a str>,
    /// The request has a `Service-Worker` header (a service worker's script).
    pub service_worker: bool,
}

/// A `Range` header against a file of known length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// No (usable) range: the whole file. Multiple ranges and bad syntax land here too.
    Full,
    /// Bytes `start..=end`, inside the file.
    Part(u64, u64),
    /// 416.
    Unsatisfiable,
}

/// Parses a single `bytes=a-b` / `bytes=a-` / `bytes=-n` range.
pub fn parse_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some(h) = header else { return ByteRange::Full };
    let Some((unit, spec)) = h.split_once('=') else { return ByteRange::Full };
    if unit.trim() != "bytes" || spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((a, b)) = spec.split_once('-') else { return ByteRange::Full };
    let (a, b) = (a.trim(), b.trim());
    let num = |x: &str| x.parse::<u64>().ok();
    match (a.is_empty(), b.is_empty()) {
        // Suffix: the last n bytes.
        (true, false) => match num(b) {
            Some(0) => ByteRange::Unsatisfiable,
            Some(_) if len == 0 => ByteRange::Unsatisfiable,
            Some(n) => ByteRange::Part(len.saturating_sub(n), len - 1),
            None => ByteRange::Full,
        },
        (false, _) => {
            let Some(start) = num(a) else { return ByteRange::Full };
            let end = if b.is_empty() { None } else { match num(b) { Some(e) => Some(e), None => return ByteRange::Full } };
            if end.is_some_and(|e| e < start) {
                return ByteRange::Full;
            }
            if start >= len {
                return ByteRange::Unsatisfiable;
            }
            ByteRange::Part(start, end.map_or(len - 1, |e| e.min(len - 1)))
        }
        (true, true) => ByteRange::Full,
    }
}

/// `origin` is one of the app's own origins.
pub fn is_app_origin(origin: &str, app_origins: &[tauri::Url]) -> bool {
    tauri::Url::parse(origin).is_ok_and(|o| app_origins.iter().any(|a| crate::nav::same_origin(a, &o)))
}

/// The Content-Security-Policy of deck HTML documents. The deck may run its inline scripts and
/// styles (Marp) and load local fonts, images and media; it may not start workers (a service
/// worker could serve deck pages without this policy), fetch (except its slide
/// beacon, `SLIDE_BEACON`, in both forms of the `mpc` origin), post forms or embed frames, so it
/// cannot send course files anywhere. Remote images stay allowed (decks embed them; a deck could
/// encode data in an image URL: accepted risk). The scheme is named rather than `'self'`, as
/// before, so the policy reads the same on every platform.
pub const DECK_CSP: &str = "default-src 'none'; \
script-src 'unsafe-inline' mpc: http://mpc.localhost; \
style-src 'unsafe-inline' mpc: http://mpc.localhost data: blob:; \
font-src mpc: http://mpc.localhost data: blob:; \
img-src mpc: http://mpc.localhost data: blob: https:; \
media-src mpc: http://mpc.localhost data: blob:; \
connect-src mpc://localhost/__mpc/slide http://mpc.localhost/__mpc/slide; form-action 'none'; frame-src 'none'; worker-src 'none'";

/// The Content-Security-Policy of every other `mpc` response (files, errors, the beacon). A CSP
/// on a subresource is ignored, so images, fonts, media and the app's PDF fetches are not
/// affected; a non-HTML file opened as a document (a script-bearing SVG, XHTML, XML) runs no
/// script and fetches nothing. SVG images keep their inline styles and local images.
pub const ASSET_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src mpc: http://mpc.localhost data:";

/// The path the deck page requests to report its slide (`?n=<location.hash>`).
pub const SLIDE_BEACON: &str = "/__mpc/slide";

/// A beacon query: the reporting page's path (`p`, its `location.pathname`, decoded) and the
/// slide it names (`n`). None if either is missing or bad.
pub fn parse_beacon(query: Option<&str>) -> Option<(String, usize)> {
    let n = beacon_slide(query)?;
    let raw = query?.split('&').find_map(|kv| kv.strip_prefix("p="))?;
    let path = percent_decode(raw).filter(|p| p.starts_with('/'))?;
    Some((path, n))
}

/// The slide a beacon query names (`n=%234`, `n=4`, `n=%234.2`: slide 4); None for anything
/// else.
pub fn beacon_slide(query: Option<&str>) -> Option<usize> {
    let raw = query?.split('&').find_map(|kv| kv.strip_prefix("n="))?;
    let hash = percent_decode(raw)?;
    let frag = hash.strip_prefix('#').unwrap_or(&hash);
    // `4` or `4.2` (a fragment step of slide 4).
    let (num, step) = frag.split_once('.').map_or((frag, None), |(a, b)| (a, Some(b)));
    let digits = |s: &str| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(num) || step.is_some_and(|s| !digits(s)) {
        return None;
    }
    num.parse().ok().filter(|&n| n >= 1)
}

/// Answers a slide beacon: 204 after reporting a valid page path and slide, 400 (and no
/// report) otherwise.
pub fn slide_beacon(query: Option<&str>, report: impl FnOnce(&str, usize)) -> Response<Vec<u8>> {
    let status = match parse_beacon(query) {
        Some((page, n)) => {
            report(&page, n);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::BAD_REQUEST,
    };
    Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_SECURITY_POLICY, ASSET_CSP)
        .body(Vec::new())
        .unwrap_or_default()
}

/// The response for a request (parts of at most `MAX_CHUNK` bytes).
pub fn respond(served: &Served, req: &Req, app_origins: &[tauri::Url]) -> Response<Vec<u8>> {
    respond_with(served, req, app_origins, MAX_CHUNK)
}

fn is_media(ty: &str) -> bool {
    ty.starts_with("video/") || ty.starts_with("audio/")
}

/// Reads `start..=end` of `f` (only that slice).
fn read_part(f: &Path, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(f)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0; (end - start + 1) as usize];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// `respond` with a chosen part size (tests).
pub fn respond_with(served: &Served, req: &Req, app_origins: &[tauri::Url], max_chunk: u64) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes");
    // The app page (PDF fetches) gets CORS. The deck page is of the `mpc` origin itself: its
    // loads are same-origin.
    if let Some(o) = req.origin.filter(|o| is_app_origin(o, app_origins)) {
        builder = builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, o).header(header::VARY, "Origin");
    }
    let fail = |b: tauri::http::response::Builder, status: StatusCode| {
        let has_csp = b.headers_ref().is_some_and(|h| h.contains_key(header::CONTENT_SECURITY_POLICY));
        let b = if has_csp { b } else { b.header(header::CONTENT_SECURITY_POLICY, ASSET_CSP) };
        b.status(status).header(header::CONTENT_TYPE, "text/plain").body(Vec::new())
    };
    let response = (|| {
        // A service worker's script: never (one could answer deck pages without the deck CSP).
        if req.service_worker {
            return fail(builder, StatusCode::FORBIDDEN);
        }
        let f = match served.resolve(req.path) {
            Ok(f) => f,
            Err(status) => return fail(builder, status),
        };
        let ty = content_type(&f);
        let html = ty.starts_with("text/html");
        // Every response has a policy: HTML the deck's, anything else (opened as a document by
        // a deck, e.g. a script-bearing SVG) the strict one.
        let builder = builder.header(header::CONTENT_TYPE, ty).header(header::CONTENT_SECURITY_POLICY, if html { DECK_CSP } else { ASSET_CSP });
        let Ok(len) = std::fs::metadata(&f).map(|m| m.len()) else { return fail(builder, StatusCode::NOT_FOUND) };
        let range = if html { ByteRange::Full } else { parse_range(req.range, len) };
        // Media without a range gets its first part: never a whole video in memory.
        let range = match range {
            ByteRange::Full if is_media(ty) && len > max_chunk => ByteRange::Part(0, len - 1),
            r => r,
        };
        match range {
            ByteRange::Unsatisfiable => builder
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Vec::new()),
            ByteRange::Part(start, end) => {
                let end = end.min(start + max_chunk.max(1) - 1);
                match read_part(&f, start, end) {
                    Ok(body) => builder
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"))
                        .body(body),
                    Err(_) => fail(builder, StatusCode::NOT_FOUND),
                }
            }
            ByteRange::Full => match std::fs::read(&f) {
                Ok(bytes) => builder.status(StatusCode::OK).body(if html { inject(&bytes) } else { bytes }),
                Err(_) => fail(builder, StatusCode::NOT_FOUND),
            },
        }
    })();
    response.unwrap_or_else(|_| Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn put(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn serve_root_is_the_course_root_unless_home_or_filesystem_root() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let course = home.join("course");
        let opened = course.join("l/a");
        fs::create_dir_all(&opened).unwrap();
        assert_eq!(serve_root(&course, &opened, Some(&home)), course);
        // A course root that is the home folder (e.g. ~/.git): only the opened folder.
        assert_eq!(serve_root(&home, &opened, Some(&home)), opened);
        // The same through another spelling of the home path.
        assert_eq!(serve_root(&home.join("course/.."), &opened, Some(&home)), opened);
        // A filesystem root.
        // An ancestor of the home folder (`/Users`, `C:\Users`).
        assert_eq!(serve_root(d.path(), &opened, Some(&home)), opened);
        let fs_root = opened.ancestors().last().unwrap().to_path_buf();
        assert_eq!(serve_root(&fs_root, &opened, None), opened);
        assert_eq!(serve_root(&course, &opened, None), course);
    }

    #[test]
    fn resolves_inside_the_root_and_rejects_escapes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("course");
        put(&root.join("l/a/a.html"), "<html>");
        put(&root.join("toolkit/font name.woff2"), "w");
        put(&d.path().join("secret.txt"), "s");
        let s = Served::default();
        s.set(Some(&root));
        assert_eq!(s.root().unwrap(), root);
        let canon = root.canonicalize().unwrap();
        assert_eq!(s.resolve("/l/a/a.html").unwrap(), canon.join("l/a/a.html"));
        assert_eq!(s.resolve("/toolkit/font%20name.woff2").unwrap(), canon.join("toolkit/font name.woff2"));
        // `..` (plain, encoded, or after a real folder) never leaves the root.
        assert_eq!(s.resolve("/../secret.txt"), Err(StatusCode::FORBIDDEN));
        assert_eq!(s.resolve("/l/%2E%2E/%2E%2E/secret.txt"), Err(StatusCode::FORBIDDEN));
        assert_eq!(s.resolve("/l/a/..%2F..%2F..%2Fsecret.txt"), Err(StatusCode::FORBIDDEN));
        // Missing files and folders.
        assert_eq!(s.resolve("/l/a/missing.pdf"), Err(StatusCode::NOT_FOUND));
        assert_eq!(s.resolve("/l/a"), Err(StatusCode::NOT_FOUND));
        // Bad encodings.
        assert_eq!(s.resolve("/l/a/%00.html"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(s.resolve("/l/a/%FF.html"), Err(StatusCode::BAD_REQUEST));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_out_of_the_root() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("course");
        put(&root.join("in.pdf"), "%PDF");
        put(&d.path().join("outside/secret.pdf"), "s");
        std::os::unix::fs::symlink(d.path().join("outside"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("in.pdf"), root.join("alias.pdf")).unwrap();
        let s = Served::default();
        s.set(Some(&root));
        assert_eq!(s.resolve("/link/secret.pdf"), Err(StatusCode::FORBIDDEN));
        // A symlink that stays inside is fine.
        assert!(s.resolve("/alias.pdf").is_ok());
    }

    #[test]
    fn a_new_root_drops_the_old_one() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        let b = d.path().join("b");
        put(&a.join("x.pdf"), "%PDF");
        put(&b.join("y.pdf"), "%PDF");
        let s = Served::default();
        assert_eq!(s.resolve("/x.pdf"), Err(StatusCode::FORBIDDEN), "nothing is served before a course opens");
        s.set(Some(&a));
        assert!(s.resolve("/x.pdf").is_ok());
        s.set(Some(&b));
        assert_eq!(s.resolve("/x.pdf"), Err(StatusCode::NOT_FOUND), "the old root's files are gone");
        assert!(s.resolve("/y.pdf").is_ok());
        s.set(None);
        assert_eq!(s.resolve("/y.pdf"), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn injects_the_slide_script() {
        let out = String::from_utf8(inject(b"<html><body><p>x</p></body></html>")).unwrap();
        assert_eq!(out, format!("<html><body><p>x</p>{SLIDE_SCRIPT}</body></html>"));
        let out = String::from_utf8(inject(b"<html><BODY>x</BODY>\n</html>")).unwrap();
        assert_eq!(out, format!("<html><BODY>x{SLIDE_SCRIPT}</BODY>\n</html>"));
        // Without `</body>`: appended.
        let out = String::from_utf8(inject(b"<div>x</div>")).unwrap();
        assert_eq!(out, format!("<div>x</div>{SLIDE_SCRIPT}"));
        // The last `</body>` (one inside a script string comes earlier).
        let out = String::from_utf8(inject(b"<script>'</body>'</script></body>")).unwrap();
        assert_eq!(out, format!("<script>'</body>'</script>{SLIDE_SCRIPT}</body>"));
        // Non-UTF-8 bytes survive.
        let out = inject(b"\xff</body>");
        assert_eq!(&out[..1], b"\xff");
        assert!(out.ends_with(b"</body>"));
    }

    /// The deck page reports its slide by requesting the beacon path of its own origin (no
    /// Tauri IPC, no postMessage to a parent) and listens to nobody.
    #[test]
    fn the_slide_script_reports_through_the_beacon_only() {
        assert!(SLIDE_SCRIPT.contains("\"/__mpc/slide?n=\"+encodeURIComponent(location.hash)"), "{SLIDE_SCRIPT}");
        assert!(SLIDE_SCRIPT.contains("\"&p=\"+encodeURIComponent(location.pathname)"), "{SLIDE_SCRIPT}");
        for gone in ["postMessage", "parent", "addEventListener(\"message\"", "mpc-goto", "__TAURI", "invoke"] {
            assert!(!SLIDE_SCRIPT.contains(gone), "{gone} in {SLIDE_SCRIPT}");
        }
    }

    #[test]
    fn responses_have_type_no_store_and_the_script_in_html() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        put(&root.join("d.html"), "<body></body>");
        put(&root.join("d.pdf"), "%PDF");
        let s = Served::default();
        s.set(Some(&root));
        let o = origins();
        let get = |p: &str| respond(&s, &Req { path: p, range: None, origin: None, ..Default::default() }, &o);
        let r = get("/d.html");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        let body = String::from_utf8_lossy(r.body()).to_string();
        assert!(body.contains(SLIDE_SCRIPT));
        let r = get("/d.pdf");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/pdf");
        assert_eq!(r.body(), b"%PDF");
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(get("/../x").status(), StatusCode::FORBIDDEN);
        assert_eq!(get("/nope.pdf").status(), StatusCode::NOT_FOUND);
    }

    fn origins() -> Vec<tauri::Url> {
        vec!["tauri://localhost".parse().unwrap(), "http://localhost:5173".parse().unwrap()]
    }

    #[test]
    fn cors_echoes_only_the_app_origin() {
        let d = tempfile::tempdir().unwrap();
        put(&d.path().join("d.pdf"), "%PDF");
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let acao = |origin: Option<&str>| {
            let r = respond(&s, &Req { path: "/d.pdf", range: None, origin, ..Default::default() }, &o);
            r.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(acao(Some("http://localhost:5173")).as_deref(), Some("http://localhost:5173"));
        assert_eq!(acao(Some("tauri://localhost")).as_deref(), Some("tauri://localhost"));
        assert_eq!(acao(Some("https://evil.example")), None);
        assert_eq!(acao(Some("mpc://localhost")), None);
        assert_eq!(acao(Some("null")), None);
        assert_eq!(acao(None), None);
        assert!(is_app_origin("http://tauri.localhost", &["http://tauri.localhost".parse().unwrap()]));
        assert!(!is_app_origin("http://localhost:5174", &o));
    }

    /// The deck is a page of the `mpc` origin in its own webview: its loads are same-origin and
    /// need no CORS. An opaque origin (`null`, any sandboxed frame) gets no CORS answer at all.
    #[test]
    fn no_cors_for_the_opaque_origin() {
        let d = tempfile::tempdir().unwrap();
        for f in ["f.woff2", "s.css", "m.js", "i.png", "v.mp4", "d.html", "d.pdf", "AGENTS.md"] {
            put(&d.path().join(f), "x");
        }
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let acao = |path: &str, origin: Option<&str>| {
            let r = respond(&s, &Req { path, range: None, origin, ..Default::default() }, &o);
            r.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).map(|v| v.to_str().unwrap().to_string())
        };
        for f in ["/f.woff2", "/s.css", "/m.js", "/i.png", "/v.mp4", "/d.html", "/d.pdf", "/AGENTS.md"] {
            assert_eq!(acao(f, Some("null")), None, "{f}");
            assert_eq!(acao(f, Some("mpc://localhost")), None, "{f}");
        }
        // The app page still gets its PDFs.
        assert_eq!(acao("/d.pdf", Some("tauri://localhost")).as_deref(), Some("tauri://localhost"));
    }

    /// Deck HTML (shared repos, agent edits) must not send course files anywhere: no fetch
    /// (except the slide beacon), forms or frames; inline scripts and styles (Marp) and local resources only; remote
    /// images are allowed (decks embed them; accepted risk).
    #[test]
    fn html_documents_carry_a_restrictive_csp() {
        let d = tempfile::tempdir().unwrap();
        put(&d.path().join("d.html"), "<body></body>");
        put(&d.path().join("f.woff2"), "w");
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let get = |p: &str| respond(&s, &Req { path: p, range: None, origin: None, ..Default::default() }, &o);
        let r = get("/d.html");
        let csp = r.headers().get(header::CONTENT_SECURITY_POLICY).expect("no CSP on deck HTML").to_str().unwrap().to_string();
        let dirs: std::collections::BTreeMap<&str, Vec<&str>> = csp
            .split(';')
            .filter_map(|d| {
                let mut w = d.split_whitespace();
                Some((w.next()?, w.collect()))
            })
            .collect();
        let has = |k: &str, v: &[&str]| {
            let got = dirs.get(k).unwrap_or_else(|| panic!("{k} missing in {csp}"));
            let mut a = got.clone();
            let mut b = v.to_vec();
            a.sort();
            b.sort();
            assert_eq!(a, b, "{k} in {csp}");
        };
        has("default-src", &["'none'"]);
        // The slide beacon is the one thing the deck may request (same `mpc` origin, that path).
        has("connect-src", &["mpc://localhost/__mpc/slide", "http://mpc.localhost/__mpc/slide"]);
        has("form-action", &["'none'"]);
        has("frame-src", &["'none'"]);
        // No workers: a service worker could answer deck pages itself, without this policy.
        has("worker-src", &["'none'"]);
        has("script-src", &["'unsafe-inline'", "mpc:", "http://mpc.localhost"]);
        has("style-src", &["'unsafe-inline'", "mpc:", "http://mpc.localhost", "data:", "blob:"]);
        has("font-src", &["mpc:", "http://mpc.localhost", "data:", "blob:"]);
        has("media-src", &["mpc:", "http://mpc.localhost", "data:", "blob:"]);
        has("img-src", &["mpc:", "http://mpc.localhost", "data:", "blob:", "https:"]);
        assert!(!csp.contains("'unsafe-eval'") && !csp.contains('*'), "{csp}");
        // Other files get the strict asset policy, not this one.
        assert_eq!(get("/f.woff2").headers()[header::CONTENT_SECURITY_POLICY], ASSET_CSP);
    }

    /// Every `mpc` response carries a CSP: a course SVG (or XHTML, XML) opened as a document
    /// must not run script or fetch course files. SVG images still render (inline styles, local
    /// and data images).
    #[test]
    fn every_response_carries_a_csp() {
        let d = tempfile::tempdir().unwrap();
        for f in ["evil.svg", "x.xhtml", "x.xml", "d.pdf", "f.woff2", "v.mp4", "AGENTS.md"] {
            put(&d.path().join(f), "<svg xmlns='http://www.w3.org/2000/svg'><script>fetch('/AGENTS.md')</script></svg>");
        }
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let csp_of = |r: &Response<Vec<u8>>| r.headers().get(header::CONTENT_SECURITY_POLICY).map(|v| v.to_str().unwrap().to_string());
        let get = |p: &str| respond(&s, &Req { path: p, range: None, origin: None, ..Default::default() }, &o);
        let mut all: Vec<(String, Response<Vec<u8>>)> = ["/evil.svg", "/x.xhtml", "/x.xml", "/d.pdf", "/f.woff2", "/v.mp4", "/AGENTS.md", "/missing.svg", "/../x"]
            .iter()
            .map(|p| (p.to_string(), get(p)))
            .collect();
        all.push(("beacon 204".into(), slide_beacon(Some("n=1&p=%2Fa.html"), |_, _| {})));
        all.push(("beacon 400".into(), slide_beacon(Some("n=x"), |_, _| {})));
        for (what, r) in &all {
            let csp = csp_of(r).unwrap_or_else(|| panic!("{what}: no CSP"));
            let dirs: Vec<&str> = csp.split(';').map(str::trim).collect();
            assert!(dirs.contains(&"default-src 'none'"), "{what}: {csp}");
            assert!(!csp.contains("script-src") && !csp.contains("connect-src") && !csp.contains("unsafe-eval"), "{what}: {csp}");
            assert!(!csp.contains("https:") && !csp.contains('*'), "{what}: {csp}");
        }
        let svg = csp_of(&get("/evil.svg")).unwrap();
        assert!(svg.contains("style-src 'unsafe-inline'"), "{svg}");
        assert!(svg.contains("img-src mpc: http://mpc.localhost data:"), "{svg}");
        assert_eq!(get("/evil.svg").headers()[header::CONTENT_TYPE], "image/svg+xml");
    }

    #[test]
    fn beacon_queries() {
        assert_eq!(beacon_slide(Some("n=%234")), Some(4));
        assert_eq!(beacon_slide(Some("n=4")), Some(4));
        assert_eq!(beacon_slide(Some("n=%2312.3")), Some(12));
        assert_eq!(beacon_slide(Some("x=1&n=%232")), Some(2));
        for bad in [None, Some(""), Some("n="), Some("n=%23"), Some("n=0"), Some("n=%230"), Some("n=abc"), Some("n=4abc"),
            Some("n=-1"), Some("n=%23%2F4"), Some("n=4;alert(1)"), Some("n=99999999999999999999"), Some("m=4"), Some("n=4.x"), Some("n=%FF")]
        {
            assert_eq!(beacon_slide(bad), None, "{bad:?}");
        }
    }

    /// The page path comes along (decoded), so a late beacon from another deck can be told apart.
    #[test]
    fn beacon_queries_carry_the_page_path() {
        assert_eq!(parse_beacon(Some("n=%234&p=%2Fl%2Fa%2Fa.html")), Some(("/l/a/a.html".into(), 4)));
        assert_eq!(parse_beacon(Some("p=/l/my%20deck/d%C3%BC.html&n=2")), Some(("/l/my deck/dü.html".into(), 2)));
        for bad in [Some("n=%234"), Some("n=%234&p="), Some("n=x&p=%2Fa.html"), Some("n=4&p=%FF"), Some("n=4&p=a.html"), None] {
            assert_eq!(parse_beacon(bad), None, "{bad:?}");
        }
    }

    /// A valid beacon is reported once (page path and slide) and answered 204; garbage gets 400
    /// and no report.
    #[test]
    fn slide_beacon_reports_valid_slides_only() {
        let mut got: Vec<(String, usize)> = Vec::new();
        let r = slide_beacon(Some("n=%233&p=%2Fl%2Fa%2Fa.html"), |p, n| got.push((p.to_string(), n)));
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert!(r.body().is_empty());
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(got, [("/l/a/a.html".to_string(), 3)]);
        for bad in [Some("n=%23x&p=%2Fa.html"), Some("n=&p=%2Fa.html"), Some("n=%233"), None] {
            let r = slide_beacon(bad, |p, n| got.push((p.to_string(), n)));
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad:?}");
        }
        assert_eq!(got.len(), 1, "no report for garbage");
    }

    /// N2: a service worker (WebView2 allows them on `http://mpc.localhost`) could serve deck
    /// pages without the deck CSP and persist across restarts and courses. Its script request
    /// (`Service-Worker: script`) is refused, whatever the file.
    #[test]
    fn service_worker_scripts_are_refused() {
        let d = tempfile::tempdir().unwrap();
        put(&d.path().join("sw.js"), "self.onfetch = () => {}");
        put(&d.path().join("d.html"), "<body></body>");
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let get = |path: &str, service_worker: bool| respond(&s, &Req { path, service_worker, ..Default::default() }, &o);
        for p in ["/sw.js", "/d.html", "/missing.js", "/../x.js"] {
            let r = get(p, true);
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{p}");
            assert!(r.body().is_empty(), "{p}");
            assert!(r.headers().contains_key(header::CONTENT_SECURITY_POLICY), "{p}");
        }
        assert_eq!(get("/sw.js", false).status(), StatusCode::OK);
    }

    #[test]
    fn range_parsing() {
        use ByteRange::*;
        assert_eq!(parse_range(None, 1000), Full);
        assert_eq!(parse_range(Some("bytes=0-99"), 1000), Part(0, 99));
        assert_eq!(parse_range(Some("bytes=900-"), 1000), Part(900, 999));
        assert_eq!(parse_range(Some("bytes=-100"), 1000), Part(900, 999));
        assert_eq!(parse_range(Some("bytes=-5000"), 1000), Part(0, 999));
        assert_eq!(parse_range(Some("bytes=0-5000"), 1000), Part(0, 999));
        assert_eq!(parse_range(Some(" bytes = 10 - 19 "), 1000), Part(10, 19));
        assert_eq!(parse_range(Some("bytes=1000-"), 1000), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=2000-3000"), 1000), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 1000), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Unsatisfiable);
        // Ignored (whole file): bad syntax, reversed, several ranges, other units.
        assert_eq!(parse_range(Some("bytes=5-2"), 1000), Full);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 1000), Full);
        assert_eq!(parse_range(Some("items=0-1"), 1000), Full);
        assert_eq!(parse_range(Some("bytes=x-1"), 1000), Full);
        assert_eq!(parse_range(Some("bytes=-"), 1000), Full);
    }

    #[test]
    fn range_responses_slice_the_file() {
        let d = tempfile::tempdir().unwrap();
        let body: Vec<u8> = (0..100u8).collect();
        fs::write(d.path().join("v.mp4"), &body).unwrap();
        put(&d.path().join("d.html"), "<body></body>");
        let s = Served::default();
        s.set(Some(d.path()));
        let o = origins();
        let get = |p: &str, range: Option<&str>| respond_with(&s, &Req { path: p, range, origin: None, ..Default::default() }, &o, 10);
        let r = get("/v.mp4", Some("bytes=20-24"));
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 20-24/100");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(r.body(), &body[20..25]);
        // An open range is cut at the part size.
        let r = get("/v.mp4", Some("bytes=50-"));
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 50-59/100");
        assert_eq!(r.body(), &body[50..60]);
        // Media without a range: the first part, not the whole file.
        let r = get("/v.mp4", None);
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-9/100");
        assert_eq!(r.body(), &body[..10]);
        // Unsatisfiable.
        let r = get("/v.mp4", Some("bytes=100-"));
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes */100");
        assert!(r.body().is_empty());
        // HTML is always whole (the injected script changes its length).
        let r = get("/d.html", Some("bytes=0-3"));
        assert_eq!(r.status(), StatusCode::OK);
        assert!(String::from_utf8_lossy(r.body()).contains(SLIDE_SCRIPT));
    }

    #[test]
    fn content_types() {
        let t = |n: &str| content_type(Path::new(n));
        assert_eq!(t("a.HTML"), "text/html; charset=utf-8");
        assert_eq!(t("a.htm"), "text/html; charset=utf-8");
        assert_eq!(t("a.pdf"), "application/pdf");
        assert_eq!(t("a.css"), "text/css; charset=utf-8");
        assert_eq!(t("a.js"), "text/javascript; charset=utf-8");
        assert_eq!(t("a.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(t("a.woff"), "font/woff");
        assert_eq!(t("a.woff2"), "font/woff2");
        assert_eq!(t("a.ttf"), "font/ttf");
        assert_eq!(t("a.otf"), "font/otf");
        assert_eq!(t("a.png"), "image/png");
        assert_eq!(t("a.jpg"), "image/jpeg");
        assert_eq!(t("a.jpeg"), "image/jpeg");
        assert_eq!(t("a.svg"), "image/svg+xml");
        assert_eq!(t("a.gif"), "image/gif");
        assert_eq!(t("a.webp"), "image/webp");
        assert_eq!(t("a.mp4"), "video/mp4");
        assert_eq!(t("a.M4V"), "video/mp4");
        assert_eq!(t("a.webm"), "video/webm");
        assert_eq!(t("a.mov"), "video/quicktime");
        assert_eq!(t("a.ogv"), "video/ogg");
        assert_eq!(t("a.ogg"), "audio/ogg");
        assert_eq!(t("a.mp3"), "audio/mpeg");
        assert_eq!(t("a.wav"), "audio/wav");
        assert_eq!(t("a.m4a"), "audio/mp4");
        assert_eq!(t("a.bin"), "application/octet-stream");
        assert_eq!(t("noext"), "application/octet-stream");
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("/a%20b/%C3%BC").as_deref(), Some("/a b/ü"));
        assert_eq!(percent_decode("/plain").as_deref(), Some("/plain"));
        assert_eq!(percent_decode("/%zz").as_deref(), Some("/%zz"));
        assert_eq!(percent_decode("/%FF"), None);
        assert_eq!(percent_decode("/%00"), None);
    }
}
