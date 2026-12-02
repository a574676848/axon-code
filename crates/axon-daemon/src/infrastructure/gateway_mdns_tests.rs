use super::*;

fn build_ptr_query_packet(service_type: &str, qclass: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&encode_dns_name(service_type));
    out.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    out.extend_from_slice(&qclass.to_be_bytes());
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
    let mut buf = [0_u8; 9000];
    let (first_len, _) = client_sock.recv_from(&mut buf).expect("收到初始广播");
    assert!(first_len > 12);

    let query = build_ptr_query_packet(AXON_MDNS_SERVICE_TYPE, 0x8001);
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
fn non_5353_query_with_qu_zero_still_replies_unicast_to_peer() {
    let announce = SocketAddr::from((MDNS_MULTICAST_V4, MDNS_PORT));
    let ephemeral_peer = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 50), 49152));
    let mdns_peer = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 50), MDNS_PORT));
    assert_eq!(
        resolve_reply_destination(false, true, ephemeral_peer, announce),
        ephemeral_peer
    );
    assert_eq!(
        resolve_reply_destination(false, true, mdns_peer, announce),
        announce
    );

    let adv = MdnsAdvertisement {
        instance_name: "Rfc6762Host".to_owned(),
        host_label: "rfc6762host".to_owned(),
        advertise_ip: Ipv4Addr::new(192, 168, 10, 2),
        http_port: 3143,
        proto: "http".to_owned(),
        ws_path: "/gateway/v1/ws".to_owned(),
    };
    // announce_target 指向无法收包的黑洞地址，确保即使 QU=0，只要 peer.port()!=5353 也会直回 client_sock。
    let sink_sock = UdpSocket::bind("127.0.0.1:0").expect("黑洞端口");
    let sink_addr = sink_sock.local_addr().expect("黑洞地址");
    let client_sock = UdpSocket::bind("127.0.0.1:0").expect("客户端 UDP");
    client_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("超时");

    let mut adapter = MdnsGatewayAdapter::with_unicast_socket(
        adv,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        sink_addr,
    );
    // 模拟多播模式下收到非 5353 端口且 QU=0 的查询；这里不 join_multicast 避免受沙盒多播路由限制。
    adapter.multicast_mode = false;
    let responder_addr = adapter.try_start_strict().expect("启动测试 mDNS");

    let query = build_ptr_query_packet(AXON_MDNS_SERVICE_TYPE, DNS_CLASS_IN);
    client_sock
        .send_to(&query, responder_addr)
        .expect("发送 QU=0 查询");
    let mut buf = [0_u8; 9000];
    let (len, _) = client_sock
        .recv_from(&mut buf)
        .expect("非 5353 源端口应收到单播应答");
    assert!(String::from_utf8_lossy(&buf[..len]).contains("Rfc6762Host"));

    adapter.stop();
}

#[test]
fn loopback_http_bind_disables_multicast_advertisement() {
    assert_eq!(resolve_advertise_ip("127.0.0.1:3143"), None);
    assert_eq!(resolve_advertise_ip("[::1]:3143"), None);
    let adapter = MdnsGatewayAdapter::new("127.0.0.1:3143", Some("LocalOnly"));
    assert!(adapter.try_start_strict().is_err());
    assert!(adapter.bound_addr().is_none());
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
    let strict = adapter.try_start_strict();
    assert!(strict.is_err());
    adapter.stop();
}
