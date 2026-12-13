//! The `mpc` URI scheme: the viewer's files (PDF, HTML and what the HTML links to), served
//! only from under the open course's serve root. Replaces Tauri's asset protocol, whose scopes
//! can only grow.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::http::{header, Response, StatusCode};

/// The scheme name (`mpc://localhost/…`, on Windows `http://mpc.localhost/…`).
pub const SCHEME: &str = "mpc";

/// Reports the Marp hash to the parent window and follows its `mpc-goto` messages. The
/// history wrappers catch hash updates that bespoke makes without a `hashchange`.
pub const SLIDE_SCRIPT: &str = r##"<script>(function(){function post(){try{parent.postMessage({type:"mpc-slide",hash:location.hash},"*")}catch(e){}}addEventListener("load",post);addEventListener("hashchange",post);["replaceState","pushState"].forEach(function(n){var o=history[n];history[n]=function(){var r=o.apply(this,arguments);post();return r}});addEventListener("message",function(e){if(e.source!==parent)return;var d=e.data;if(d&&d.type==="mpc-goto"&&typeof d.n==="number"&&d.n>=1){location.hash="#"+Math.floor(d.n)}})})();</script>"##;

/// The folder the viewer may read: the course root, except when that is the user's home or a
/// filesystem root (a dotfiles repo or a stray `AGENTS.md`): then only the opened folder.
pub fn serve_root(course_root: &Path, opened: &Path, home: Option<&Path>) -> PathBuf {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let root = canon(course_root);
    let is_home = home.is_some_and(|h| canon(h) == root);
    if is_home || root.parent().is_none() {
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

/// The response for a request path.
pub fn respond(served: &Served, url_path: &str) -> Response<Vec<u8>> {
    let file = served.resolve(url_path).and_then(|f| {
        let bytes = std::fs::read(&f).map_err(|_| StatusCode::NOT_FOUND)?;
        Ok((f, bytes))
    });
    let builder = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        // Only this app's webview can reach the scheme; the app page fetches the PDFs.
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    let response = match file {
        Ok((f, bytes)) => {
            let ty = content_type(&f);
            let body = if ty.starts_with("text/html") { inject(&bytes) } else { bytes };
            builder.status(StatusCode::OK).header(header::CONTENT_TYPE, ty).body(body)
        }
        Err(status) => builder.status(status).header(header::CONTENT_TYPE, "text/plain").body(Vec::new()),
    };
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

    #[test]
    fn responses_have_type_no_store_and_the_script_in_html() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("c");
        put(&root.join("d.html"), "<body></body>");
        put(&root.join("d.pdf"), "%PDF");
        let s = Served::default();
        s.set(Some(&root));
        let r = respond(&s, "/d.html");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        assert!(String::from_utf8_lossy(r.body()).contains("mpc-slide"));
        let r = respond(&s, "/d.pdf");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/pdf");
        assert_eq!(r.body(), b"%PDF");
        assert_eq!(respond(&s, "/../x").status(), StatusCode::FORBIDDEN);
        assert_eq!(respond(&s, "/nope.pdf").status(), StatusCode::NOT_FOUND);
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
