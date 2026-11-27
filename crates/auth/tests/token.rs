use std::collections::HashMap;

use crabkit_auth::*;

fn keys() -> HashMap<String, VerificationKey> {
    HashMap::from([("devkey".to_owned(), VerificationKey::secret("secret"))])
}

#[test]
fn roundtrip_hs256() {
    let mut t = AccessToken::new("devkey", "secret").identity("alice");
    t.grants_mut().name = "Alice".into();
    t.grants_mut().video = Some(VideoGrant { room_join: true, room: "r1".into(), ..Default::default() });
    let jwt = t.to_jwt();
    let v = verify_token(&jwt, &keys()).unwrap();
    assert_eq!(v.api_key, "devkey");
    assert_eq!(v.grants.identity, "alice");
    assert_eq!(v.grants.name, "Alice");
    let video = v.grants.video();
    assert!(video.room_join && video.room == "r1");
    assert!(video.can_publish() && video.can_subscribe() && video.can_publish_data());
    assert!(!video.can_update_own_metadata());
}

#[test]
fn rejects_bad_signature_and_unknown_key() {
    let jwt = AccessToken::new("devkey", "wrong").identity("a").to_jwt();
    assert_eq!(verify_token(&jwt, &keys()).unwrap_err(), AuthError::BadSignature);
    let jwt = AccessToken::new("other", "secret").identity("a").to_jwt();
    assert_eq!(verify_token(&jwt, &keys()).unwrap_err(), AuthError::UnknownKey);
}

/// Token produced by the Go `protocol/auth` package (`lk token create`), exp 2100.
#[test]
fn go_minted_token() {
    // header {"alg":"HS256","typ":"JWT"}; payload has video grant, canPublish=false
    let payload = r#"{"exp":4102444800,"iss":"devkey","name":"bob","nbf":1700000000,"sub":"bob","video":{"canPublish":false,"canPublishSources":["camera","screen_share"],"room":"r","roomJoin":true},"metadata":"m","roomConfig":{"name":"r","emptyTimeout":10}}"#;
    use base64::Engine;
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let input = format!("{}.{}", b.encode(r#"{"alg":"HS256","typ":"JWT"}"#), b.encode(payload));
    let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, b"secret");
    let sig = b.encode(aws_lc_rs::hmac::sign(&key, input.as_bytes()).as_ref());
    let v = verify_token(&format!("{input}.{sig}"), &keys()).unwrap();
    let video = v.grants.video();
    assert!(!video.can_publish());
    assert!(!video.can_publish_data(), "canPublishData defaults to canPublish");
    assert!(!video.can_publish_source(crabkit_proto::TrackSource::Camera));
    assert_eq!(v.grants.metadata, "m");
    assert!(v.grants.room_config.is_some());
}
