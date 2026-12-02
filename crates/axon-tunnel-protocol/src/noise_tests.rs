use super::crypto::{
    StaticKeypair, decode_public_key_b64, dh, fingerprint_of_public_key, node_id_of_public_key,
    verify_fingerprint,
};
use super::error::ProtocolError;
use super::noise::{InitiatorHandshake, ResponderHandshake, SeenEphemeralFilter};

fn test_key(seed: u8) -> StaticKeypair {
    StaticKeypair::from_private([seed; 32])
}

#[test]
fn noise_ik_deterministic_vector_and_bidirectional_transport_work() {
    let initiator_s = test_key(0x11);
    let initiator_e = test_key(0x22);
    let responder_s = test_key(0x33);
    let responder_e = test_key(0x44);

    let fp = responder_s.fingerprint();
    let rs_pub = responder_s.public_key();
    let rs_b64 = responder_s.public_key_b64();
    assert_eq!(decode_public_key_b64(&rs_b64).expect("解码公钥"), rs_pub);
    assert_eq!(node_id_of_public_key(&rs_pub), responder_s.node_id());

    let mut initiator = InitiatorHandshake::new_with_ephemeral(
        initiator_s.clone(),
        initiator_e,
        rs_pub,
        Some(&fp),
        b"axon-tunnel-v1",
    )
    .expect("初始化客户端握手");
    let mut responder =
        ResponderHandshake::new_with_ephemeral(responder_s, responder_e, b"axon-tunnel-v1");

    let msg1 = initiator
        .write_message_1(b"hello-axon")
        .expect("构造 Message 1");
    assert_eq!(msg1.len(), 32 + 48 + 10 + 16);

    let mut replay_filter = SeenEphemeralFilter::new(64);
    let recv_p1 = responder
        .read_message_1(&msg1, Some(&mut replay_filter))
        .expect("解析 Message 1");
    assert_eq!(recv_p1, b"hello-axon");

    let (mut resp_tx, msg2) = responder
        .write_message_2(b"ack-axon")
        .expect("构造 Message 2");
    assert_eq!(msg2.len(), 32 + 8 + 16);

    let (mut init_tx, recv_p2) = initiator.read_message_2(&msg2).expect("解析 Message 2");
    assert_eq!(recv_p2, b"ack-axon");
    assert_eq!(init_tx.handshake_hash, resp_tx.handshake_hash);
    assert_eq!(resp_tx.remote_static_pub, initiator_s.public_key());

    // 验证双向有序加解密与 Rekey。
    let ct1 = init_tx
        .tx
        .encrypt_with_ad(b"aad1", b"ping from mobile")
        .expect("加密上行");
    assert!(!ct1.windows(16).any(|w| w == b"ping from mobile"));
    assert_eq!(
        resp_tx.rx.decrypt_with_ad(b"aad1", &ct1).expect("解密上行"),
        b"ping from mobile"
    );

    init_tx.tx.rekey().expect("发送 Rekey");
    resp_tx.rx.rekey().expect("接收 Rekey");
    let ct2 = init_tx
        .tx
        .encrypt_with_ad(b"", b"after-rekey")
        .expect("Rekey 后加密");
    assert_eq!(
        resp_tx.rx.decrypt_with_ad(b"", &ct2).expect("Rekey 后解密"),
        b"after-rekey"
    );

    let ct3 = resp_tx
        .tx
        .encrypt_with_ad(b"down", b"pong from daemon")
        .expect("加密下行");
    assert_eq!(
        init_tx.rx.decrypt_with_ad(b"down", &ct3).expect("解密下行"),
        b"pong from daemon"
    );

    // 确定性重复运行产出完全一致的握手摘要（标准测试向量回归锁定）。
    let mut init_again = InitiatorHandshake::new_with_ephemeral(
        test_key(0x11),
        test_key(0x22),
        rs_pub,
        Some(&fp),
        b"axon-tunnel-v1",
    )
    .expect("再次初始化");
    let mut resp_again =
        ResponderHandshake::new_with_ephemeral(test_key(0x33), test_key(0x44), b"axon-tunnel-v1");
    let msg1_b = init_again.write_message_1(b"hello-axon").expect("M1");
    assert_eq!(msg1_b, msg1);
    resp_again.read_message_1(&msg1_b, None).expect("R1");
    let (resp_tx_b, msg2_b) = resp_again.write_message_2(b"ack-axon").expect("M2");
    assert_eq!(msg2_b, msg2);
    assert_eq!(resp_tx_b.handshake_hash, resp_tx.handshake_hash);
}

#[test]
fn wrong_server_fingerprint_and_tampering_are_rejected() {
    let initiator_s = test_key(0x01);
    let initiator_e = test_key(0x02);
    let responder_s = test_key(0x03);
    let attacker_s = test_key(0x04);

    let err = InitiatorHandshake::new_with_ephemeral(
        initiator_s.clone(),
        initiator_e.clone(),
        attacker_s.public_key(),
        Some(&responder_s.fingerprint()),
        b"",
    );
    assert!(matches!(err, Err(ProtocolError::FingerprintMismatch)));
    assert!(matches!(
        verify_fingerprint(
            &attacker_s.public_key(),
            &fingerprint_of_public_key(&responder_s.public_key())
        ),
        Err(ProtocolError::FingerprintMismatch)
    ));

    // 密文篡改必须在解密期拒绝。
    let mut init = InitiatorHandshake::new_with_ephemeral(
        initiator_s,
        initiator_e,
        responder_s.public_key(),
        None,
        b"",
    )
    .expect("init");
    let mut msg1 = init.write_message_1(b"secret-body").expect("m1");
    let last = msg1.len() - 1;
    msg1[last] ^= 0xFF;

    let mut resp = ResponderHandshake::new(responder_s, b"").expect("resp");
    let mut filter = SeenEphemeralFilter::default();
    let res = resp.read_message_1(&msg1, Some(&mut filter));
    assert!(matches!(res, Err(ProtocolError::DecryptionFailed)));
    // 无效噪声报文不得污染重放过滤器。
    assert!(filter.check_and_insert(test_key(0x02).public_key()));
}

#[test]
fn replay_attacks_are_blocked_in_handshake_stream_and_datagrams() {
    let responder_s = test_key(0x55);
    let mut init1 =
        InitiatorHandshake::new(test_key(0x66), responder_s.public_key(), None, b"").expect("init");
    let msg1 = init1.write_message_1(b"once").expect("m1");

    let mut filter = SeenEphemeralFilter::new(32);
    let mut resp1 = ResponderHandshake::new(responder_s.clone(), b"").expect("r1");
    resp1
        .read_message_1(&msg1, Some(&mut filter))
        .expect("首次应通过");

    // 同一 Message 1 再次投递给新的 Responder，必须被重放过滤器拦截。
    let mut resp2 = ResponderHandshake::new(responder_s, b"").expect("r2");
    let replay_m1 = resp2.read_message_1(&msg1, Some(&mut filter));
    assert!(matches!(replay_m1, Err(ProtocolError::ReplayDetected)));

    let (mut resp_transport, msg2) = resp1.write_message_2(b"").expect("m2");
    let (mut init_transport, _) = init1.read_message_2(&msg2).expect("complete");

    // 有序流密文重放拦截：第一帧解密成功后，再次喂入同一密文因 Nonce 已递增而被拒。
    let frame = init_transport
        .tx
        .encrypt_with_ad(b"", b"turn-submit")
        .expect("enc");
    assert_eq!(
        resp_transport
            .rx
            .decrypt_with_ad(b"", &frame)
            .expect("first"),
        b"turn-submit"
    );
    assert!(matches!(
        resp_transport.rx.decrypt_with_ad(b"", &frame),
        Err(ProtocolError::DecryptionFailed)
    ));

    // UDP 数据报乱序容忍与防重放窗口。
    let (mut client_dgram_tx, _) = init_transport.derive_datagram_pair().expect("dgram");
    let (_, mut daemon_dgram_rx) = resp_transport.derive_datagram_pair().expect("dgram");
    // 注意 Responder.derive_datagram_pair() 第一项对应 rx seed 导出的 key，
    // 实际上：initiator.tx <-> responder.rx 同密钥，所以用 client.tx 对 daemon.rx。
    let pkt0 = client_dgram_tx.seal_datagram(b"p0").expect("p0");
    let pkt1 = client_dgram_tx.seal_datagram(b"p1").expect("p1");
    let pkt2 = client_dgram_tx.seal_datagram(b"p2").expect("p2");

    // 乱序到达：先收 p2 再收 p0。
    assert_eq!(daemon_dgram_rx.open_datagram(&pkt2).expect("p2"), b"p2");
    assert_eq!(daemon_dgram_rx.open_datagram(&pkt0).expect("p0"), b"p0");
    // 立即重放 p0 与 p2。
    assert!(matches!(
        daemon_dgram_rx.open_datagram(&pkt0),
        Err(ProtocolError::ReplayDetected)
    ));
    assert!(matches!(
        daemon_dgram_rx.open_datagram(&pkt2),
        Err(ProtocolError::ReplayDetected)
    ));

    // 篡改 p1 后不得推进窗口。
    let mut bad_p1 = pkt1.clone();
    let idx = bad_p1.len() - 2;
    bad_p1[idx] ^= 0x11;
    assert!(matches!(
        daemon_dgram_rx.open_datagram(&bad_p1),
        Err(ProtocolError::DecryptionFailed)
    ));
    assert_eq!(
        daemon_dgram_rx.open_datagram(&pkt1).expect("真 p1 仍可用"),
        b"p1"
    );

    // 推进超过 64 个包后，窗口外旧包彻底作废。
    for i in 0..70 {
        let pkt = client_dgram_tx
            .seal_datagram(format!("burst-{i}").as_bytes())
            .expect("burst");
        let _ = daemon_dgram_rx.open_datagram(&pkt).expect("accept");
    }
    assert!(matches!(
        daemon_dgram_rx.open_datagram(&pkt1),
        Err(ProtocolError::ReplayDetected)
    ));
}

#[test]
fn low_order_zero_point_is_rejected() {
    let kp = test_key(0x77);
    assert!(matches!(
        dh(kp.private_bytes(), &[0_u8; 32]),
        Err(ProtocolError::LowOrderPoint)
    ));
    assert!(matches!(
        decode_public_key_b64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        Err(ProtocolError::LowOrderPoint)
    ));
}
