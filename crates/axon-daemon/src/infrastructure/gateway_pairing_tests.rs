//! 一次性配对存储与 QR URI 编码测试。

use super::*;
use crate::infrastructure::gateway_auth::GatewayKeyStore;

#[test]
fn pairing_create_and_redeem_is_strictly_one_time_and_hides_plaintext_on_disk() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-one-time");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    let session = pairing_store
        .create(Some(300), Some("my-phone"))
        .expect("应成功生成一次性配对码");
    assert!(session.pair_token.starts_with(PLAINTEXT_PAIR_PREFIX));

    // 落盘文件只允许存盐与摘要，绝不能出现配对明文。
    let disk_text =
        std::fs::read_to_string(dir.join(DEFAULT_PAIRING_STORE_RELATIVE_PATH)).expect("读盘");
    assert!(!disk_text.contains(&session.pair_token));

    // 从同目录新开一份存储句柄也能立即核销（CLI 与 Daemon 热共享）。
    let reader_handle = GatewayPairingStore::open(&dir).expect("新句柄打开");
    let issued = reader_handle
        .redeem(
            &session.pair_token,
            &key_store,
            Some("iPhone 16 Pro"),
            None,
            Some("192.168.1.25"),
        )
        .expect("首次兑换必须成功");
    assert_eq!(issued.label, "iPhone 16 Pro");
    assert!(key_store.verify(&issued.plaintext).is_some());

    // 同一配对码第二次兑换或从原句柄重放必须立即拒绝。
    assert_eq!(
        pairing_store
            .redeem(&session.pair_token, &key_store, Some("other"), None, None)
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
}

#[test]
fn expired_or_forged_pairing_token_is_rejected() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-expiry");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    let session = pairing_store
        .create(Some(60), None)
        .expect("应成功生成配对码");
    assert_eq!(
        pairing_store
            .redeem_at(
                &session.pair_token,
                &key_store,
                None,
                None,
                None,
                session.expires_at_ms + 1,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
    assert_eq!(
        pairing_store
            .redeem("axon_pair_forged_secret", &key_store, None, None, None)
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
}

#[test]
fn qr_uri_encodes_version_endpoints_and_token() {
    let endpoints = vec![
        "http://192.168.1.10:3143".to_owned(),
        "https://axon.example.com".to_owned(),
    ];
    let uri = encode_pairing_qr_uri(Some("Mac Studio"), &endpoints, "axon_pair_abc_xyz", 123456)
        .expect("生成二维码载荷");
    let encoded = uri
        .strip_prefix(PAIRING_URI_PREFIX)
        .expect("必须带标准 URI 前缀");
    let bytes = base64_decode(encoded).expect("payload 必须是合法 base64url");
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("payload 必须是 JSON");
    assert_eq!(json["v"], 1);
    assert_eq!(json["name"], "Mac Studio");
    assert_eq!(json["pairToken"], "axon_pair_abc_xyz");
    assert_eq!(json["expiresAtMs"], 123456);
    assert_eq!(json["endpoints"][0], "http://192.168.1.10:3143");
}

#[test]
fn lan_ipv4_filter_skips_clash_tun_and_link_local() {
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 19, 255, 254)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 12, 34)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::LOCALHOST));
    assert!(is_usable_lan_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 0, 0, 5)));

    let picked = pick_preferred_lan_ipv4(&[
        Ipv4Addr::new(198, 18, 0, 1),
        Ipv4Addr::new(172, 20, 96, 1),
        Ipv4Addr::new(192, 168, 40, 76),
    ]);
    assert_eq!(picked, Some(Ipv4Addr::new(192, 168, 40, 76)));
}
