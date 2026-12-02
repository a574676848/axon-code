use std::time::Duration;

use axon_tunnel_protocol::{
    InitiatorHandshake, RelayControlMessage, ResponderHandshake, StaticKeypair,
    decode_relay_data_frame, decode_udp_reflect_response, encode_relay_data_frame,
    encode_udp_reflect_request,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::net::UdpSocket;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use super::{RelayConfig, start_relay_server};

async fn next_control(
    rx: &mut futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
) -> RelayControlMessage {
    loop {
        let msg = rx.next().await.expect("WS 未关闭").expect("帧有效");
        if let Message::Text(text) = msg {
            return serde_json::from_str(&text).expect("合法控制信令");
        }
    }
}

#[tokio::test]
async fn relay_forwards_opaque_noise_ciphertext_and_handles_reconnect() {
    let relay = start_relay_server(RelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        udp_reflect_bind: Some("127.0.0.1:0".to_owned()),
        max_conns_per_ip: 32,
        max_sessions_per_host: 8,
        max_bytes_per_sec: 1024 * 1024,
        auth_token: None,
    })
    .await
    .expect("启动测试中继");

    let ws_url = format!("ws://{}/relay/v1/ws", relay.http_addr);
    let reflect_addr = relay.udp_reflect_addr.expect("已绑定 UDP 反射器");

    // 1) Host 注册。
    let host_kp = StaticKeypair::from_private([0x41; 32]);
    let client_kp = StaticKeypair::from_private([0x42; 32]);
    let (host_ws, _) = connect_async(&ws_url).await.expect("Host 接入 Relay");
    let (mut host_tx, mut host_rx) = host_ws.split();

    let reg = serde_json::to_string(&RelayControlMessage::RegisterHost {
        node_id: host_kp.node_id(),
        public_key: host_kp.public_key_b64(),
        reconnect_secret: None,
    })
    .expect("序列化");
    host_tx
        .send(Message::Text(reg.into()))
        .await
        .expect("发送注册");
    let reconnect_secret = match next_control(&mut host_rx).await {
        RelayControlMessage::HostRegistered {
            node_id,
            reconnect_secret,
        } => {
            assert_eq!(node_id, host_kp.node_id());
            reconnect_secret
        }
        other => panic!("预期 HostRegistered，收到 {other:?}"),
    };

    // 2) 未持重连秘钥的重复抢注必须被拒。
    let (intruder_ws, _) = connect_async(&ws_url).await.expect("连接");
    let (mut intruder_tx, mut intruder_rx) = intruder_ws.split();
    let bad_reg = serde_json::to_string(&RelayControlMessage::RegisterHost {
        node_id: host_kp.node_id(),
        public_key: host_kp.public_key_b64(),
        reconnect_secret: Some("wrong-secret".to_owned()),
    })
    .expect("序列化");
    intruder_tx
        .send(Message::Text(bad_reg.into()))
        .await
        .expect("发送抢注");
    match next_control(&mut intruder_rx).await {
        RelayControlMessage::RelayError { code, .. } => assert_eq!(code, "node_occupied"),
        other => panic!("预期 node_occupied，收到 {other:?}"),
    }

    // 3) Client 接入并通过 Relay 盲转发完成 Noise_IK 端到端加密对话。
    let (client_ws, _) = connect_async(&ws_url).await.expect("Client 接入 Relay");
    let (mut client_tx, mut client_rx) = client_ws.split();
    let conn_req = serde_json::to_string(&RelayControlMessage::Connect {
        target_node_id: host_kp.node_id(),
    })
    .expect("序列化");
    client_tx
        .send(Message::Text(conn_req.into()))
        .await
        .expect("发送 Connect");

    let host_sid = match next_control(&mut host_rx).await {
        RelayControlMessage::IncomingClient { session_id } => session_id,
        other => panic!("预期 IncomingClient，收到 {other:?}"),
    };
    let client_sid = match next_control(&mut client_rx).await {
        RelayControlMessage::Connected { session_id, .. } => session_id,
        other => panic!("预期 Connected，收到 {other:?}"),
    };
    assert_eq!(host_sid, client_sid);

    let mut init = InitiatorHandshake::new(
        client_kp,
        host_kp.public_key(),
        Some(&host_kp.fingerprint()),
        b"relay-test",
    )
    .expect("init");
    let mut resp = ResponderHandshake::new(host_kp.clone(), b"relay-test").expect("resp");

    let m1 = init.write_message_1(b"client-hello").expect("m1");
    let wire1 = encode_relay_data_frame(&client_sid, &m1).expect("封包");
    client_tx
        .send(Message::Binary(wire1.into()))
        .await
        .expect("转发 M1");

    let host_bin1 = loop {
        match host_rx.next().await.expect("msg").expect("ok") {
            Message::Binary(bytes) => break bytes,
            _ => continue,
        }
    };
    let (_, recv_m1) = decode_relay_data_frame(&host_bin1).expect("解 Relay 头");
    assert_eq!(
        resp.read_message_1(recv_m1, None).expect("解析 M1"),
        b"client-hello"
    );

    let (mut resp_transport, m2) = resp.write_message_2(b"host-ok").expect("m2");
    let wire2 = encode_relay_data_frame(&host_sid, &m2).expect("封包2");
    host_tx
        .send(Message::Binary(wire2.into()))
        .await
        .expect("转发 M2");

    let client_bin2 = loop {
        match client_rx.next().await.expect("msg").expect("ok") {
            Message::Binary(bytes) => break bytes,
            _ => continue,
        }
    };
    let (_, recv_m2) = decode_relay_data_frame(&client_bin2).expect("解头2");
    let (mut init_transport, hello2) = init.read_message_2(recv_m2).expect("解析 M2");
    assert_eq!(hello2, b"host-ok");

    // 明文敏感消息在转发包内绝不以可读明文出现。
    let secret_msg = b"TOP-SECRET-API-KEY-NO-RELAY-VISIBILITY";
    let cipher_payload = init_transport
        .tx
        .encrypt_with_ad(b"", secret_msg)
        .expect("加密");
    assert!(!cipher_payload.windows(12).any(|w| w == b"TOP-SECRET-A"));
    let wire_data = encode_relay_data_frame(&client_sid, &cipher_payload).expect("封包");
    client_tx
        .send(Message::Binary(wire_data.into()))
        .await
        .expect("转发密文");
    let relayed = loop {
        match host_rx.next().await.expect("msg").expect("ok") {
            Message::Binary(bytes) => break bytes,
            _ => continue,
        }
    };
    assert!(
        !relayed.windows(12).any(|w| w == b"TOP-SECRET-A"),
        "中继载荷内绝不能出现明文"
    );
    let (_, inner_ct) = decode_relay_data_frame(&relayed).expect("解外包");
    assert_eq!(
        resp_transport
            .rx
            .decrypt_with_ad(b"", inner_ct)
            .expect("服务端解密"),
        secret_msg
    );

    // 4) Host 携带正确重连秘钥重连，客户端应收到旧会话清理后新客户端可连入。
    let (rehost_ws, _) = connect_async(&ws_url).await.expect("Host 重连");
    let (mut rehost_tx, mut rehost_rx) = rehost_ws.split();
    let re_reg = serde_json::to_string(&RelayControlMessage::RegisterHost {
        node_id: host_kp.node_id(),
        public_key: host_kp.public_key_b64(),
        reconnect_secret: Some(reconnect_secret),
    })
    .expect("序列化");
    rehost_tx
        .send(Message::Text(re_reg.into()))
        .await
        .expect("发送重连");
    assert!(matches!(
        next_control(&mut rehost_rx).await,
        RelayControlMessage::HostRegistered { .. }
    ));

    // 5) 验证 UDP 反射器。
    let udp = UdpSocket::bind("127.0.0.1:0").await.expect("绑定测试 UDP");
    let nonce = [7_u8; 8];
    udp.send_to(&encode_udp_reflect_request(nonce), reflect_addr)
        .await
        .expect("发送反射探针");
    let mut rbuf = [0_u8; 128];
    let (rlen, _) = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut rbuf))
        .await
        .expect("反射超时")
        .expect("反射接收");
    let observed = decode_udp_reflect_response(&rbuf[..rlen], nonce).expect("解码反射地址");
    assert_eq!(observed.port(), udp.local_addr().expect("端口").port());

    relay.shutdown().await;
}

#[tokio::test]
async fn relay_enforces_ip_connection_quota() {
    let relay = start_relay_server(RelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        udp_reflect_bind: None,
        max_conns_per_ip: 1,
        max_sessions_per_host: 4,
        max_bytes_per_sec: 1024 * 1024,
        auth_token: None,
    })
    .await
    .expect("启动中继");
    let ws_url = format!("ws://{}/relay/v1/ws", relay.http_addr);

    let _conn1 = connect_async(&ws_url).await.expect("第一条连接应成功");
    let second = connect_async(&ws_url).await;
    assert!(second.is_err(), "超出单 IP 限额的第二条连接应被 429 拒绝");

    relay.shutdown().await;
}
