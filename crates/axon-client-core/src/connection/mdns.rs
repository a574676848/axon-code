//! 客户端局域网 mDNS 服务发现（`_axon._tcp.local.`）。
//!
//! 通过单次 UDP 查询收集局域网内启用 mDNS 的 Axon 实例（主机名、IPv4、HTTP 端口与
//! 单端口 WebSocket 路径），用于移动与桌面连接页的局域网候选填充；发现流程只读取
//! 公开网络拓扑元数据，不涉及任何认证凭据。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};

/// Axon mDNS 服务类型。
pub const AXON_MDNS_SERVICE_TYPE: &str = "_axon._tcp.local.";
/// mDNS IPv4 多播地址。
pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// mDNS 标准 UDP 端口。
pub const MDNS_PORT: u16 = 5353;

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_CLASS_IN: u16 = 1;
const MAX_POINTER_JUMPS: usize = 16;

/// 局域网 mDNS 发现的单台 Axon 宿主信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredHost {
    /// 服务实例展示名。
    pub instance_name: String,
    /// 目标主机名（如 `studiomac.local.`）。
    pub host_name: String,
    /// 解析到的局域网 IPv4 地址。
    pub ip: IpAddr,
    /// HTTP/WS 共用端口号。
    pub port: u16,
    /// TXT 声明协议（默认 `http`）。
    pub proto: String,
    /// TXT 声明 WebSocket 路径（默认 `/gateway/v1/ws`）。
    pub ws_path: String,
    /// TXT 声明发现版本（默认 `1`）。
    pub version: String,
    /// 组装好的 HTTP 基址。
    pub http_base: String,
    /// 组装好的 WebSocket 基址。
    pub ws_base: String,
}

/// 在标准 mDNS 多播地址（`224.0.0.251:5353`）上发现局域网内的 Axon 实例。
///
/// # Errors
///
/// UDP 套接字创建、绑定或发送查询失败时返回错误信息；若超时内未收到响应则返回空列表。
pub fn discover_lan_hosts(timeout: Duration) -> Result<Vec<DiscoveredHost>, String> {
    discover_lan_hosts_on(
        SocketAddr::from((MDNS_MULTICAST_V4, MDNS_PORT)),
        timeout,
        true,
    )
}

/// 向指定 mDNS/单播目标发起 `_axon._tcp.local.` PTR 查询并在时限内收集所有去重宿主。
///
/// # Errors
///
/// UDP 套接字初始化或发送查询报文失败时返回错误。
pub fn discover_lan_hosts_on(
    target: SocketAddr,
    timeout: Duration,
    join_multicast: bool,
) -> Result<Vec<DiscoveredHost>, String> {
    let bind_ip = if target.ip().is_loopback() && !join_multicast {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let socket = bind_client_socket(SocketAddr::from((bind_ip, 0)), join_multicast)?;
    // 客户端绑定临时端口 `0`，统一置位 QU=1 请求单播应答，确保标准 mDNS 应答器与 Axon 宿主都能直回该端口。
    let query = build_ptr_query_packet(AXON_MDNS_SERVICE_TYPE, true);
    socket
        .send_to(&query, target)
        .map_err(|error| format!("发送 mDNS 查询失败: {error}"))?;

    let mut state = DiscoveryCollector::default();
    let deadline = Instant::now() + timeout.max(Duration::from_millis(50));
    let mut buf = [0_u8; 9000];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice_timeout = (deadline - now).min(Duration::from_millis(120));
        let _ = socket.set_read_timeout(Some(slice_timeout));
        match socket.recv_from(&mut buf) {
            Ok((len, _)) => {
                state.ingest_packet(&buf[..len]);
            }
            Err(error) if is_transient_udp_error(&error) => {}
            Err(error) => return Err(format!("接收 mDNS 响应失败: {error}")),
        }
    }

    Ok(state.finalize(!join_multicast))
}

fn is_transient_udp_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
    ) || matches!(error.raw_os_error(), Some(10040 | 10054))
}

fn bind_client_socket(bind_addr: SocketAddr, join_multicast: bool) -> Result<UdpSocket, String> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|error| format!("创建 mDNS 查询套接字失败: {error}"))?;
    let _ = socket.set_reuse_address(true);
    socket
        .bind(&bind_addr.into())
        .map_err(|error| format!("绑定 mDNS 查询端口失败: {error}"))?;
    let udp: UdpSocket = socket.into();
    if join_multicast {
        let _ = udp.join_multicast_v4(&MDNS_MULTICAST_V4, &Ipv4Addr::UNSPECIFIED);
    }
    Ok(udp)
}

fn build_ptr_query_packet(service_type: &str, unicast_response: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());

    for label in service_type.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let len = u8::try_from(bytes.len().min(63)).unwrap_or(63);
        out.push(len);
        out.extend_from_slice(&bytes[..usize::from(len)]);
    }
    out.push(0);
    out.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    let qclass = if unicast_response {
        DNS_CLASS_IN | 0x8000
    } else {
        DNS_CLASS_IN
    };
    out.extend_from_slice(&qclass.to_be_bytes());
    out
}

#[derive(Default)]
struct DiscoveryCollector {
    instances: HashSet<String>,
    srvs: HashMap<String, (String, u16)>,
    txts: HashMap<String, HashMap<String, String>>,
    addrs: HashMap<String, Ipv4Addr>,
}

impl DiscoveryCollector {
    fn ingest_packet(&mut self, packet: &[u8]) {
        let Some(records) = parse_mdns_response_records(packet) else {
            return;
        };
        for record in records {
            let name_lower = record.name.to_ascii_lowercase();
            match record.data {
                ParsedRdata::Ptr(instance) => {
                    if name_lower == AXON_MDNS_SERVICE_TYPE {
                        let key = instance.to_ascii_lowercase();
                        if record.ttl == 0 {
                            self.instances.remove(&key);
                        } else {
                            self.instances.insert(key);
                        }
                    }
                }
                ParsedRdata::Srv { target, port } => {
                    if record.ttl == 0 {
                        self.srvs.remove(&name_lower);
                    } else {
                        self.srvs
                            .insert(name_lower, (target.to_ascii_lowercase(), port));
                    }
                }
                ParsedRdata::Txt(kv) => {
                    if record.ttl == 0 {
                        self.txts.remove(&name_lower);
                    } else {
                        self.txts.insert(name_lower, kv);
                    }
                }
                ParsedRdata::A(ipv4) => {
                    if record.ttl == 0 {
                        self.addrs.remove(&name_lower);
                    } else {
                        self.addrs.insert(name_lower, ipv4);
                    }
                }
            }
        }
    }

    fn finalize(self, allow_loopback: bool) -> Vec<DiscoveredHost> {
        let mut dedup: BTreeMap<(String, String), DiscoveredHost> = BTreeMap::new();
        for instance_fqdn in self.instances {
            let Some((target_host, port)) = self.srvs.get(&instance_fqdn) else {
                continue;
            };
            if *port == 0 {
                continue;
            }
            let Some(&ipv4) = self.addrs.get(target_host) else {
                continue;
            };
            if ipv4.is_unspecified()
                || ipv4.is_multicast()
                || (!allow_loopback && ipv4.is_loopback())
            {
                continue;
            }
            let txt = self.txts.get(&instance_fqdn);
            let raw_proto = txt
                .and_then(|map| map.get("proto"))
                .map_or("http", String::as_str);
            let Some(proto) = normalize_proto(raw_proto) else {
                continue;
            };
            let raw_ws_path = txt
                .and_then(|map| map.get("ws_path"))
                .map_or("/gateway/v1/ws", String::as_str);
            let Some(normalized_ws_path) = normalize_ws_path(raw_ws_path) else {
                continue;
            };
            let version = txt
                .and_then(|map| map.get("v"))
                .cloned()
                .unwrap_or_else(|| "1".to_owned());
            let ws_scheme = if proto == "https" { "wss" } else { "ws" };
            let http_base = format!("{proto}://{ipv4}:{port}");
            // ws_base 只保存协议与权威段，ws_path 由 DiscoveredHost.ws_path 单独承载，避免与调用方拼装路径重复。
            let ws_base = format!("{ws_scheme}://{ipv4}:{port}");
            let instance_name = instance_fqdn
                .strip_suffix(&format!(".{AXON_MDNS_SERVICE_TYPE}"))
                .unwrap_or(&instance_fqdn)
                .to_owned();
            dedup.insert(
                (http_base.clone(), instance_name.clone()),
                DiscoveredHost {
                    instance_name,
                    host_name: target_host.clone(),
                    ip: IpAddr::V4(ipv4),
                    port: *port,
                    proto: proto.to_owned(),
                    ws_path: normalized_ws_path,
                    version,
                    http_base,
                    ws_base,
                },
            );
        }
        dedup.into_values().collect()
    }
}

fn normalize_proto(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("http") {
        Some("http")
    } else if trimmed.eq_ignore_ascii_case("https") {
        Some("https")
    } else {
        None
    }
}

fn normalize_ws_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some("/gateway/v1/ws".to_owned());
    }
    let path = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    if path.starts_with("//")
        || path.contains(['?', '#', '@', '\\'])
        || path.chars().any(char::is_whitespace)
        || path.chars().any(char::is_control)
        || path.split('/').any(|segment| segment == "..")
    {
        return None;
    }
    Some(path)
}

struct ParsedRecord {
    name: String,
    ttl: u32,
    data: ParsedRdata,
}

enum ParsedRdata {
    Ptr(String),
    Srv { target: String, port: u16 },
    Txt(HashMap<String, String>),
    A(Ipv4Addr),
}

fn parse_mdns_response_records(packet: &[u8]) -> Option<Vec<ParsedRecord>> {
    if packet.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        return None;
    }
    let qd_count = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    if qd_count > 64 {
        return None;
    }
    let an_count = usize::from(u16::from_be_bytes([packet[6], packet[7]]));
    let ns_count = usize::from(u16::from_be_bytes([packet[8], packet[9]]));
    let ar_count = usize::from(u16::from_be_bytes([packet[10], packet[11]]));
    let total_rrs = an_count.saturating_add(ns_count).saturating_add(ar_count);
    if total_rrs == 0 {
        return Some(Vec::new());
    }

    let mut cursor = 12_usize;
    for _ in 0..qd_count {
        let (_, next) = decode_dns_name(packet, cursor)?;
        if next + 4 > packet.len() {
            return None;
        }
        cursor = next + 4;
    }

    let mut records = Vec::with_capacity(total_rrs.min(64));
    for _ in 0..total_rrs.min(128) {
        let (name, next) = decode_dns_name(packet, cursor)?;
        if next + 10 > packet.len() {
            return None;
        }
        let rr_type = u16::from_be_bytes([packet[next], packet[next + 1]]);
        let rr_class = u16::from_be_bytes([packet[next + 2], packet[next + 3]]) & 0x7FFF;
        let ttl = u32::from_be_bytes([
            packet[next + 4],
            packet[next + 5],
            packet[next + 6],
            packet[next + 7],
        ]);
        let rdlen = usize::from(u16::from_be_bytes([packet[next + 8], packet[next + 9]]));
        let rdata_start = next + 10;
        let rdata_end = rdata_start.checked_add(rdlen)?;
        if rdata_end > packet.len() {
            return None;
        }

        if rr_class == DNS_CLASS_IN {
            let parsed = match rr_type {
                DNS_TYPE_PTR => {
                    decode_dns_name(packet, rdata_start).map(|(target, _)| ParsedRdata::Ptr(target))
                }
                DNS_TYPE_SRV if rdlen >= 6 => {
                    let port =
                        u16::from_be_bytes([packet[rdata_start + 4], packet[rdata_start + 5]]);
                    decode_dns_name(packet, rdata_start + 6)
                        .map(|(target, _)| ParsedRdata::Srv { target, port })
                }
                DNS_TYPE_TXT => Some(ParsedRdata::Txt(decode_txt_rdata(
                    &packet[rdata_start..rdata_end],
                ))),
                DNS_TYPE_A if rdlen == 4 => Some(ParsedRdata::A(Ipv4Addr::new(
                    packet[rdata_start],
                    packet[rdata_start + 1],
                    packet[rdata_start + 2],
                    packet[rdata_start + 3],
                ))),
                _ => None,
            };
            if let Some(data) = parsed {
                records.push(ParsedRecord { name, ttl, data });
            }
        }
        cursor = rdata_end;
    }

    Some(records)
}

/// 解码带压缩指针的 DNS 域名；指针跳转上限 `MAX_POINTER_JUMPS = 16`，防止恶意循环指针死循环。
fn decode_dns_name(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut idx = start;
    let mut end_after_name = None;
    let mut jumps = 0_usize;

    loop {
        let len_byte = *packet.get(idx)?;
        if (len_byte & 0xC0) == 0xC0 {
            if jumps >= MAX_POINTER_JUMPS {
                return None;
            }
            let second = *packet.get(idx + 1)?;
            let offset = usize::from(u16::from_be_bytes([len_byte & 0x3F, second]));
            if offset >= packet.len() {
                return None;
            }
            if end_after_name.is_none() {
                end_after_name = Some(idx + 2);
            }
            idx = offset;
            jumps += 1;
            continue;
        }
        if (len_byte & 0xC0) != 0 {
            return None;
        }
        idx += 1;
        if len_byte == 0 {
            let final_cursor = end_after_name.unwrap_or(idx);
            let name = if labels.is_empty() {
                ".".to_owned()
            } else {
                format!("{}.", labels.join("."))
            };
            return Some((name, final_cursor));
        }
        let label_len = usize::from(len_byte);
        let slice = packet.get(idx..idx + label_len)?;
        labels.push(String::from_utf8_lossy(slice).into_owned());
        idx += label_len;
    }
}

fn decode_txt_rdata(rdata: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut cursor = 0_usize;
    while cursor < rdata.len() {
        let len = usize::from(rdata[cursor]);
        cursor += 1;
        if len == 0 || cursor + len > rdata.len() {
            break;
        }
        let entry = String::from_utf8_lossy(&rdata[cursor..cursor + len]);
        if let Some((key, value)) = entry.split_once('=') {
            out.insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
        cursor += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.trim_end_matches('.').split('.') {
            let bytes = label.as_bytes();
            let len = u8::try_from(bytes.len()).unwrap_or(63);
            out.push(len);
            out.extend_from_slice(&bytes[..usize::from(len)]);
        }
        out.push(0);
        out
    }

    fn build_response(ttl_secs: u32, port: u16, ip: Ipv4Addr) -> Vec<u8> {
        let instance = "studio._axon._tcp.local.";
        let host = "studiomac.local.";
        let mut packet = Vec::new();
        packet.extend_from_slice(&0_u16.to_be_bytes());
        packet.extend_from_slice(&0x8400_u16.to_be_bytes());
        packet.extend_from_slice(&0_u16.to_be_bytes());
        packet.extend_from_slice(&4_u16.to_be_bytes());
        packet.extend_from_slice(&0_u16.to_be_bytes());
        packet.extend_from_slice(&0_u16.to_be_bytes());

        // PTR with raw uncompressed name
        let ptr_rdata = encode_name(instance);
        packet.extend_from_slice(&encode_name(AXON_MDNS_SERVICE_TYPE));
        packet.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
        packet.extend_from_slice(&1_u16.to_be_bytes());
        packet.extend_from_slice(&ttl_secs.to_be_bytes());
        packet.extend_from_slice(&u16::try_from(ptr_rdata.len()).unwrap_or(0).to_be_bytes());
        packet.extend_from_slice(&ptr_rdata);

        // SRV
        let mut srv = Vec::new();
        srv.extend_from_slice(&0_u32.to_be_bytes());
        srv.extend_from_slice(&port.to_be_bytes());
        srv.extend_from_slice(&encode_name(host));
        packet.extend_from_slice(&encode_name(instance));
        packet.extend_from_slice(&DNS_TYPE_SRV.to_be_bytes());
        packet.extend_from_slice(&0x8001_u16.to_be_bytes());
        packet.extend_from_slice(&ttl_secs.to_be_bytes());
        packet.extend_from_slice(&u16::try_from(srv.len()).unwrap_or(0).to_be_bytes());
        packet.extend_from_slice(&srv);

        // TXT
        let mut txt = Vec::new();
        for item in ["v=1", "proto=http", "ws_path=/gateway/v1/ws"] {
            txt.push(u8::try_from(item.len()).unwrap_or(0));
            txt.extend_from_slice(item.as_bytes());
        }
        packet.extend_from_slice(&encode_name(instance));
        packet.extend_from_slice(&DNS_TYPE_TXT.to_be_bytes());
        packet.extend_from_slice(&0x8001_u16.to_be_bytes());
        packet.extend_from_slice(&ttl_secs.to_be_bytes());
        packet.extend_from_slice(&u16::try_from(txt.len()).unwrap_or(0).to_be_bytes());
        packet.extend_from_slice(&txt);

        // A
        packet.extend_from_slice(&encode_name(host));
        packet.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
        packet.extend_from_slice(&0x8001_u16.to_be_bytes());
        packet.extend_from_slice(&ttl_secs.to_be_bytes());
        packet.extend_from_slice(&4_u16.to_be_bytes());
        packet.extend_from_slice(&ip.octets());
        packet
    }

    #[test]
    fn compressed_pointer_loop_is_rejected_without_hanging() {
        // 指针指向自身偏移 12 -> 必须在 MAX_POINTER_JUMPS 后返回 None。
        let mut crafted = vec![0_u8; 14];
        crafted[12] = 0xC0;
        crafted[13] = 12;
        assert!(decode_dns_name(&crafted, 12).is_none());

        // 合法压缩指针测试
        let mut valid = vec![0_u8; 12];
        valid.extend_from_slice(&encode_name("local.")); // offset 12..19
        let ptr_start = valid.len();
        valid.push(4);
        valid.extend_from_slice(b"host");
        valid.push(0xC0);
        valid.push(12);
        let (decoded, next) = decode_dns_name(&valid, ptr_start).expect("解码压缩域名");
        assert_eq!(decoded, "host.local.");
        assert_eq!(next, valid.len());
    }

    #[test]
    fn discovers_host_from_udp_response_and_drops_on_goodbye() {
        let responder = UdpSocket::bind("127.0.0.1:0").expect("绑定测试应答端口");
        let responder_addr = responder.local_addr().expect("应答地址");
        let response_pkt = build_response(120, 3143, Ipv4Addr::new(192, 168, 1, 88));
        std::thread::spawn(move || {
            let mut buf = [0_u8; 512];
            if let Ok((_, peer)) = responder.recv_from(&mut buf) {
                let _ = responder.send_to(&response_pkt, peer);
            }
        });

        let hosts = discover_lan_hosts_on(responder_addr, Duration::from_millis(500), false)
            .expect("发现局域网实例");
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].instance_name, "studio");
        assert_eq!(hosts[0].port, 3143);
        assert_eq!(hosts[0].http_base, "http://192.168.1.88:3143");
        assert_eq!(hosts[0].ws_base, "ws://192.168.1.88:3143");
        assert_eq!(hosts[0].ws_path, "/gateway/v1/ws");

        let mut collector = DiscoveryCollector::default();
        collector.ingest_packet(&build_response(120, 3143, Ipv4Addr::new(192, 168, 1, 88)));
        collector.ingest_packet(&build_response(0, 3143, Ipv4Addr::new(192, 168, 1, 88)));
        assert!(collector.finalize(true).is_empty());
    }

    #[test]
    fn query_sets_qu_bit_and_parser_rejects_excessive_qd_and_invalid_txt() {
        let query = build_ptr_query_packet(AXON_MDNS_SERVICE_TYPE, true);
        let qclass = u16::from_be_bytes([query[query.len() - 2], query[query.len() - 1]]);
        assert_ne!(qclass & 0x8000, 0);

        let mut excessive_qd = vec![0_u8; 16];
        excessive_qd[2] = 0x84;
        excessive_qd[5] = 65; // qd_count = 65 > 64
        excessive_qd[7] = 1;
        assert!(parse_mdns_response_records(&excessive_qd).is_none());

        assert_eq!(normalize_proto("HTTPS"), Some("https"));
        assert_eq!(normalize_proto("javascript"), None);
        assert_eq!(normalize_ws_path("//evil.com/ws"), None);
        assert_eq!(normalize_ws_path("/gateway/../admin"), None);
        assert_eq!(
            normalize_ws_path("gateway/v1/ws").as_deref(),
            Some("/gateway/v1/ws")
        );
    }
}
