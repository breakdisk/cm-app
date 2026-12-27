//! The address a request came from, as our own proxies wrote it.

use axum::http::HeaderMap;
use std::net::IpAddr;

/// The rightmost `X-Forwarded-For` entry from outside our network, since a caller
/// can write whatever it likes to the left of what our proxies add. With none
/// outside, the rightmost entry. `None` when no entry can be read. In canonical
/// form.
///
/// Not the gateway's rate limiter, which takes the rightmost entry as it is and
/// does not skip internal ones.
pub fn client_ip(headers: &HeaderMap) -> Option<IpAddr> {
    // Split on bytes so an unreadable entry cannot hide the rest of its line.
    let mut nearest_first = headers
        .get_all("x-forwarded-for")
        .iter()
        .flat_map(|line| line.as_bytes().split(|b| *b == b','))
        .filter_map(|entry| std::str::from_utf8(entry).ok()?.trim().parse::<IpAddr>().ok())
        .map(|ip| ip.to_canonical())
        .rev()
        .peekable();
    let rightmost = *nearest_first.peek()?;
    Some(nearest_first.find(|ip| !is_internal(*ip)).unwrap_or(rightmost))
}

/// Loopback, private IPv4 or unique local IPv6. Expects the canonical form.
pub fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        // fc00::/7 is the unique local range.
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// What is read from the given `X-Forwarded-For` lines.
    fn read(lines: &[&[u8]]) -> Option<String> {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append("x-forwarded-for", HeaderValue::from_bytes(line).expect("header"));
        }
        client_ip(&headers).map(|ip| ip.to_string())
    }

    #[test]
    fn the_address_is_the_nearest_one_outside_our_network() {
        let line: &[u8] = b"1.2.3.4, 203.0.113.9, 172.18.0.5";
        assert_eq!(read(&[line]).as_deref(), Some("203.0.113.9"));
        for inner in ["127.0.0.1", "10.1.2.3", "192.168.0.9", "::1", "fd00::5", "::ffff:10.0.0.1"] {
            let line = format!("203.0.113.9, {inner}");
            assert_eq!(read(&[line.as_bytes()]).as_deref(), Some("203.0.113.9"), "{inner}");
        }
    }

    #[test]
    fn with_only_internal_addresses_the_rightmost_is_taken() {
        assert_eq!(read(&[b"10.0.0.1, 172.18.0.5"]).as_deref(), Some("172.18.0.5"));
    }

    #[test]
    fn unreadable_entries_are_skipped() {
        assert_eq!(read(&[b"203.0.113.9, junk, , 172.18.0.5"]).as_deref(), Some("203.0.113.9"));
        assert_eq!(read(&[b"203.0.113.9, \xff, 172.18.0.5"]).as_deref(), Some("203.0.113.9"));
        assert_eq!(read(&[b"junk, "]), None);
    }

    #[test]
    fn without_the_header_there_is_no_address() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[b""]), None);
    }

    #[test]
    fn two_header_lines_read_as_one_list() {
        assert_eq!(read(&[b"1.2.3.4", b"203.0.113.9, 172.18.0.5"]).as_deref(), Some("203.0.113.9"));
        assert_eq!(read(&[b"203.0.113.9", b"172.18.0.5"]).as_deref(), Some("203.0.113.9"));
    }

    #[test]
    fn the_address_is_written_in_one_form() {
        assert_eq!(read(&[b"::ffff:203.0.113.9"]).as_deref(), Some("203.0.113.9"));
        assert_eq!(read(&[b"2001:DB8:0::0001"]).as_deref(), Some("2001:db8::1"));
    }
}
