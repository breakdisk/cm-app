use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::{http::header, response::IntoResponse, routing::any, Router};
use reqwest::{dns::Resolve, Method, StatusCode};

use super::*;

/// A local server that answers every path with `status`, `location` and `body`,
/// counting the requests that reach it.
async fn serve(status: u16, location: Option<String>, body: Vec<u8>) -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(any(move || {
        let (location, body, counter) = (location.clone(), body.clone(), counter.clone());
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let status = StatusCode::from_u16(status).expect("status");
            match location {
                Some(l) => (status, [(header::LOCATION, l)], body).into_response(),
                None => (status, body).into_response(),
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, hits)
}

const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn is_public_refuses_every_non_public_range() {
    for ip in [
        "0.0.0.0", "0.255.255.255", "10.0.0.1", "10.255.255.255", "100.64.0.1", "100.127.255.255",
        "127.0.0.1", "127.255.255.255", "169.254.169.254", "172.16.0.1", "172.31.255.255",
        "192.0.0.1", "192.0.2.1", "192.88.99.1", "192.168.0.1", "198.18.0.1", "198.19.255.255",
        "198.51.100.1", "203.0.113.1", "224.0.0.1", "239.255.255.255", "240.0.0.1",
        "255.255.255.255",
        "::", "::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::127.0.0.1", "64:ff9b::a00:1",
        "100::1", "fc00::1", "fd12:3456::1", "fe80::1", "fec0::1", "ff02::1", "2001::1",
        "2001:0:ffff::1", "2001:db8::1", "2002:7f00:1::1", "4000::1",
    ] {
        assert!(!is_public(ip.parse::<IpAddr>().expect(ip)), "{ip} must be refused");
    }
}

#[test]
fn is_public_allows_public_addresses_up_to_the_range_edges() {
    for ip in [
        "1.1.1.1", "8.8.8.8", "9.255.255.255", "11.0.0.0", "100.63.255.255", "100.128.0.0",
        "126.255.255.255", "128.0.0.0", "169.253.0.1", "172.15.255.255", "172.32.0.0",
        "192.0.1.1", "192.169.0.1", "198.17.255.255", "198.20.0.0", "223.255.255.255",
        "::ffff:8.8.8.8", "2001:4860:4860::8888", "2001:1::1", "2606:4700::1111", "3fff::1",
    ] {
        assert!(is_public(ip.parse::<IpAddr>().expect(ip)), "{ip} must be allowed");
    }
}

#[test]
fn check_url_refuses_addresses_inside_the_platform() {
    for url in [
        "", "not a url", "example.com/hook", "ftp://example.com/x", "file:///etc/passwd",
        "gopher://example.com/", "https://", "https://user@example.com/",
        "https://user:pw@example.com/", "https://:pw@example.com/",
        "http://127.0.0.1/", "http://127.0.0.1./", "http://127.1/", "http://0x7f.1/",
        "http://2130706433/", "http://017700000001/", "http://0/", "http://10.1.2.3:8080/x",
        "http://169.254.169.254/latest", "http://[::1]/", "http://[::ffff:127.0.0.1]/",
        "http://[fd00::1]/", "http://localhost/", "http://LOCALHOST:9/", "http://localhost./",
        "http://api.localhost/", "http://printer.local/", "http://db.svc.internal/",
        "http://DB.INTERNAL./", "http://redis:6379/", "http://identity/", "http://identity./",
        "http://%6c%6f%63%61%6c%68%6f%73%74/",
    ] {
        assert!(check_url(url).is_err(), "{url:?} must be refused");
    }
}

#[test]
fn check_url_allows_public_addresses() {
    for url in [
        "https://example.com/hook?token=1", "http://example.com:8080/", "HTTPS://Shop.Example.COM/",
        "https://example.com./", "https://8.8.8.8/", "https://[2606:4700::1111]:443/",
        "https://localhost.example.com/", "https://internal.example.com/",
    ] {
        assert!(check_url(url).is_ok(), "{url:?} must be allowed");
    }
}

#[tokio::test]
async fn the_resolver_refuses_a_name_that_points_inside() {
    let err = PublicResolver
        .resolve("localhost".parse().expect("name"))
        .await
        .err()
        .expect("localhost resolves to loopback only");
    assert!(err.downcast_ref::<OutboundError>().is_some(), "{err}");
}

#[tokio::test]
async fn a_local_server_is_refused_by_name_and_by_ip() {
    let (addr, hits) = serve(200, None, b"ok".to_vec()).await;
    let client = OutboundClient::new(TIMEOUT).expect("client");

    assert!(client.request(Method::GET, &format!("http://{addr}/")).is_err());
    assert!(client.request(Method::GET, &format!("http://localhost:{}/", addr.port())).is_err());

    // Past the URL check, the connect-time resolver still refuses the name.
    let err = client
        .inner
        .get(format!("http://localhost:{}/", addr.port()))
        .send()
        .await
        .expect_err("resolver must refuse");
    assert!(refusal(&err).is_some(), "{err:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_test_constructor_allows_only_the_given_address() {
    let (addr, hits) = serve(200, None, b"ok".to_vec()).await;
    let (other, other_hits) = serve(200, None, b"ok".to_vec()).await;
    let client = OutboundClient::allowing(TIMEOUT, addr).expect("client");

    let res = client
        .request(Method::GET, &format!("http://{addr}/"))
        .expect("allowed")
        .send()
        .await
        .expect("send");
    assert_eq!(res.status(), 200);
    assert!(client.request(Method::GET, &format!("http://{other}/")).is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(other_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_redirect_to_a_refused_address_is_not_followed() {
    let (inside, inside_hits) = serve(200, None, b"secret".to_vec()).await;
    let (addr, _) = serve(307, Some(format!("http://{inside}/")), Vec::new()).await;
    let client = OutboundClient::allowing(TIMEOUT, addr).expect("client");

    let err = client
        .request(Method::POST, &format!("http://{addr}/"))
        .expect("allowed")
        .send()
        .await
        .expect_err("redirect must be refused");

    assert!(refusal(&err).is_some(), "{err:?}");
    assert_eq!(inside_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn at_most_five_redirects_are_followed() {
    // A server that redirects to itself, forever.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(any(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        async { (StatusCode::FOUND, [(header::LOCATION, "/again")]) }
    }));
    tokio::spawn(async move { axum::serve(listener, app).await });

    let client = OutboundClient::allowing(TIMEOUT, addr).expect("client");
    let sent = client.request(Method::GET, &format!("http://{addr}/")).expect("allowed").send().await;

    assert!(sent.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 6, "the request plus five redirects");
}

#[tokio::test]
async fn read_capped_cuts_at_the_cap_and_drops_nul() {
    // Byte 8 falls inside the two-byte "é".
    let (addr, _) = serve(200, None, "a\0bcdefé-and-more".as_bytes().to_vec()).await;
    let client = OutboundClient::allowing(TIMEOUT, addr).expect("client");
    let get = |url: String| {
        let request = client.request(Method::GET, &url).expect("allowed");
        async move { request.send().await.expect("send") }
    };

    let url = format!("http://{addr}/");
    assert_eq!(read_capped(get(url.clone()).await, 8).await, "abcdef");
    assert_eq!(read_capped(get(url.clone()).await, 9).await, "abcdefé");
    assert_eq!(read_capped(get(url).await, 4096).await, "abcdefé-and-more");
}
