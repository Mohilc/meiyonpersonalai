//! Strict URL validation & SSRF defense blocking internal IPs, loopback, metadata, IPv4-mapped IPv6 & NAT64.

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use url::Url;

pub const MAX_URL_LENGTH: usize = 2048;

const BLOCKED_HOSTNAMES: &[&str] = &[
    "localhost",
    "localhost.localdomain",
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "ip6-localhost",
    "ip6-loopback",
];

#[derive(Debug, Clone)]
pub struct UnsafeUrlError(pub String);

impl std::fmt::Display for UnsafeUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for UnsafeUrlError {}

pub fn is_unsafe_ip(ip: IpAddr, allow_localhost: bool) -> bool {
    let normalized = match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else {
                // NAT64 64:ff9b::/96 unwrap
                let segs = v6.segments();
                if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0] {
                    let bytes = v6.octets();
                    IpAddr::V4(Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]))
                } else {
                    IpAddr::V6(v6)
                }
            }
        }
        other => other,
    };

    match normalized {
        IpAddr::V4(v4) => {
            if allow_localhost && v4.is_loopback() {
                return false;
            }
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 0
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
        }
        IpAddr::V6(v6) => {
            if allow_localhost && v6.is_loopback() {
                return false;
            }
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00 // unique local
                || (segs[0] & 0xffc0) == 0xfe80 // link-local
        }
    }
}

pub fn validate_external_url(raw_url: &str, allow_localhost: bool) -> Result<String, UnsafeUrlError> {
    let clean = raw_url.trim();
    if clean.is_empty() {
        return Err(UnsafeUrlError("URL must be a non-empty string.".into()));
    }
    if clean.len() > MAX_URL_LENGTH {
        return Err(UnsafeUrlError("URL exceeds maximum allowed length (2048 characters).".into()));
    }
    if clean.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err(UnsafeUrlError("URL contains illegal control characters.".into()));
    }

    let parsed = Url::parse(clean)
        .map_err(|_| UnsafeUrlError("Invalid URL syntax.".into()))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(UnsafeUrlError(format!(
            "Unsupported or unsafe URL scheme '{}'. Only HTTP/HTTPS allowed.",
            scheme
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UnsafeUrlError("URLs with embedded credentials are not permitted.".into()));
    }

    let hostname = parsed
        .host_str()
        .ok_or_else(|| UnsafeUrlError("URL is missing a valid hostname.".into()))?
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();

    if hostname.is_empty() {
        return Err(UnsafeUrlError("URL is missing a valid hostname.".into()));
    }
    if !allow_localhost && BLOCKED_HOSTNAMES.contains(&hostname.as_str()) {
        return Err(UnsafeUrlError(format!(
            "Access to internal hostname '{}' is blocked by SSRF policy.",
            hostname
        )));
    }

    if let Ok(ip_lit) = hostname.parse::<IpAddr>() {
        if is_unsafe_ip(ip_lit, allow_localhost) {
            return Err(UnsafeUrlError(format!(
                "Access to private/internal IP '{}' is blocked by SSRF policy.",
                hostname
            )));
        }
        return Ok(clean.to_string());
    }

    let port = parsed.port_or_known_default().unwrap_or(if scheme == "https" { 443 } else { 80 });
    if let Ok(addrs) = (hostname.as_str(), port).to_socket_addrs() {
        for addr in addrs {
            if is_unsafe_ip(addr.ip(), allow_localhost) {
                return Err(UnsafeUrlError(format!(
                    "Hostname '{}' resolves to restricted internal IP '{}'.",
                    hostname,
                    addr.ip()
                )));
            }
        }
    }

    Ok(clean.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ssrf_blocks_private_and_metadata() {
        assert!(validate_external_url("http://127.0.0.1:8000", false).is_err());
        assert!(validate_external_url("http://169.254.169.254/latest/meta-data", false).is_err());
        assert!(validate_external_url("http://[::ffff:127.0.0.1]/admin", false).is_err());
        assert!(validate_external_url("file:///etc/passwd", false).is_err());
        assert!(validate_external_url("http://127.0.0.1:8000", true).is_ok());
        assert!(validate_external_url("https://boards.greenhouse.io/acme/jobs/1", false).is_ok());
    }
}
