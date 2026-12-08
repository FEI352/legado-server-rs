use dashmap::DashMap;
use once_cell::sync::Lazy;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::{Duration, Instant};
use url::Url;

const DNS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_DNS_CACHE_SIZE: usize = 2000;

struct CachedDns {
    addrs: Vec<IpAddr>,
    expires_at: Instant,
}

static DNS_CACHE: Lazy<DashMap<String, CachedDns>> = Lazy::new(DashMap::new);

pub fn clear_dns_cache() {
    DNS_CACHE.clear();
}

pub fn dns_cache_size() -> usize {
    DNS_CACHE.len()
}

pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
        || (o[0] == 169 && o[1] == 254 && o[2] == 169 && o[3] == 254)
}

fn is_blocked_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_v4(v4);
    }
    let segs = v6.segments();
    v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
        || (segs[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfec0 // Site-local fec0::/10
}

/// Resolve hostname with in-memory TTL caching and reject private/loopback/link-local targets.
pub fn resolve_and_validate_safe_http_target(raw_url: &str, service_name: &str) -> Result<Url, String> {
    let url = crate::url_encoding::parse_tolerant_url(raw_url)
        .map_err(|_| format!("仅允许 HTTP(S) {service_name} 地址"))?;
    validate_safe_http_url(&url, service_name)?;
    Ok(url)
}

pub fn validate_safe_http_url(url: &Url, service_name: &str) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("仅允许 HTTP(S) {service_name} 地址"));
    }
    let host = url
        .host_str()
        .map(|h| h.trim().trim_matches(|c| c == '[' || c == ']').to_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("仅允许 HTTP(S) {service_name} 地址"))?;

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err("拒绝访问内网或本机地址".to_string());
        }
        return Ok(());
    }

    let now = Instant::now();
    let addrs = if let Some(entry) = DNS_CACHE.get(&host) {
        if entry.expires_at > now {
            entry.addrs.clone()
        } else {
            drop(entry);
            resolve_and_cache(&host, service_name)?
        }
    } else {
        resolve_and_cache(&host, service_name)?
    };

    for addr in addrs {
        if is_blocked_ip(addr) {
            return Err("拒绝访问内网或本机地址".to_string());
        }
    }
    Ok(())
}

fn resolve_and_cache(host: &str, service_name: &str) -> Result<Vec<IpAddr>, String> {
    let resolved: Vec<IpAddr> = (host, 80)
        .to_socket_addrs()
        .map_err(|e| format!("无法解析 {service_name} 域名: {host} ({e})"))?
        .map(|sa| sa.ip())
        .collect();
    if resolved.is_empty() {
        return Err(format!("无法解析 {service_name} 域名: {host} (DNS解析失败)"));
    }
    if DNS_CACHE.len() > MAX_DNS_CACHE_SIZE {
        DNS_CACHE.clear();
    }
    DNS_CACHE.insert(
        host.to_string(),
        CachedDns {
            addrs: resolved.clone(),
            expires_at: Instant::now() + DNS_CACHE_TTL,
        },
    );
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_loopback_private_and_metadata() {
        assert!(resolve_and_validate_safe_http_target("http://127.0.0.1:8080/x", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("http://10.0.0.1/x", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("http://192.168.1.1/x", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("http://169.254.169.254/latest", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("http://[::1]/x", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("file:///etc/passwd", "书源").is_err());
        assert!(resolve_and_validate_safe_http_target("https://1.1.1.1/test", "书源").is_ok());
    }
}
