//! Trusted-proxy client IP extraction with strict origin spoof defense (Spec #2 Section 8.2).

use std::net::{IpAddr, Ipv4Addr};

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::request::Parts;
use ipnet::IpNet;

use crate::error::ConfigError;
use crate::state::AppState;

/// Direct TCP peer IP inserted into request extensions by the listener (or `oneshot` tests).
#[derive(Debug, Clone, Copy)]
pub struct PeerIp(pub IpAddr);

/// Resolved client IP after trusted-proxy verification.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedClientIp(pub IpAddr);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientIpHeader {
    Peer,
    XForwardedFor,
    CfConnectingIp,
    TrueClientIp,
    Custom(String),
}

impl ClientIpHeader {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "" | "peer" => Self::Peer,
            "x-forwarded-for" => Self::XForwardedFor,
            "cf-connecting-ip" => Self::CfConnectingIp,
            "true-client-ip" => Self::TrueClientIp,
            _ => Self::Custom(lower),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientIpResolver {
    trusted_proxies: Vec<IpNet>,
    header: ClientIpHeader,
}

impl ClientIpResolver {
    pub fn new(trusted_cidrs: &[String], header_name: &str) -> Result<Self, ConfigError> {
        let mut trusted_proxies = Vec::with_capacity(trusted_cidrs.len());
        for cidr in trusted_cidrs {
            let parsed = cidr.parse::<IpNet>().map_err(|e| {
                ConfigError::Validation(format!("invalid trusted proxy CIDR '{cidr}': {e}"))
            })?;
            trusted_proxies.push(parsed);
        }
        Ok(Self {
            trusted_proxies,
            header: ClientIpHeader::parse(header_name),
        })
    }

    #[must_use]
    pub fn is_trusted_proxy(&self, ip: IpAddr) -> bool {
        let norm = normalize_ip(ip);
        self.trusted_proxies.iter().any(|net| net.contains(&norm))
    }

    /// Resolves client IP: ignores forwarding headers unconditionally unless `peer_ip` is in
    /// `trusted_proxies`.
    #[must_use]
    pub fn resolve(&self, peer_ip: IpAddr, headers: &HeaderMap) -> IpAddr {
        let normalized_peer = normalize_ip(peer_ip);
        if self.header == ClientIpHeader::Peer || !self.is_trusted_proxy(normalized_peer) {
            return normalized_peer;
        }

        match &self.header {
            ClientIpHeader::Peer => normalized_peer,
            ClientIpHeader::XForwardedFor => {
                let Some(val) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) else {
                    return normalized_peer;
                };
                // Walk right-to-left and stop at the first non-trusted hop.
                for part in val.split(',').rev() {
                    if let Ok(ip) = part.trim().parse::<IpAddr>() {
                        let candidate = normalize_ip(ip);
                        if !self.is_trusted_proxy(candidate) {
                            return candidate;
                        }
                    }
                }
                normalized_peer
            }
            ClientIpHeader::CfConnectingIp => single_header_ip(headers, "cf-connecting-ip")
                .map(normalize_ip)
                .unwrap_or(normalized_peer),
            ClientIpHeader::TrueClientIp => single_header_ip(headers, "true-client-ip")
                .map(normalize_ip)
                .unwrap_or(normalized_peer),
            ClientIpHeader::Custom(name) => single_header_ip(headers, name)
                .map(normalize_ip)
                .unwrap_or(normalized_peer),
        }
    }
}

impl FromRequestParts<AppState> for ResolvedClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer_ip = parts
            .extensions
            .get::<PeerIp>()
            .map(|p| p.0)
            .or_else(|| {
                parts
                    .extensions
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|ci| ci.0.ip())
            })
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

        Ok(Self(state.ip_resolver.resolve(peer_ip, &parts.headers)))
    }
}

fn single_header_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.trim().parse::<IpAddr>().ok())
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}
