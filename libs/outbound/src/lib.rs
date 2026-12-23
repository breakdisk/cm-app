//! HTTP to an address a tenant typed in.
//!
//! Such a request must only ever reach the public internet, never the
//! platform's own network. Use [`OutboundClient`] for it and a plain client for
//! our own services.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    redirect, Method, RequestBuilder, Response, Url,
};

const MAX_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum OutboundError {
    #[error("address not allowed: {0}")]
    Refused(String),
    #[error("could not build the HTTP client: {0}")]
    Client(#[from] reqwest::Error),
}

fn refused(why: impl Into<String>) -> OutboundError {
    OutboundError::Refused(why.into())
}

/// Whether `ip` belongs to the public internet.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(v6),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let reserved = matches!(
        (a, b, c),
        (0 | 10 | 127, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
            | (224..=255, _, _)
    );
    !reserved
}

/// Global unicast only, minus the tunnelling and documentation blocks.
fn is_public_v6(ip: Ipv6Addr) -> bool {
    let [first, second, ..] = ip.segments();
    first & 0xe000 == 0x2000
        && first != 0x2002
        && !(first == 0x2001 && matches!(second, 0 | 0x0db8))
}

/// Checks a URL a tenant supplied, at save time and before every request.
///
/// A host *name* that resolves to a private address passes here; that is caught
/// when [`OutboundClient`] connects.
pub fn check_url(url: &str) -> Result<Url, OutboundError> {
    checked(url, None)
}

/// `allowed` is only ever set by the test constructor.
fn checked(url: &str, allowed: Option<SocketAddr>) -> Result<Url, OutboundError> {
    let url = Url::parse(url).map_err(|e| refused(format!("invalid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(refused("URL must be http:// or https://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refused("URL must not contain a user name or password"));
    }
    // `Url` has already lower-cased the name and rewritten every IPv4 spelling
    // to dotted form, so what is read here is what would be connected to.
    let host = url.host_str().ok_or_else(|| refused("URL has no host"))?;
    match host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        Ok(ip) => {
            let is_allowed = url
                .port_or_known_default()
                .is_some_and(|port| allowed == Some(SocketAddr::new(ip, port)));
            if !is_allowed && !is_public(ip) {
                return Err(refused(format!("{ip} is not a public address")));
            }
        }
        Err(_) => {
            // Dot-less names are how containers on the same network are reached.
            let name = host.trim_end_matches('.');
            let internal = !name.contains('.')
                || [".localhost", ".local", ".internal"].iter().any(|s| name.ends_with(s));
            if internal {
                return Err(refused(format!("{name} is not a public host name")));
            }
        }
    }
    Ok(url)
}

/// Resolves a name and keeps only its public addresses. The connection is made
/// to exactly these, so the answer cannot change between check and use.
struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let public: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|a| is_public(a.ip()))
                .collect();
            if public.is_empty() {
                return Err(refused(format!("{} has no public address", name.as_str())).into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// An HTTP client that only reaches public addresses, redirects included.
#[derive(Clone)]
pub struct OutboundClient {
    inner: reqwest::Client,
    allowed: Option<SocketAddr>,
}

impl OutboundClient {
    pub fn new(timeout: Duration) -> Result<Self, OutboundError> {
        Self::build(timeout, None)
    }

    /// For tests only: also lets `addr`, written as an IP, through.
    #[cfg(any(test, feature = "test-util"))]
    pub fn allowing(timeout: Duration, addr: SocketAddr) -> Result<Self, OutboundError> {
        Self::build(timeout, Some(addr))
    }

    fn build(timeout: Duration, allowed: Option<SocketAddr>) -> Result<Self, OutboundError> {
        let redirects = redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                return attempt.error(refused("too many redirects"));
            }
            match checked(attempt.url().as_str(), allowed) {
                Ok(_) => attempt.follow(),
                Err(e) => attempt.error(e),
            }
        });
        let inner = reqwest::Client::builder()
            .timeout(timeout)
            // A proxy would resolve names itself and skip the resolver below.
            .no_proxy()
            .dns_resolver(std::sync::Arc::new(PublicResolver))
            .redirect(redirects)
            .build()?;
        Ok(Self { inner, allowed })
    }

    /// Starts a request. The URL is checked here because the resolver is never
    /// asked about a host that is already an IP address.
    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, OutboundError> {
        Ok(self.inner.request(method, checked(url, self.allowed)?))
    }
}

/// The reason, when a send failed because the address was refused. Retrying
/// such a request cannot help.
pub fn refusal(err: &reqwest::Error) -> Option<String> {
    let mut source = std::error::Error::source(err);
    while let Some(e) = source {
        if let Some(found) = e.downcast_ref::<OutboundError>() {
            return Some(found.to_string());
        }
        source = e.source();
    }
    None
}

/// Reads at most `max_bytes` of a response body, so a remote server cannot
/// decide how much we hold or store. NUL is removed because Postgres TEXT
/// refuses it.
pub async fn read_capped(mut response: Response, max_bytes: usize) -> String {
    let mut bytes = Vec::new();
    while bytes.len() < max_bytes {
        // A body that breaks off still yields what arrived.
        let Ok(Some(chunk)) = response.chunk().await else { break };
        let room = max_bytes - bytes.len();
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    let mut text = String::from_utf8_lossy(&bytes).replace('\0', "");
    // A character cut in half becomes a longer replacement character.
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

#[cfg(test)]
mod tests;
