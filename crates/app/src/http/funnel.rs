use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

pub const HSTS_VALUE: &str = "max-age=31536000; includeSubDomains";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCidr;

impl std::fmt::Display for InvalidCidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid CIDR entry")
    }
}

impl std::error::Error for InvalidCidr {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl Cidr {
    pub fn parse(raw: &str) -> Result<Self, InvalidCidr> {
        let (addr_str, prefix_str) = raw.trim().split_once('/').ok_or(InvalidCidr)?;
        let addr: IpAddr = addr_str.trim().parse().map_err(|_| InvalidCidr)?;
        let prefix: u8 = prefix_str.trim().parse().map_err(|_| InvalidCidr)?;
        match addr {
            IpAddr::V4(v4) => {
                if prefix > 32 {
                    return Err(InvalidCidr);
                }
                Ok(Self::ipv4(v4, prefix))
            }
            IpAddr::V6(v6) => {
                if prefix > 128 {
                    return Err(InvalidCidr);
                }
                if prefix >= 96
                    && let Some(v4) = v6.to_ipv4_mapped()
                {
                    return Ok(Self::ipv4(v4, prefix - 96));
                }
                let mask = if prefix == 0 {
                    0u128
                } else {
                    u128::MAX << (128 - prefix)
                };
                Ok(Self::V6 {
                    network: u128::from(v6) & mask,
                    mask,
                })
            }
        }
    }

    fn ipv4(v4: Ipv4Addr, prefix: u8) -> Self {
        let mask = if prefix == 0 {
            0u32
        } else {
            u32::MAX << (32 - prefix)
        };
        Self::V4 {
            network: u32::from(v4) & mask,
            mask,
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, canonical_ip(ip)) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == network,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustedProxies {
    cidrs: Arc<[Cidr]>,
}

impl TrustedProxies {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn parse(raw: &str) -> Result<Self, InvalidCidr> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::empty());
        }
        let mut cidrs = Vec::new();
        for part in trimmed.split(',') {
            let item = part.trim();
            if item.is_empty() {
                return Err(InvalidCidr);
            }
            cidrs.push(Cidr::parse(item)?);
        }
        Ok(Self {
            cidrs: Arc::from(cidrs),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.cidrs.is_empty()
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.cidrs.iter().any(|cidr| cidr.contains(ip))
    }
}

pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr(pub Option<IpAddr>);

impl ClientAddr {
    pub fn from_request(request: &Request) -> Self {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        let trusted = request.extensions().get::<TrustedProxies>();
        Self(resolve_client_ip(peer, request.headers(), trusted))
    }

    pub fn bucket_ip(self) -> IpAddr {
        match self.0.map(canonical_ip) {
            Some(IpAddr::V4(v4)) => IpAddr::V4(v4),
            Some(IpAddr::V6(v6)) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64))),
            None => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ClientAddr {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        let trusted = parts.extensions.get::<TrustedProxies>();
        Ok(Self(resolve_client_ip(peer, &parts.headers, trusted)))
    }
}

pub fn resolve_client_ip(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted: Option<&TrustedProxies>,
) -> Option<IpAddr> {
    match trusted {
        Some(list) => client_ip(peer, headers, list),
        None => peer.map(canonical_ip),
    }
}

pub fn client_ip(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted: &TrustedProxies,
) -> Option<IpAddr> {
    let peer = canonical_ip(peer?);
    if !trusted.contains(peer) {
        return Some(peer);
    }
    for hop in headers
        .get_all("x-forwarded-for")
        .iter()
        .rev()
        .flat_map(|v| v.as_bytes().split(|&b| b == b',').rev())
        .map(<[u8]>::trim_ascii)
        .filter(|s| !s.is_empty())
    {
        let Ok(text) = std::str::from_utf8(hop) else {
            return Some(peer);
        };
        let Ok(ip) = text.parse::<IpAddr>() else {
            return Some(peer);
        };
        let ip = canonical_ip(ip);
        if !trusted.contains(ip) {
            return Some(ip);
        }
    }
    Some(peer)
}

fn is_csrf_exempt_path(path: &str) -> bool {
    matches!(path, "/api/pay/webhook" | "/a2a" | "/mcp") || path.starts_with("/oauth/")
}

pub async fn origin_guard(
    State(public_origin): State<Option<String>>,
    request: Request,
    next: Next,
) -> Response {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) || is_csrf_exempt_path(request.uri().path())
    {
        return next.run(request).await;
    }

    if let Some(sfs) = request.headers().get("sec-fetch-site") {
        let valid_sfs = request.headers().get_all("sec-fetch-site").iter().count() == 1
            && sfs
                .to_str()
                .ok()
                .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("same-origin"));
        if !valid_sfs {
            return forbidden_origin();
        }
    }

    let mut origins = request.headers().get_all(header::ORIGIN).iter();
    if let Some(origin) = origins.next() {
        let allowed = origins.next().is_none()
            && origin.to_str().ok().is_some_and(|raw| {
                origin_matches_request(raw, public_origin.as_deref(), request.headers())
            });
        if !allowed {
            return forbidden_origin();
        }
        return next.run(request).await;
    }

    let mut referers = request.headers().get_all(header::REFERER).iter();
    if let Some(referer) = referers.next() {
        let allowed = referers.next().is_none()
            && referer
                .to_str()
                .ok()
                .and_then(origin_from_url)
                .is_some_and(|ref_origin| {
                    origin_matches_request(ref_origin, public_origin.as_deref(), request.headers())
                });
        if !allowed {
            return forbidden_origin();
        }
    }

    next.run(request).await
}

pub async fn apply_transport_security(mut response: Response, hsts: bool) -> Response {
    let headers = response.headers_mut();
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    if hsts {
        headers.insert(
            HeaderName::from_static("strict-transport-security"),
            HeaderValue::from_static(HSTS_VALUE),
        );
    }
    response
}

fn forbidden_origin() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "forbidden_origin" })),
    )
        .into_response()
}

fn is_same_origin_fetch(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("sec-fetch-site").iter();
    let Some(first) = values.next() else {
        return false;
    };
    values.next().is_none()
        && first
            .to_str()
            .ok()
            .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("same-origin"))
}

fn origin_from_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    let scheme_end = trimmed.find("://")?;
    let rest = &trimmed[scheme_end + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(&trimmed[..scheme_end + 3 + end])
}

fn origin_matches_request(
    raw_origin: &str,
    public_origin: Option<&str>,
    headers: &HeaderMap,
) -> bool {
    let candidate = raw_origin.trim();
    if candidate.eq_ignore_ascii_case("null") {
        return is_same_origin_fetch(headers);
    }
    if let Some(expected) = public_origin {
        return candidate.eq_ignore_ascii_case(expected.trim_end_matches('/'));
    }
    let Some((scheme, authority)) = candidate.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    if !is_loopback_host(authority) {
        return false;
    }
    match headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        Some(host) => is_loopback_host(host) && authority.eq_ignore_ascii_case(host),
        None => true,
    }
}

fn is_loopback_host(authority: &str) -> bool {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        ipv6
    } else {
        authority
            .split_once(':')
            .map_or(authority, |(host, _)| host)
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn client_ip_ignores_forwarded_header_when_peer_is_untrusted() {
        let empty = TrustedProxies::empty();
        let trusted = TrustedProxies::parse("10.0.0.0/8").unwrap();
        let peer: IpAddr = "192.168.1.5".parse().unwrap();
        let forwarded = headers(&[("x-forwarded-for", "198.51.100.4")]);

        assert_eq!(client_ip(Some(peer), &forwarded, &empty), Some(peer));
        assert_eq!(client_ip(Some(peer), &forwarded, &trusted), Some(peer));
        assert_eq!(client_ip(None, &forwarded, &trusted), None);
    }

    #[test]
    fn client_ip_walks_trusted_proxies_right_to_left() {
        let trusted = TrustedProxies::parse("127.0.0.1/32, 10.0.0.0/8, fd00::/8").unwrap();
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        let multi_hop = headers(&[("x-forwarded-for", "192.0.2.99, 198.51.100.7, 10.2.3.4")]);
        assert_eq!(
            client_ip(Some(peer), &multi_hop, &trusted),
            Some("198.51.100.7".parse().unwrap())
        );

        let v4_mapped: IpAddr = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001));
        assert_eq!(
            client_ip(Some(v4_mapped), &multi_hop, &trusted),
            Some("198.51.100.7".parse().unwrap())
        );
    }

    #[test]
    fn trusted_proxies_rejects_malformed_cidrs() {
        assert!(TrustedProxies::parse("").unwrap().is_empty());
        assert!(TrustedProxies::parse("0.0.0.0/0, ::/0").is_ok());
        for bad in [
            "127.0.0.1",
            "127.0.0.1/33",
            "::1/129",
            "127.0.0.1/32,",
            ",127.0.0.1/32",
            "not-an-ip/24",
            "10.0.0.0/-1",
        ] {
            assert!(TrustedProxies::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn bucket_ip_masks_ipv6_to_slash_64() {
        let a = ClientAddr(Some("2001:db8:abcd:12::1".parse().unwrap())).bucket_ip();
        let b = ClientAddr(Some("2001:db8:abcd:12:ffff::9".parse().unwrap())).bucket_ip();
        let c = ClientAddr(Some("2001:db8:abcd:13::1".parse().unwrap())).bucket_ip();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn origin_matching_checks_public_origin_and_referer() {
        let empty = HeaderMap::new();
        assert!(origin_matches_request(
            "https://agent.openedu4u.com",
            Some("https://agent.openedu4u.com/"),
            &empty
        ));
        assert!(!origin_matches_request(
            "https://evil.example",
            Some("https://agent.openedu4u.com"),
            &empty
        ));
        assert_eq!(
            origin_from_url("https://evil.example/attack?x=1"),
            Some("https://evil.example")
        );
    }
}
