//! Pure-Rust per-user login IP / CIDR allowlist parsing and matching (zero external crates).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const MAX_ALLOWLIST_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedCidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

fn parse_single_cidr(raw: &str) -> Result<(ParsedCidr, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty IP/CIDR entry".to_string());
    }
    if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
        let ip: IpAddr = ip_part
            .trim()
            .parse()
            .map_err(|_| format!("Invalid IP address: '{trimmed}'"))?;
        let prefix: u32 = prefix_part
            .trim()
            .parse()
            .map_err(|_| format!("Invalid CIDR prefix length: '{trimmed}'"))?;
        match ip {
            IpAddr::V4(v4) => {
                if prefix > 32 {
                    return Err(format!("IPv4 prefix must be 0..=32: '{trimmed}'"));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix)
                };
                let net = u32::from(v4) & mask;
                let canonical = format!("{}/{prefix}", Ipv4Addr::from(net));
                Ok((ParsedCidr::V4 { network: net, mask }, canonical))
            }
            IpAddr::V6(v6) => {
                if prefix > 128 {
                    return Err(format!("IPv6 prefix must be 0..=128: '{trimmed}'"));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u128 << (128 - prefix)
                };
                let net = u128::from(v6) & mask;
                let canonical = format!("{}/{prefix}", Ipv6Addr::from(net));
                Ok((ParsedCidr::V6 { network: net, mask }, canonical))
            }
        }
    } else {
        let ip: IpAddr = trimmed
            .parse()
            .map_err(|_| format!("Invalid IP address: '{trimmed}'"))?;
        match ip {
            IpAddr::V4(v4) => Ok((
                ParsedCidr::V4 {
                    network: u32::from(v4),
                    mask: !0u32,
                },
                format!("{v4}/32"),
            )),
            IpAddr::V6(v6) => Ok((
                ParsedCidr::V6 {
                    network: u128::from(v6),
                    mask: !0u128,
                },
                format!("{v6}/128"),
            )),
        }
    }
}

fn cidr_contains(cidr: ParsedCidr, ip: IpAddr) -> bool {
    let normalized = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    };
    match (cidr, normalized) {
        (ParsedCidr::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == network,
        (ParsedCidr::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == network,
        _ => false,
    }
}

/// Parses newline- or comma-separated IPv4/IPv6 addresses or CIDR blocks into normalized strings.
pub fn parse_allowlist_input(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for token in raw.split(['\n', '\r', ',']) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        if out.len() >= MAX_ALLOWLIST_ENTRIES {
            return Err(format!(
                "At most {MAX_ALLOWLIST_ENTRIES} IP/CIDR entries are allowed."
            ));
        }
        let (_, canonical) = parse_single_cidr(t)?;
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    Ok(out)
}

/// Returns `true` when `entries` is empty (no restriction) or when `ip` matches any CIDR entry.
#[must_use]
pub fn ip_matches_allowlist(ip: IpAddr, entries: &[String]) -> bool {
    if entries.is_empty() {
        return true;
    }
    entries.iter().any(|entry| {
        parse_single_cidr(entry)
            .ok()
            .is_some_and(|(cidr, _)| cidr_contains(cidr, ip))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_normalizes_and_matches_ipv4_and_ipv6_cidrs() {
        let list = parse_allowlist_input("203.0.113.42\n198.51.100.99/24, 2001:db8::1/64")
            .expect("valid list");
        assert_eq!(
            list,
            vec![
                "203.0.113.42/32".to_string(),
                "198.51.100.0/24".to_string(),
                "2001:db8::/64".to_string()
            ]
        );

        assert!(ip_matches_allowlist(
            "203.0.113.42".parse().expect("ip"),
            &list
        ));
        assert!(ip_matches_allowlist(
            "::ffff:203.0.113.42".parse().expect("ip"),
            &list
        ));
        assert!(ip_matches_allowlist(
            "198.51.100.200".parse().expect("ip"),
            &list
        ));
        assert!(ip_matches_allowlist(
            "2001:db8::dead:beef".parse().expect("ip"),
            &list
        ));
        assert!(!ip_matches_allowlist(
            "192.0.2.1".parse().expect("ip"),
            &list
        ));
        assert!(ip_matches_allowlist("192.0.2.1".parse().expect("ip"), &[]));
    }

    #[test]
    fn rejects_invalid_cidr_entries() {
        assert!(parse_allowlist_input("not-an-ip").is_err());
        assert!(parse_allowlist_input("203.0.113.1/33").is_err());
        assert!(parse_allowlist_input("2001:db8::/129").is_err());
    }
}
