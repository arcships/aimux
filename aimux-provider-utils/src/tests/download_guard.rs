use std::net::IpAddr;

use aimux_provider::error::AiMuxError;

use crate::download_guard::{
    is_public_download_address, validate_download_url, validate_resolved_download_addresses,
};

#[test]
fn rejected_url_error_omits_userinfo_and_query() {
    let error = validate_download_url("ftp://user:secret@example.com/file?token=t0k")
        .expect_err("ftp must be blocked");
    let message = error.to_string();
    assert!(message.contains("ftp://example.com/file"), "{message}");
    assert!(!message.contains("secret"), "{message}");
    assert!(!message.contains("t0k"), "{message}");
}

fn public(address: &str) -> bool {
    is_public_download_address(address.parse().unwrap())
}

#[test]
fn address_policy_matches_ai_sdk_ranges() {
    for address in [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "127.255.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fd12::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
        "2001:db8::1",
        "3fff::1",
        "3fff:fff::1",
        "::7f00:1",
        "::ffff:7f00:1",
        "::ffff:0:7f00:1",
        "64:ff9b::7f00:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b:1::a9fe:a9fe",
    ] {
        assert!(!public(address), "{address} must be blocked");
    }

    for address in [
        "8.8.8.8",
        "100.63.0.1",
        "100.128.0.1",
        "172.15.0.1",
        "172.32.0.1",
        "192.0.3.1",
        "198.51.101.1",
        "203.0.114.1",
        "2606:4700::1",
        "3fff:1000::1",
        "::ffff:808:808",
        "64:ff9b::808:808",
    ] {
        assert!(public(address), "{address} must be allowed");
    }
}

#[test]
fn url_policy_matches_ai_sdk_hostname_and_scheme_rules() {
    for url in [
        "http://localhost/file",
        "http://localhost./file",
        "http://localhost..../file",
        "http://LOCALHOST..../file",
        "http://myhost.local/file",
        "http://myhost.local./file",
        "http://myhost.local..../file",
        "http://app.localhost/file",
        "http://app.localhost./file",
        "http://app.localhost..../file",
        "http://metadata.google.internal/file",
        "http://metadata.google.internal..../file",
        "http://127.0.0.1/file",
        "http://127.0.0.1./file",
        "http://127.0.0.1.../file",
        "http://./file",
        "http://..../file",
        "http://2130706433/file",
        "http://0x7f000001/file",
        "http://0177.0.0.1/file",
        "http://[::127.0.0.1]/file",
        "http://[::ffff:0:127.0.0.1]/file",
        "http://[64:ff9b::169.254.169.254]/file",
        "http://[64:ff9b:1::169.254.169.254]/file",
        "file:///etc/passwd",
        "ftp://example.com/file",
        "data:text/plain;base64,aGVsbG8=",
        "javascript:alert(1)",
    ] {
        assert!(validate_download_url(url).is_err(), "{url} must be blocked");
    }

    for url in [
        "https://example.com/file",
        "https://example.com./file",
        "https://example.com..../file",
        "http://8.8.8.8/file",
    ] {
        validate_download_url(url).unwrap_or_else(|error| {
            panic!("{url} must be allowed: {error:?}");
        });
    }
}

#[test]
fn long_trailing_dot_runs_are_stripped_without_bypassing_the_guard() {
    let dots = ".".repeat(100_000);
    for host in [
        "localhost",
        "myhost.local",
        "app.localhost",
        "metadata.google.internal",
        "127.0.0.1",
    ] {
        let url = format!("http://{host}{dots}/file");
        let error =
            validate_download_url(&url).expect_err("a trailing-dot local hostname must be blocked");
        assert!(
            matches!(error, AiMuxError::InvalidArgument { .. }),
            "{host}: {error:?}"
        );
    }
    let public = format!("https://example.com{dots}/file");
    validate_download_url(&public).unwrap_or_else(|error| {
        panic!("public host with a long trailing-dot run must be allowed: {error:?}");
    });
}

#[test]
fn resolved_address_validation_fails_closed_and_preserves_all_answers() {
    let empty = validate_resolved_download_addresses("empty.example", Vec::new())
        .expect_err("an empty DNS answer must fail closed");
    assert!(
        matches!(empty, AiMuxError::InvalidArgument { ref message, .. } if message.contains("did not resolve"))
    );

    let mixed = validate_resolved_download_addresses(
        "mixed.example",
        vec!["8.8.8.8".parse().unwrap(), "127.0.0.1".parse().unwrap()],
    )
    .expect_err("one private answer must reject the entire DNS result");
    assert!(
        matches!(mixed, AiMuxError::InvalidArgument { ref message, .. } if message.contains("non-public"))
    );

    let all = validate_resolved_download_addresses(
        "public.example",
        vec![
            "8.8.8.8".parse().unwrap(),
            "1.1.1.1".parse().unwrap(),
            "8.8.8.8".parse().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(
        all,
        vec![
            "8.8.8.8".parse::<IpAddr>().unwrap(),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        ]
    );
}
