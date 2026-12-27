//! The path that is checked must be the path that is forwarded.
//!
//! The URL parser behind the proxy client rewrites some paths, while routing
//! and access decisions read the path as received.

use axum::http::Uri;

/// A path the proxy client, or a service behind it, could read differently.
pub fn is_ambiguous_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    // No client sends an encoded separator in a path segment.
    if lower.contains('\\') || lower.contains("%5c") || lower.contains("%2f") {
        return true;
    }
    lower
        .split('/')
        .any(|segment| matches!(segment.replace("%2e", ".").as_str(), "." | ".."))
}

/// The URL to forward to, or `None` if parsing it would change the host or the
/// path that was checked.
pub fn upstream_url(base: &str, uri: &Uri) -> Option<reqwest::Url> {
    let path = uri.path();
    if !path.starts_with('/') {
        return None;
    }
    let base = reqwest::Url::parse(base).ok()?;
    let expected = format!("{}{path}", base.path().trim_end_matches('/'));

    let mut target = format!("{}{path}", base.as_str().trim_end_matches('/'));
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    let url = reqwest::Url::parse(&target).ok()?;

    // The parser percent-encodes some characters, so compare decoded bytes.
    let unchanged = url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
        && percent_decode(url.path()) == percent_decode(&expected);
    unchanged.then_some(url)
}

pub(crate) fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_paths_are_refused() {
        for path in [
            "/v1/a/./b", "/v1/a/../b", "/v1/a/..", "/v1/a/.",
            "/v1/a/%2e/b", "/v1/a/%2E%2e/b", "/v1/a/.%2E/b", "/v1/a/%2e./b",
            "/v1/a\\b", "/v1/a/%5c/b", "/v1/a/%5Cb",
            "/v1/a%2fb", "/v1/a%2Fb",
            "", "*",
        ] {
            assert!(is_ambiguous_path(path), "{path}");
        }
    }

    #[test]
    fn ordinary_paths_are_allowed() {
        for path in [
            "/", "/v1/a/..foo", "/v1/a/a..b", "/v1/a/...", "/v1/a/.well-known", "/v1/a/photo.jpg",
            "/v1/a/photo%2ejpg", "/v1/a/%2e%2e%2e", "/v1/a/two%20words", "/v1/a/caf%C3%A9",
            "/v1/a/x%40example.com", "/v1/a/%252e", "/v1//a/",
        ] {
            assert!(!is_ambiguous_path(path), "{path}");
        }
    }

    fn target(base: &str, uri: &str) -> Option<String> {
        upstream_url(base, &uri.parse().unwrap()).map(String::from)
    }

    #[test]
    fn the_forwarded_url_keeps_the_path_host_and_query() {
        for uri in [
            "/v1/a/b", "/v1/a/two%20words?q=%2F..&n=1", "/v1/a/caf%C3%A9", "/v1/a/{x}",
            "//other.example/v1/a", "/v1/a/@other.example",
        ] {
            let url = upstream_url("http://identity:8001/", &uri.parse().unwrap()).expect(uri);
            assert_eq!((url.host_str(), url.port()), (Some("identity"), Some(8001)), "{uri}");
        }
        assert_eq!(
            target("http://identity:8001", "/v1/a/two%20words?q=1").as_deref(),
            Some("http://identity:8001/v1/a/two%20words?q=1")
        );
        assert_eq!(
            target("http://identity:8001/base/", "/v1/a").as_deref(),
            Some("http://identity:8001/base/v1/a")
        );
    }

    #[test]
    fn a_url_the_parser_would_rewrite_is_refused() {
        for uri in ["/v1/a/../b", "/v1/a/%2E%2e/b", "/v1/a/./b"] {
            assert_eq!(target("http://identity:8001", uri), None, "{uri}");
        }
    }

    #[test]
    fn a_target_without_a_leading_slash_is_refused() {
        assert_eq!(target("http://identity:8001", "*"), None);
    }
}
