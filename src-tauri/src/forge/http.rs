//! A small JSON-over-HTTPS client for REST forges, plus a fake server for their tests.

use std::io::Read;
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::Value;

/// Keep the actual status separate from untrusted text in an error response.
#[derive(Debug)]
pub(crate) struct HttpStatus(pub u16);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}", self.0)
    }
}

impl std::error::Error for HttpStatus {}

/// Where the token goes.
enum Auth {
    /// A request header (name, value), e.g. Gitea's `Authorization: token …`.
    Header(String, String),
    /// A query parameter (name, value), e.g. Gitee's `access_token`.
    Query(String, String),
}

pub struct Api {
    /// e.g. `https://gitea.example.com/api/v1`
    pub base: String,
    auth: Auth,
}

impl Api {
    pub fn new(base: &str, header: &str, value: &str) -> Api {
        Api {
            base: base.trim_end_matches('/').to_string(),
            auth: Auth::Header(header.to_string(), value.to_string()),
        }
    }

    /// The token travels as a query parameter (`?name=value`) on every request.
    pub fn with_query(base: &str, name: &str, value: &str) -> Api {
        Api {
            base: base.trim_end_matches('/').to_string(),
            auth: Auth::Query(name.to_string(), value.to_string()),
        }
    }

    fn req(&self, method: &str, path: &str) -> ureq::Request {
        let mut url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else {
            format!("{}{path}", self.base)
        };
        if let Auth::Query(k, v) = &self.auth {
            let sep = if url.contains('?') { '&' } else { '?' };
            url = format!("{url}{sep}{k}={}", enc(v));
        }
        let r = crate::http_client::agent()
            .request(method, &url)
            .timeout(Duration::from_secs(60))
            .set("Accept", "application/json")
            .set("User-Agent", concat!("nod/", env!("CARGO_PKG_VERSION")));
        match &self.auth {
            Auth::Header(k, v) => r.set(k, v),
            Auth::Query(..) => r,
        }
    }

    fn finish(
        &self,
        method: &str,
        path: &str,
        r: Result<ureq::Response, ureq::Error>,
    ) -> Result<ureq::Response> {
        match r {
            Ok(resp) => Ok(resp),
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                Err(anyhow!(HttpStatus(code)).context(format!(
                    "{method} {path}: HTTP {code}: {}",
                    crate::util::truncate(&self.redact(body.trim()), 300)
                )))
            }
            // transport errors quote the URL, which carries a query-parameter token: never show it
            Err(e) => Err(anyhow!("{method} {path}: {}", self.redact(&e.to_string()))),
        }
    }

    fn redact(&self, text: &str) -> String {
        match &self.auth {
            Auth::Header(_, v) if !v.is_empty() => {
                // A proxy error may echo the token with or without the auth scheme.
                let token = v.split_once(' ').map_or(v.as_str(), |(_, t)| t);
                if !token.is_empty() {
                    return text.replace(token, "***");
                }
                text.to_string()
            }
            Auth::Query(_, v) if !v.is_empty() => {
                text.replace(&enc(v), "***").replace(v.as_str(), "***")
            }
            _ => text.to_string(),
        }
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        let r = self.finish("GET", path, self.req("GET", path).call())?;
        Ok(r.into_json()?)
    }

    pub fn get_text(&self, path: &str) -> Result<String> {
        let r = self.finish("GET", path, self.req("GET", path).call())?;
        Ok(r.into_string()?)
    }

    pub fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let r = self.finish(method, path, self.req(method, path).send_json(body.clone()))?;
        let text = r.into_string()?;
        Ok(if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        })
    }
}

/// Percent-encode a query or path value (`owner/repo` → `owner%2Frepo`).
pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `Authorization: Basic base64(user:password)` for git over HTTPS.
pub fn basic(user: &str, password: &str) -> String {
    use base64::Engine;
    format!(
        "Authorization: Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// Hard limit on downloaded avatar size (256 KiB).
const MAX_AVATAR_BYTES: usize = 256 * 1024;

/// Strict login validation before placing an author name into a user-lookup URL.
pub(crate) fn valid_avatar_login(login: &str) -> bool {
    if login.is_empty() || login.len() > 100 {
        return false;
    }
    let core = login.strip_suffix("[bot]").unwrap_or(login);
    !core.is_empty()
        && !matches!(core, "." | "..")
        && core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

/// Scheme and normalized authority (`host` or `host:port`, default ports stripped), rejecting userinfo.
pub(super) fn origin_of(url: &str) -> Option<(String, String)> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = rest[..end].to_ascii_lowercase();
    if auth.is_empty() || auth.contains('@') {
        return None;
    }
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let auth = auth.strip_suffix(default_port).unwrap_or(&auth).to_string();
    if auth.is_empty() || auth == ":" {
        return None;
    }
    Some((scheme, auth))
}

fn same_origin(url: &str, base: &str) -> bool {
    matches!((origin_of(url), origin_of(base)), (Some(a), Some(b)) if a == b)
}

fn resolve_url(base: &str, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() || target.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if target.starts_with("https://") || target.starts_with("http://") {
        return Some(target.to_string());
    }
    let (scheme, auth) = origin_of(base)?;
    if target.starts_with("//") {
        Some(format!("{scheme}:{target}"))
    } else if target.starts_with('/') {
        Some(format!("{scheme}://{auth}{target}"))
    } else {
        None
    }
}

/// Request a 64 px image from GitHub's avatar CDN so cached avatars stay tiny and sharp.
fn with_github_size(url: &str) -> String {
    if !matches!(origin_of(url), Some((_, h)) if h == "avatars.githubusercontent.com") {
        return url.to_string();
    }
    let (main, frag) = url
        .split_once('#')
        .map_or((url, None), |(m, f)| (m, Some(f)));
    let has_size = main
        .split_once('?')
        .map(|(_, q)| {
            q.split('&')
                .any(|kv| kv.starts_with("s=") || kv.starts_with("size="))
        })
        .unwrap_or(false);
    if has_size {
        return url.to_string();
    }
    let sep = if main.contains('?') { '&' } else { '?' };
    match frag {
        Some(f) => format!("{main}{sep}s=64#{f}"),
        None => format!("{main}{sep}s=64"),
    }
}

/// Detect safe raster image types by magic bytes only (never SVG or HTML).
fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Download an avatar image and encode it as a validated `data:image/...;base64,...` URI.
/// Sends `auth` only when the target (and every redirect hop) shares the forge's exact origin,
/// and permits `http://` only for that same origin.
pub(crate) fn fetch_avatar_data_url(
    url: &str,
    web: &str,
    auth: Option<(&str, &str)>,
) -> Result<Option<String>> {
    let Some(first) = resolve_url(web, url) else {
        return Ok(None);
    };
    let mut cur = with_github_size(&first);
    for _ in 0..=3 {
        let Some((scheme, _)) = origin_of(&cur) else {
            return Ok(None);
        };
        let same = same_origin(&cur, web);
        if scheme == "http" && !same {
            return Ok(None);
        }
        let mut req = crate::http_client::direct_agent()
            .get(&cur)
            .timeout(Duration::from_secs(10))
            .set(
                "Accept",
                "image/png,image/jpeg,image/webp,image/gif,image/*;q=0.5",
            )
            .set("User-Agent", concat!("nod/", env!("CARGO_PKG_VERSION")));
        if same {
            if let Some((k, v)) = auth {
                if !v.is_empty() {
                    req = req.set(k, v);
                }
            }
        }
        match req.call() {
            Ok(resp) if matches!(resp.status(), 301 | 302 | 303 | 307 | 308) => {
                let Some(loc) = resp.header("Location") else {
                    return Ok(None);
                };
                let Some(next) = resolve_url(&cur, loc) else {
                    return Ok(None);
                };
                cur = with_github_size(&next);
            }
            Ok(resp) if resp.status() == 200 => {
                if resp
                    .header("Content-Length")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .is_some_and(|n| n > MAX_AVATAR_BYTES)
                {
                    return Ok(None);
                }
                let mut bytes = Vec::new();
                resp.into_reader()
                    .take((MAX_AVATAR_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_AVATAR_BYTES {
                    return Ok(None);
                }
                let Some(mime) = image_mime(&bytes) else {
                    return Ok(None);
                };
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                return Ok(Some(format!("data:{mime};base64,{encoded}")));
            }
            Ok(_) | Err(ureq::Error::Status(_, _)) => return Ok(None),
            Err(e) => return Err(anyhow!("fetch avatar: {e}")),
        }
    }
    Ok(None)
}

/// Unquote a git C-quoted path (e.g. `"b/dir/file name.rs"` or octal UTF-8 escapes).
fn unquote_git_path(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return s.to_string();
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            match next {
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0b),
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'0'..=b'3' if i + 3 < bytes.len() => {
                    let (d1, d2) = (bytes[i + 2], bytes[i + 3]);
                    if (b'0'..=b'7').contains(&d1) && (b'0'..=b'7').contains(&d2) {
                        out.push(((next - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0'));
                        i += 4;
                        continue;
                    }
                    out.push(next);
                }
                _ => out.push(next),
            }
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Commentable right-side lines per file from a unified multi-file diff (`git diff` / `.diff` output).
pub fn diff_lines_from_patch(patch: &str) -> super::DiffLines {
    let mut out = super::DiffLines::new();
    let mut file: Option<String> = None;
    let mut buf = String::new();
    let flush = |file: &Option<String>, buf: &mut String, out: &mut super::DiffLines| {
        if let Some(f) = file {
            out.insert(f.clone(), super::commentable_lines(buf));
        }
        buf.clear();
    };
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            flush(&file, &mut buf, &mut out);
            file = None;
            continue;
        }
        if let Some(p) = line.strip_prefix("+++ ") {
            let p = p.split('\t').next().unwrap_or(p);
            let unquoted = unquote_git_path(p);
            file = (unquoted != "/dev/null")
                .then(|| unquoted.strip_prefix("b/").unwrap_or(&unquoted).to_string());
            continue;
        }
        if line.starts_with("--- ") && buf.is_empty() {
            continue;
        }
        buf.push_str(line);
        buf.push('\n');
    }
    flush(&file, &mut buf, &mut out);
    out
}

#[cfg(test)]
pub mod fake {
    //! A tiny HTTP server answering canned JSON per "METHOD /path" (query ignored unless the route has one), and
    //! recording every request (method, path with query, auth header, body).

    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    pub struct Seen {
        pub method: String,
        pub path: String,
        pub auth: String,
        pub body: String,
        /// The `If-None-Match` sent, if any.
        pub etag: String,
    }

    pub struct Fake {
        pub url: String,
        pub seen: Arc<Mutex<Vec<Seen>>>,
    }

    /// routes: "GET /api/v4/user" → (status, body)
    pub fn serve(routes: Vec<(&str, u16, String)>) -> Fake {
        serve_with(
            routes
                .into_iter()
                .map(|(k, s, b)| (k, s, b, vec![]))
                .collect(),
        )
    }

    /// (route, status, body, extra response headers)
    pub type Route<'a> = (&'a str, u16, String, Vec<(&'a str, &'a str)>);

    /// Like `serve`, with extra response headers per route (e.g. `Link` for pagination). In a header value,
    /// `{base}` is replaced by the server's own address.
    pub fn serve_with(routes_in: Vec<Route>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        // a route listed more than once answers in that order, then keeps giving its last answer
        let mut routes: HashMap<String, Vec<(u16, String, String)>> = HashMap::new();
        for (k, s, b, mut h) in routes_in {
            if !h
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            {
                h.push(("Content-Type", "application/json"));
            }
            let extra: String = h
                .iter()
                .map(|(n, v)| format!("{n}: {}\r\n", v.replace("{base}", &url)))
                .collect();
            routes.entry(k.to_string()).or_default().push((s, b, extra));
        }
        let mut served: HashMap<String, usize> = HashMap::new();
        let seen = Arc::new(Mutex::new(vec![]));
        let rec = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() || first.is_empty() {
                    continue;
                }
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let full = parts.next().unwrap_or("").to_string();
                let (mut len, mut auth, mut etag) = (0usize, String::new(), String::new());
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap_or(("", ""));
                    match k.trim().to_lowercase().as_str() {
                        "content-length" => len = v.trim().parse().unwrap_or(0),
                        "authorization" | "private-token" => auth = v.trim().to_string(),
                        "if-none-match" => etag = v.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                rec.lock().unwrap().push(Seen {
                    method: method.clone(),
                    path: full.clone(),
                    auth,
                    body: String::from_utf8_lossy(&body).into(),
                    etag,
                });
                let path = full.split('?').next().unwrap_or("");
                let key = [format!("{method} {full}"), format!("{method} {path}")]
                    .into_iter()
                    .find(|k| routes.contains_key(k));
                let (status, resp, extra) = match key {
                    Some(k) => {
                        let all = &routes[&k];
                        let n = served.entry(k.clone()).or_default();
                        let r = all[(*n).min(all.len() - 1)].clone();
                        *n += 1;
                        r
                    }
                    None => (404, "{\"message\":\"not found\"}".into(), String::new()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
            }
        });
        Fake { url, seen }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(enc("grp/sub/my proj"), "grp%2Fsub%2Fmy%20proj");
        assert!(basic("oauth2", "t").ends_with("b2F1dGgyOnQ="));
        let d = diff_lines_from_patch(
            "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,3 @@\n a\n+b\n c\n\
             diff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n",
        );
        assert_eq!(d["x.rs"], std::collections::HashSet::from([1, 2, 3]));
        assert!(!d.contains_key("gone.rs"));
        let quoted = diff_lines_from_patch(
            "diff --git a/b/a b.rs b/b/a b.rs\n--- a/b/a b.rs\n+++ \"b/b/a b/\\344\\270\\255.rs\"\t2026-01-01 00:00:00 +0000\n@@ -0,0 +1 @@\n+hi\n\
             diff --git a/build.rs b/build.rs\n--- build.rs\n+++ build.rs\t2026-01-01\n@@ -0,0 +1 @@\n+ok\n",
        );
        assert_eq!(quoted["b/a b/中.rs"], std::collections::HashSet::from([1]));
        assert_eq!(quoted["build.rs"], std::collections::HashSet::from([1]));
    }

    #[test]
    fn avatar_helpers_validate_and_strip_auth_on_cross_origin_redirects() {
        assert!(valid_avatar_login("1769782410"));
        assert!(valid_avatar_login("dependabot[bot]"));
        assert!(valid_avatar_login("first.last_dev-1"));
        for bad in ["", "..", "a/b", "a?x=1", "a b", "https://x/y"] {
            assert!(!valid_avatar_login(bad), "{bad:?} should be rejected");
        }
        assert_eq!(
            with_github_size("https://avatars.githubusercontent.com/u/1?v=4"),
            "https://avatars.githubusercontent.com/u/1?v=4&s=64"
        );
        assert_eq!(
            with_github_size("https://avatars.githubusercontent.com/u/1?v=4&size=40"),
            "https://avatars.githubusercontent.com/u/1?v=4&size=40"
        );
        assert_eq!(
            with_github_size("https://example.com/u/1?v=4"),
            "https://example.com/u/1?v=4"
        );
        assert_eq!(image_mime(b"\x89PNG\r\n\x1a\nxxxx"), Some("image/png"));
        assert_eq!(image_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(image_mime(b"GIF89a\x01"), Some("image/gif"));
        assert_eq!(image_mime(b"RIFF1234WEBP"), Some("image/webp"));
        assert_eq!(image_mime(b"<svg></svg>"), None);
        assert_eq!(image_mime(b"<html>nope</html>"), None);
        assert_eq!(origin_of("https://user:pw@example.com/a"), None);
        assert_eq!(
            origin_of("HTTPS://Example.COM:443/path"),
            Some(("https".into(), "example.com".into()))
        );
        assert!(same_origin(
            "http://127.0.0.1:8080/a",
            "http://127.0.0.1:8080"
        ));
        assert!(!same_origin(
            "http://127.0.0.1:8080/a",
            "http://127.0.0.1:8081"
        ));

        let gif = "GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let target = fake::serve_with(vec![(
            "GET /cdn/pic.gif",
            200,
            gif.into(),
            vec![("Content-Type", "image/gif")],
        )]);
        let origin = fake::serve_with(vec![
            (
                "GET /uploads/pic.gif",
                200,
                gif.into(),
                vec![("Content-Type", "image/gif")],
            ),
            (
                "GET /uploads/svg",
                200,
                "<svg onload=alert(1)></svg>".into(),
                vec![("Content-Type", "image/svg+xml")],
            ),
            (
                "GET /uploads/big.gif",
                200,
                format!("GIF89a{}", "a".repeat(MAX_AVATAR_BYTES)),
                vec![("Content-Type", "image/gif")],
            ),
            (
                "GET /uploads/redir",
                302,
                String::new(),
                vec![("Location", &format!("{}/cdn/pic.gif", target.url))],
            ),
        ]);
        // Relative same-origin path keeps auth header and encodes valid GIF.
        let got = fetch_avatar_data_url(
            "/uploads/pic.gif",
            &origin.url,
            Some(("Authorization", "Bearer tok")),
        )
        .unwrap()
        .unwrap();
        assert!(got.starts_with("data:image/gif;base64,"));
        assert_eq!(origin.seen.lock().unwrap()[0].auth, "Bearer tok");
        // SVG and oversized payloads are rejected.
        assert!(fetch_avatar_data_url("/uploads/svg", &origin.url, None)
            .unwrap()
            .is_none());
        assert!(fetch_avatar_data_url("/uploads/big.gif", &origin.url, None)
            .unwrap()
            .is_none());
        // Cross-origin http redirect is rejected (plain http to another origin).
        assert!(fetch_avatar_data_url(
            "/uploads/redir",
            &origin.url,
            Some(("Authorization", "Bearer tok")),
        )
        .unwrap()
        .is_none());
        assert!(target.seen.lock().unwrap().is_empty());
        // Same-origin redirect to a valid avatar succeeds.
        let same_redir = fake::serve_with(vec![
            (
                "GET /start",
                302,
                String::new(),
                vec![("Location", "/end.gif")],
            ),
            (
                "GET /end.gif",
                200,
                gif.into(),
                vec![("Content-Type", "image/gif")],
            ),
        ]);
        assert!(fetch_avatar_data_url(
            "/start",
            &same_redir.url,
            Some(("Authorization", "Bearer tok")),
        )
        .unwrap()
        .is_some());
        assert_eq!(same_redir.seen.lock().unwrap()[1].auth, "Bearer tok");
    }
}
