//! Variable-length APNs tokens through authenticated setup and actual Relay transport.
use super::*;
use serde_json::json;

#[tokio::test]
async fn encrypted_simulator_token_reaches_real_relay_apns_transport_unchanged() {
    let relay = DeliveryRelayFixture::start().await;
    let (_, initial, _tmp) = setup_http().await;
    let mut config = initial.config.clone();
    config.push_relay.url = relay.ready["url"].as_str().unwrap().to_owned();
    let state = AppState::new(initial.db.clone(), config).await.unwrap();
    let base = serve_setup_state(state.clone()).await;
    let client = reqwest::Client::new();
    let login = login_http(&client, &base, "admin", "simulator-token-install").await;
    let access = login["access_token"].as_str().unwrap();
    let token = "ab".repeat(80);
    assert_eq!(
        preferences_http(&client, &base, access, 0, intent(true, true))
            .await
            .status(),
        200
    );
    let response = client
        .post(format!("{base}/api/mobile/push/encrypted-register"))
        .bearer_auth(access)
        .json(&content_registration(
            &json!({"device_token": token, "environment": "sandbox"}),
            1,
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        status_http(&client, &base, access).await["test_available"],
        true
    );

    let sent = post_test(&client, &base, access, 2).await;
    assert_eq!(sent.status(), 200);
    let receipt = sent.json::<serde_json::Value>().await.unwrap()["data"].clone();
    assert_eq!(receipt["outcome"], "accepted");
    let provider: serde_json::Value =
        serde_json::from_slice(&std::fs::read(relay.path("provider-request.json")).unwrap())
            .unwrap();
    assert_eq!(provider["token"], token);
    assert_eq!(provider["environment"], "sandbox");
    assert_eq!(provider["headers"]["apns-id"], receipt["event_id"]);
    let payload: serde_json::Value =
        serde_json::from_str(provider["payload"].as_str().unwrap()).unwrap();
    assert_eq!(payload["aps"]["mutable-content"], 1);
    assert!(payload["serverbee_envelope"].is_object());
}
