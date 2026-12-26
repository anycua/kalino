use super::{follow, IDLING};

#[test]
fn redirects_keep_credentials_on_origin_and_preserve_post() {
    let url = "https://example.invalid/v1/audio";
    assert_eq!(follow(url, true, 307, "../stt").unwrap(), "https://example.invalid/stt");
    assert!(follow(url, true, 302, "/stt").is_err());
    assert!(follow(url, false, 302, "//other.invalid/stt").is_err());
    assert!(follow(url, false, 302, "http://example.invalid/stt").is_err());
}

#[test]
fn aging_an_unused_endpoint_does_not_open_a_connection() {
    let url = "http://127.0.0.1:18900/v1";
    IDLING.age(url, 3600.0);
    assert_eq!(IDLING.count(url), (0, false));
}
