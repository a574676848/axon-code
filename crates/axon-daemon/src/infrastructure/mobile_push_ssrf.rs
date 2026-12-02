//! 移动端推送 Webhook 与 UnifiedPush 回调端点的 SSRF 安全校验。
//!
//! 生产默认强制 `https://` 并拦截任何回环、私网、链路本地、CGNAT、ULA、文档保留段及
//! IPv4 映射 IPv6 地址；仅当测试显式注入 `allow_insecure_loopback` 时才放行本地回环测试探针。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use url::{Host, Url};

const GENERIC_SSRF_REJECT: &str = "推送回调端点未通过安全校验（仅允许公网 HTTPS 地址）";

/// 静态校验推送 HTTP 回调端点（供注册写盘前检查，不依赖外网 DNS）。
pub(crate) fn validate_push_endpoint_url(
    raw: &str,
    allow_insecure_loopback: bool,
) -> Result<Url, String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| GENERIC_SSRF_REJECT.to_owned())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(GENERIC_SSRF_REJECT.to_owned());
    }
    let Some(host) = parsed.host() else {
        return Err(GENERIC_SSRF_REJECT.to_owned());
    };

    if allow_insecure_loopback && is_loopback_host(&host) {
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(GENERIC_SSRF_REJECT.to_owned());
        }
        return Ok(parsed);
    }

    if parsed.scheme() != "https" {
        return Err(GENERIC_SSRF_REJECT.to_owned());
    }
    match host {
        Host::Ipv4(v4) => {
            if !is_public_global_ip(IpAddr::V4(v4)) {
                return Err(GENERIC_SSRF_REJECT.to_owned());
            }
        }
        Host::Ipv6(v6) => {
            if !is_public_global_ip(IpAddr::V6(v6)) {
                return Err(GENERIC_SSRF_REJECT.to_owned());
            }
        }
        Host::Domain(domain) => {
            if is_blocked_domain(domain) {
                return Err(GENERIC_SSRF_REJECT.to_owned());
            }
        }
    }
    Ok(parsed)
}

/// 分发前执行 DNS 解析校验，防止域名解析（或重绑定）到私网或回环地址。
pub(crate) fn validate_push_endpoint_resolved(
    raw: &str,
    allow_insecure_loopback: bool,
) -> Result<Url, String> {
    let parsed = validate_push_endpoint_url(raw, allow_insecure_loopback)?;
    let Some(port) = parsed.port_or_known_default() else {
        return Err(GENERIC_SSRF_REJECT.to_owned());
    };
    let ips: Vec<IpAddr> = match parsed.host() {
        Some(Host::Ipv4(v4)) => vec![IpAddr::V4(v4)],
        Some(Host::Ipv6(v6)) => vec![IpAddr::V6(v6)],
        Some(Host::Domain(domain)) => (domain, port)
            .to_socket_addrs()
            .map_err(|_| "推送回调端点域名解析失败，已拒绝投递".to_owned())?
            .map(|addr| addr.ip())
            .collect(),
        None => return Err(GENERIC_SSRF_REJECT.to_owned()),
    };
    if ips.is_empty() {
        return Err("推送回调端点未解析出任何有效地址，已拒绝投递".to_owned());
    }
    if allow_insecure_loopback && ips.iter().all(|ip| is_loopback_ip(*ip)) {
        return Ok(parsed);
    }
    if ips.iter().any(|ip| !is_public_global_ip(*ip)) {
        return Err(GENERIC_SSRF_REJECT.to_owned());
    }
    Ok(parsed)
}

/// 判断 IP 是否属于可安全出网的公网单播地址。
#[must_use]
pub(crate) fn is_public_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_global_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_global_ipv4(mapped);
            }
            is_public_global_ipv6(v6)
        }
    }
}

fn is_public_global_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_zero_net = o[0] == 0;
    let is_cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
    let is_ietf_proto = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let is_benchmark = o[0] == 198 && (o[1] & 0xfe) == 18;
    let is_reserved = o[0] >= 240;

    !v4.is_loopback()
        && !v4.is_private()
        && !v4.is_link_local()
        && !v4.is_broadcast()
        && !v4.is_documentation()
        && !v4.is_unspecified()
        && !v4.is_multicast()
        && !is_zero_net
        && !is_cgnat
        && !is_ietf_proto
        && !is_benchmark
        && !is_reserved
}

fn is_public_global_ipv6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return false;
    }
    let segs = v6.segments();
    let is_global_unicast = (segs[0] & 0xe000) == 0x2000;
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0;
    let is_6to4 = segs[0] == 0x2002;

    is_global_unicast
        && !is_ula
        && !is_link_local
        && !is_site_local
        && !is_doc
        && !is_teredo
        && !is_6to4
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(v4) => v4.is_loopback(),
        Host::Ipv6(v6) => is_loopback_ip(IpAddr::V6(*v6)),
        Host::Domain(domain) => domain
            .trim_end_matches('.')
            .eq_ignore_ascii_case("localhost"),
    }
}

fn is_blocked_domain(domain: &str) -> bool {
    let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".home.arpa")
        || normalized == "ip6-localhost"
        || normalized == "metadata.google.internal"
        || normalized == "metadata.goog"
}

#[cfg(test)]
mod tests {
    use super::{validate_push_endpoint_resolved, validate_push_endpoint_url};

    #[test]
    fn rejects_insecure_and_internal_push_endpoints_and_allows_public_https() {
        for bad in [
            "http://hooks.example.com/push",
            "https://127.0.0.1/push",
            "https://10.0.0.1/push",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/push",
            "https://[::1]/push",
            "https://[::ffff:127.0.0.1]/push",
            "https://[fe80::1]/push",
            "https://[fc00::1]/push",
            "https://localhost/push",
            "https://host.local/push",
            "https://user:pass@hooks.example.com/push",
        ] {
            assert!(
                validate_push_endpoint_url(bad, false).is_err(),
                "expected SSRF rejection for {bad}"
            );
        }

        assert!(validate_push_endpoint_url("https://hooks.example.com/push", false).is_ok());
        assert!(validate_push_endpoint_resolved("http://127.0.0.1:8080/webhook", true).is_ok());
        assert!(validate_push_endpoint_resolved("https://169.254.169.254/meta", true).is_err());
    }
}
