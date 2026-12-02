use super::*;
use tempfile::TempDir;

#[test]
fn register_masks_secrets_persists_and_enforces_cross_key_isolation() {
    let dir = TempDir::new().unwrap();
    let store = MobilePushStore::open(dir.path()).unwrap();

    let summary = store
        .register(
            RegisterMobilePushDeviceInput {
                device_id: "phone-1".to_owned(),
                device_name: "Pixel 9".to_owned(),
                platform: "android".to_owned(),
                provider: PushProvider::Webhook,
                token: "https://hooks.example.com/secret/endpoint123456".to_owned(),
                webhook_secret: Some("super-hmac-secret".to_owned()),
                privacy_mode: Some(PushPrivacyMode::Summary),
            },
            Some("key-alice"),
        )
        .unwrap();
    assert_eq!(summary.device_id, "phone-1");
    assert!(summary.has_webhook_secret);
    assert!(
        summary
            .token_preview
            .starts_with("https://hooks.example.com/...")
    );
    assert!(!summary.token_preview.contains("secret/endpoint"));

    let err = store
        .register(
            RegisterMobilePushDeviceInput {
                device_id: "phone-1".to_owned(),
                device_name: "Evil Override".to_owned(),
                platform: "android".to_owned(),
                provider: PushProvider::Fcm,
                token: "evil-fcm-token-123456".to_owned(),
                webhook_secret: None,
                privacy_mode: None,
            },
            Some("key-bob"),
        )
        .unwrap_err();
    assert!(matches!(err, MobilePushStoreError::Forbidden(_)));

    assert_eq!(store.list_summaries(Some("key-bob")).len(), 0);
    assert_eq!(store.list_summaries(Some("key-alice")).len(), 1);
    assert_eq!(store.list_summaries(None).len(), 1);

    let err_del = store.unregister("phone-1", Some("key-bob")).unwrap_err();
    assert!(matches!(err_del, MobilePushStoreError::Forbidden(_)));

    let reopened = MobilePushStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_devices_for_dispatch().len(), 1);
    reopened.unregister("phone-1", Some("key-alice")).unwrap();
    assert!(reopened.list_devices_for_dispatch().is_empty());
}

#[test]
fn enforces_max_device_cap_and_endpoint_validation() {
    let dir = TempDir::new().unwrap();
    let store = MobilePushStore::open(dir.path()).unwrap();

    let bad = store
        .register(
            RegisterMobilePushDeviceInput {
                device_id: "bad-up".to_owned(),
                device_name: "UP".to_owned(),
                platform: "android".to_owned(),
                provider: PushProvider::UnifiedPush,
                token: "not-a-url".to_owned(),
                webhook_secret: None,
                privacy_mode: None,
            },
            None,
        )
        .unwrap_err();
    assert!(matches!(bad, MobilePushStoreError::InvalidInput(_)));

    for index in 0..MAX_PUSH_DEVICES {
        store
            .register(
                RegisterMobilePushDeviceInput {
                    device_id: format!("dev-{index}"),
                    device_name: format!("Device {index}"),
                    platform: "ios".to_owned(),
                    provider: PushProvider::Apns,
                    token: format!("apns-token-value-{index:04}"),
                    webhook_secret: None,
                    privacy_mode: None,
                },
                None,
            )
            .unwrap();
    }
    let overflow = store
        .register(
            RegisterMobilePushDeviceInput {
                device_id: "dev-overflow".to_owned(),
                device_name: "Overflow".to_owned(),
                platform: "ios".to_owned(),
                provider: PushProvider::Apns,
                token: "apns-overflow-token".to_owned(),
                webhook_secret: None,
                privacy_mode: None,
            },
            None,
        )
        .unwrap_err();
    assert!(matches!(overflow, MobilePushStoreError::LimitExceeded(_)));
}

#[test]
fn rejects_ssrf_and_control_chars_and_masks_urls_without_query_leak() {
    let dir = TempDir::new().unwrap();
    let store = MobilePushStore::open(dir.path()).unwrap();

    for bad_endpoint in [
        "http://127.0.0.1:8080/hook",
        "https://169.254.169.254/latest/meta-data",
        "https://localhost/hook",
    ] {
        let err = store
            .register(
                RegisterMobilePushDeviceInput {
                    device_id: "ssrf-dev".to_owned(),
                    device_name: "Hook".to_owned(),
                    platform: "webhook".to_owned(),
                    provider: PushProvider::Webhook,
                    token: bad_endpoint.to_owned(),
                    webhook_secret: None,
                    privacy_mode: None,
                },
                None,
            )
            .unwrap_err();
        assert!(matches!(err, MobilePushStoreError::InvalidInput(_)));
    }

    let ctrl_err = store
        .register(
            RegisterMobilePushDeviceInput {
                device_id: "ctrl-dev".to_owned(),
                device_name: "bad\nname".to_owned(),
                platform: "ios".to_owned(),
                provider: PushProvider::Apns,
                token: "apns-valid-token-value".to_owned(),
                webhook_secret: None,
                privacy_mode: None,
            },
            None,
        )
        .unwrap_err();
    assert!(matches!(ctrl_err, MobilePushStoreError::InvalidInput(_)));

    let masked_short = mask_push_token(
        PushProvider::Webhook,
        "https://hooks.example.com/p?token=sample123",
    );
    assert_eq!(masked_short, "https://hooks.example.com/***");
    assert!(!masked_short.contains("sample123"));
    assert_eq!(mask_push_token(PushProvider::Apns, "shorttoken12"), "***");
}
