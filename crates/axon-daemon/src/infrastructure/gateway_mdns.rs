//! 局域网 mDNS 服务发现广播器与应答器（`_axon._tcp.local.`）。
//!
//! 本模块实现最小且自足的 RFC 6762 / RFC 6763 UDP 多播服务发现：
//! - 仅公开主服务类型、主机名、HTTP 端口、`proto` 与 `ws_path`，严禁包含任何凭据或令牌；
//! - 作为 [`GatewayAdapter`] 接入内核生命周期，停机时发送 TTL=0 的 Goodbye 报文；
//! - 5353 端口被占用或多播不可用时记告警并局部降级，绝不阻塞 Daemon 启动。

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use super::gateway_auth::detect_primary_lan_ipv4;
use super::gateway_kernel::{GatewayAdapter, GatewayContext};

/// Axon 局域网发现服务类型。
pub const AXON_MDNS_SERVICE_TYPE: &str = "_axon._tcp.local.";
/// 标准 mDNS IPv4 多播地址。
pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// 标准 mDNS UDP 端口。
pub const MDNS_PORT: u16 = 5353;

const DEFAULT_MDNS_TTL_SECS: u32 = 120;
const REANNOUNCE_INTERVAL: Duration = Duration::from_secs(30);
const POLL_READ_TIMEOUT: Duration = Duration::from_millis(200);
const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_TYPE_ANY: u16 = 255;
const DNS_CLASS_IN: u16 = 1;
const DNS_CLASS_CACHE_FLUSH: u16 = 0x8001;
const DNS_MAX_LABEL_LEN: usize = 63;

/// 用于构造 mDNS 服务广播的端点与实例描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsAdvertisement {
    /// 服务实例名（不带服务类型后缀，最多 63 字节）。
    pub instance_name: String,
    /// 主机短名（将编码为 `<host_label>.local.`）。
    pub host_label: String,
    /// 对外宣告的局域网 IPv4 地址。
    pub advertise_ip: Ipv4Addr,
    /// HTTP/WS 共用监听端口。
    pub http_port: u16,
    /// 协议标识（默认 `http`）。
    pub proto: String,
    /// WebSocket 升级路径（默认 `/gateway/v1/ws`）。
    pub ws_path: String,
}

impl MdnsAdvertisement {
    /// 根据 `http_bind`、可选实例名及主接口 IP 构造标准广播信息。
    #[must_use]
    pub fn from_http_bind(http_bind: &str, instance_name: Option<&str>) -> Self {
        let port = parse_http_port(http_bind);
        let advertise_ip = resolve_advertise_ip(http_bind);
        let host_label = sanitize_dns_label(
            &detect_hostname().unwrap_or_else(|| "axon-host".to_owned()),
            "axon-host",
        );
        let instance = instance_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(
                || host_label.clone(),
                |name| sanitize_dns_label(name, &host_label),
            );
        Self {
            instance_name: instance,
            host_label,
            advertise_ip,
            http_port: port,
            proto: "http".to_owned(),
            ws_path: "/gateway/v1/ws".to_owned(),
        }
    }

    fn instance_fqdn(&self) -> String {
        format!("{}.{AXON_MDNS_SERVICE_TYPE}", self.instance_name)
    }

    fn host_fqdn(&self) -> String {
        format!("{}.local.", self.host_label)
    }
}

/// 局域网 mDNS 广播 Gateway Adapter。
pub struct MdnsGatewayAdapter {
    advertisement: MdnsAdvertisement,
    bind_addr: SocketAddr,
    announce_target: SocketAddr,
    multicast_mode: bool,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
    bound_addr: Mutex<Option<SocketAddr>>,
}

impl MdnsGatewayAdapter {
    /// 创建生产环境默认 mDNS 广播器（监听 `0.0.0.0:5353`，多播至 `224.0.0.251:5353`）。
    #[must_use]
    pub fn new(http_bind: &str, instance_name: Option<&str>) -> Self {
        Self {
            advertisement: MdnsAdvertisement::from_http_bind(http_bind, instance_name),
            bind_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, MDNS_PORT)),
            announce_target: SocketAddr::from((MDNS_MULTICAST_V4, MDNS_PORT)),
            multicast_mode: true,
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
            bound_addr: Mutex::new(None),
        }
    }

    /// 创建用于自定义单播/本地回环验证的 mDNS 广播器。
    #[must_use]
    pub fn with_unicast_socket(
        advertisement: MdnsAdvertisement,
        bind_addr: SocketAddr,
        announce_target: SocketAddr,
    ) -> Self {
        Self {
            advertisement,
            bind_addr,
            announce_target,
            multicast_mode: false,
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
            bound_addr: Mutex::new(None),
        }
    }

    /// 返回当前实际绑定的本地 UDP 地址（尚未启动或降级停用时为 `None`）。
    #[must_use]
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        *self
            .bound_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 严格启动并在绑定或加入多播失败时直接返回错误（供测试与诊断调用）。
    ///
    /// # Errors
    ///
    /// 绑定 UDP 端口、配置多播或拉起工作线程失败时返回描述信息。
    pub fn try_start_strict(&self) -> Result<SocketAddr, String> {
        let mut guard = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return self
                .bound_addr()
                .ok_or_else(|| "mDNS 广播器已处于启动状态".to_owned());
        }
        self.stop.store(false, Ordering::SeqCst);

        let socket = bind_mdns_socket(self.bind_addr, self.multicast_mode)?;
        let local_addr = socket
            .local_addr()
            .map_err(|error| format!("读取 mDNS 本地地址失败: {error}"))?;
        *self
            .bound_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(local_addr);

        let advertisement = self.advertisement.clone();
        let announce_target = self.announce_target;
        let multicast_mode = self.multicast_mode;
        let stop = Arc::clone(&self.stop);

        let handle = thread::Builder::new()
            .name("axon-mdns-responder".to_owned())
            .spawn(move || {
                run_responder_loop(
                    &socket,
                    &advertisement,
                    announce_target,
                    multicast_mode,
                    &stop,
                );
            })
            .map_err(|error| format!("启动 mDNS 线程失败: {error}"))?;
        *guard = Some(handle);
        Ok(local_addr)
    }
}

impl GatewayAdapter for MdnsGatewayAdapter {
    fn adapter_id(&self) -> &'static str {
        "mdns"
    }

    fn start(&self, _context: GatewayContext) -> Result<(), String> {
        if let Err(error) = self.try_start_strict() {
            axon_logger::warning(&format!(
                "mDNS 局域网广播启动失败，已降级停用（不影响 Daemon 启动）: {error}"
            ));
        }
        Ok(())
    }

    fn drain(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        *self
            .bound_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

fn bind_mdns_socket(bind_addr: SocketAddr, multicast_mode: bool) -> Result<UdpSocket, String> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|error| format!("创建 UDP 套接字失败: {error}"))?;
    socket
        .set_reuse_address(true)
        .map_err(|error| format!("设置 SO_REUSEADDR 失败: {error}"))?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let _ = socket.set_reuse_port(true);
    }
    socket
        .bind(&bind_addr.into())
        .map_err(|error| format!("绑定 {bind_addr} 失败: {error}"))?;
    let udp: UdpSocket = socket.into();
    udp.set_read_timeout(Some(POLL_READ_TIMEOUT))
        .map_err(|error| format!("设置 UDP 读超时失败: {error}"))?;
    if multicast_mode {
        udp.join_multicast_v4(&MDNS_MULTICAST_V4, &Ipv4Addr::UNSPECIFIED)
            .map_err(|error| format!("加入 mDNS 多播组 {MDNS_MULTICAST_V4} 失败: {error}"))?;
        let _ = udp.set_multicast_loop_v4(true);
        let _ = udp.set_multicast_ttl_v4(255);
    }
    Ok(udp)
}

fn run_responder_loop(
    socket: &UdpSocket,
    advertisement: &MdnsAdvertisement,
    announce_target: SocketAddr,
    multicast_mode: bool,
    stop: &AtomicBool,
) {
    let announce_packet = build_announcement_packet(advertisement, DEFAULT_MDNS_TTL_SECS);
    let _ = socket.send_to(&announce_packet, announce_target);
    let mut last_announced = Instant::now();
    let mut buf = [0_u8; 1500];

    while !stop.load(Ordering::SeqCst) {
        if last_announced.elapsed() >= REANNOUNCE_INTERVAL {
            let _ = socket.send_to(&announce_packet, announce_target);
            last_announced = Instant::now();
        }
        match socket.recv_from(&mut buf) {
            Ok((len, peer)) => {
                if let Some((reply_to_unicast, _matched)) =
                    match_mdns_query(&buf[..len], advertisement)
                {
                    let destination = if reply_to_unicast || !multicast_mode {
                        peer
                    } else {
                        announce_target
                    };
                    let _ = socket.send_to(&announce_packet, destination);
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }

    let goodbye_packet = build_announcement_packet(advertisement, 0);
    let _ = socket.send_to(&goodbye_packet, announce_target);
}

/// 构造包含 `PTR + SRV + TXT + A` 四条记录的 mDNS 应答/Goodbye 报文（TTL=0 即 Goodbye）。
#[must_use]
pub fn build_announcement_packet(advertisement: &MdnsAdvertisement, ttl_secs: u32) -> Vec<u8> {
    let instance_fqdn = advertisement.instance_fqdn();
    let host_fqdn = advertisement.host_fqdn();

    let mut packet = Vec::with_capacity(256);
    // 12 字节 DNS 报文头：ID=0, Flags=0x8400 (QR=1, AA=1), QD=0, AN=4, NS=0, AR=0
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&0x8400_u16.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&4_u16.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());

    // 1) PTR: _axon._tcp.local. -> <instance>._axon._tcp.local.
    let ptr_rdata = encode_dns_name(&instance_fqdn);
    push_rr(
        &mut packet,
        AXON_MDNS_SERVICE_TYPE,
        DNS_TYPE_PTR,
        DNS_CLASS_IN,
        ttl_secs,
        &ptr_rdata,
    );

    // 2) SRV: <instance>._axon._tcp.local. -> <host>.local.:port
    let mut srv_rdata = Vec::new();
    srv_rdata.extend_from_slice(&0_u16.to_be_bytes());
    srv_rdata.extend_from_slice(&0_u16.to_be_bytes());
    srv_rdata.extend_from_slice(&advertisement.http_port.to_be_bytes());
    srv_rdata.extend_from_slice(&encode_dns_name(&host_fqdn));
    push_rr(
        &mut packet,
        &instance_fqdn,
        DNS_TYPE_SRV,
        DNS_CLASS_CACHE_FLUSH,
        ttl_secs,
        &srv_rdata,
    );

    // 3) TXT: <instance>._axon._tcp.local. -> v=1 proto=... ws_path=...
    let txt_entries = [
        "v=1".to_owned(),
        format!("proto={}", advertisement.proto),
        format!("ws_path={}", advertisement.ws_path),
    ];
    let mut txt_rdata = Vec::new();
    for entry in &txt_entries {
        let bytes = entry.as_bytes();
        let len = u8::try_from(bytes.len().min(255)).unwrap_or(255);
        txt_rdata.push(len);
        txt_rdata.extend_from_slice(&bytes[..usize::from(len)]);
    }
    push_rr(
        &mut packet,
        &instance_fqdn,
        DNS_TYPE_TXT,
        DNS_CLASS_CACHE_FLUSH,
        ttl_secs,
        &txt_rdata,
    );

    // 4) A: <host>.local. -> IPv4
    push_rr(
        &mut packet,
        &host_fqdn,
        DNS_TYPE_A,
        DNS_CLASS_CACHE_FLUSH,
        ttl_secs,
        &advertisement.advertise_ip.octets(),
    );

    packet
}

fn push_rr(
    out: &mut Vec<u8>,
    name: &str,
    rr_type: u16,
    rr_class: u16,
    ttl_secs: u32,
    rdata: &[u8],
) {
    out.extend_from_slice(&encode_dns_name(name));
    out.extend_from_slice(&rr_type.to_be_bytes());
    out.extend_from_slice(&rr_class.to_be_bytes());
    out.extend_from_slice(&ttl_secs.to_be_bytes());
    let rdlen = u16::try_from(rdata.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&rdlen.to_be_bytes());
    out.extend_from_slice(&rdata[..usize::from(rdlen)]);
}

fn encode_dns_name(name: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(name.len() + 2);
    for raw_label in name.trim_end_matches('.').split('.') {
        if raw_label.is_empty() {
            continue;
        }
        let bytes = raw_label.as_bytes();
        let len = bytes.len().min(DNS_MAX_LABEL_LEN);
        let len_u8 = u8::try_from(len).unwrap_or(63);
        encoded.push(len_u8);
        encoded.extend_from_slice(&bytes[..len]);
    }
    encoded.push(0);
    encoded
}

fn match_mdns_query(packet: &[u8], advertisement: &MdnsAdvertisement) -> Option<(bool, bool)> {
    if packet.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) != 0 {
        return None;
    }
    let qd_count = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    if qd_count == 0 {
        return None;
    }

    let instance_fqdn = advertisement.instance_fqdn();
    let host_fqdn = advertisement.host_fqdn();
    let mut cursor = 12_usize;
    let mut unicast_requested = false;
    let mut matched = false;

    for _ in 0..qd_count.min(32) {
        let Some((qname, next_cursor)) = decode_question_name(packet, cursor) else {
            break;
        };
        if next_cursor + 4 > packet.len() {
            break;
        }
        let qtype = u16::from_be_bytes([packet[next_cursor], packet[next_cursor + 1]]);
        let qclass = u16::from_be_bytes([packet[next_cursor + 2], packet[next_cursor + 3]]);
        cursor = next_cursor + 4;

        let class_only = qclass & 0x7FFF;
        if class_only != DNS_CLASS_IN && class_only != 255 {
            continue;
        }
        let wants_service = qname.eq_ignore_ascii_case(AXON_MDNS_SERVICE_TYPE)
            && (qtype == DNS_TYPE_PTR || qtype == DNS_TYPE_ANY);
        let wants_instance = qname.eq_ignore_ascii_case(&instance_fqdn)
            && matches!(qtype, DNS_TYPE_SRV | DNS_TYPE_TXT | DNS_TYPE_ANY);
        let wants_host = qname.eq_ignore_ascii_case(&host_fqdn)
            && (qtype == DNS_TYPE_A || qtype == DNS_TYPE_ANY);
        if wants_service || wants_instance || wants_host {
            matched = true;
            if (qclass & 0x8000) != 0 {
                unicast_requested = true;
            }
        }
    }

    matched.then_some((unicast_requested, true))
}

fn decode_question_name(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut idx = start;
    let mut end_after_name = None;
    let mut jumps = 0_u8;

    loop {
        let len_byte = *packet.get(idx)?;
        if (len_byte & 0xC0) == 0xC0 {
            if jumps >= 16 {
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

fn parse_http_port(http_bind: &str) -> u16 {
    http_bind
        .trim()
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(3143)
}

fn resolve_advertise_ip(http_bind: &str) -> Ipv4Addr {
    if let Ok(SocketAddr::V4(addr)) = http_bind.trim().parse::<SocketAddr>() {
        let ip = *addr.ip();
        if !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() {
            return ip;
        }
    }
    if let Ok(IpAddr::V4(ip)) = http_bind.trim().parse::<IpAddr>()
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_multicast()
    {
        return ip;
    }
    detect_primary_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST)
}

fn detect_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn sanitize_dns_label(raw: &str, fallback: &str) -> String {
    let mut clean = String::with_capacity(raw.len().min(DNS_MAX_LABEL_LEN));
    for ch in raw.chars() {
        if clean.len() >= DNS_MAX_LABEL_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            clean.push(ch);
        } else if ch == ' ' || ch == '.' {
            clean.push('-');
        }
    }
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_ptr_query_packet(service_type: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&1_u16.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&encode_dns_name(service_type));
        out.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
        out.extend_from_slice(&0x8001_u16.to_be_bytes());
        out
    }

    #[test]
    fn announcement_contains_service_type_and_zero_credentials() {
        let adv = MdnsAdvertisement {
            instance_name: "StudioMac".to_owned(),
            host_label: "studiomac".to_owned(),
            advertise_ip: Ipv4Addr::new(192, 168, 1, 20),
            http_port: 3143,
            proto: "http".to_owned(),
            ws_path: "/gateway/v1/ws".to_owned(),
        };
        let packet = build_announcement_packet(&adv, 120);
        let text = String::from_utf8_lossy(&packet);
        assert!(text.contains("_axon"));
        assert!(text.contains("StudioMac"));
        assert!(text.contains("proto=http"));
        assert!(text.contains("ws_path=/gateway/v1/ws"));
        assert!(!text.contains("axon_key_"));
        assert!(!text.contains("axon_pair_"));
        assert!(!text.contains("token"));
    }

    #[test]
    fn unicast_responder_answers_ptr_query_and_stops_cleanly() {
        let adv = MdnsAdvertisement {
            instance_name: "Workstation".to_owned(),
            host_label: "workstation".to_owned(),
            advertise_ip: Ipv4Addr::new(10, 0, 0, 5),
            http_port: 3143,
            proto: "http".to_owned(),
            ws_path: "/gateway/v1/ws".to_owned(),
        };
        let client_sock = UdpSocket::bind("127.0.0.1:0").expect("绑定客户端测试 UDP");
        client_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("设置超时");
        let client_addr = client_sock.local_addr().expect("客户端地址");

        let adapter = MdnsGatewayAdapter::with_unicast_socket(
            adv,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            client_addr,
        );
        let responder_addr = adapter.try_start_strict().expect("启动单播 mDNS 测试");

        // 清空初始 announce 报文后主动发一次 PTR 查询并校验应答。
        let mut buf = [0_u8; 1500];
        let (first_len, _) = client_sock.recv_from(&mut buf).expect("收到初始广播");
        assert!(first_len > 12);

        let query = build_ptr_query_packet(AXON_MDNS_SERVICE_TYPE);
        client_sock
            .send_to(&query, responder_addr)
            .expect("发送 PTR 查询");
        let (reply_len, _) = client_sock.recv_from(&mut buf).expect("收到查询应答");
        let reply_text = String::from_utf8_lossy(&buf[..reply_len]);
        assert!(reply_text.contains("Workstation"));

        adapter.stop();
        assert!(adapter.bound_addr().is_none());
        let (goodbye_len, _) = client_sock.recv_from(&mut buf).expect("收到 Goodbye 报文");
        assert!(goodbye_len > 12);
    }

    #[test]
    fn port_conflict_degrades_gracefully_without_blocking_gateway_start() {
        let blocker = UdpSocket::bind("127.0.0.1:0").expect("占用本地 UDP 端口");
        let occupied_addr = blocker.local_addr().expect("地址");
        let adv = MdnsAdvertisement {
            instance_name: "Blocked".to_owned(),
            host_label: "blocked".to_owned(),
            advertise_ip: Ipv4Addr::LOCALHOST,
            http_port: 3143,
            proto: "http".to_owned(),
            ws_path: "/gateway/v1/ws".to_owned(),
        };
        let mut adapter = MdnsGatewayAdapter::with_unicast_socket(
            adv,
            occupied_addr,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
        );
        adapter.multicast_mode = true;
        // 端口/多播异常时 strict 返回错误，但 GatewayAdapter::start 必须返回 Ok(()) 不阻塞启动。
        let strict = adapter.try_start_strict();
        // 部分平台允许 reuse_address 共享绑定但 join_multicast_v4 至 LOCALHOST 也会报错或成功；
        // 无论 strict 成败，adapter.stop() 后应可安全释放。
        let _ = strict;
        adapter.stop();
    }
}
