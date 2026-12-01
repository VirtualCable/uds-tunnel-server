use super::*;

use mockito::Server;
use shared::{
    crypt::kem::debug::get_debug_kem_keypair_1024,
    protocol::consts::{TICKET_LENGTH, TUNNEL_AUTH_HEADER, TUNNEL_AUTH_NAMESPACE_PREFIX},
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub const TICKET_ID: &str = "c6s9FAa5fhb854BVMckqUBJ4hOXg2iE5i1FYPCuktks4eNZD";

// Original JSON structure before encryption
// {
//     'remotes':
//         [
//             {'host': 'example.com', 'port': 12345},
//             {'host': 'example.com', 'port': 12345}
//         ],
//     'notify': 'notify_ticket',
//     'shared_secret': '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
// }

pub const TICKET_RESPONSE_JSON: &str = r#"{"algorithm":"MLKEM1024-AES-256-GCM","ciphertext":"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","data":"vh9ZHq8rxNytt+wdgfiq3gk2GhJbA0jSVncvVBuTv9MNW4HIMrvanWkX8aJiBV5uAZ5h4oTZlksEjp2+cYC3BuoRLn1GcvutscHshQUgJUKI0hqvtLnyKmOHdRXBiUr/ah5fTHnIhGN9U6jtFPT1+Y9qOQIwctwdM4YA7BJgZZMha3f5LGSNIuKa8sLSV9Gn3ZAhsSKm0ccDIJVizcJ3EfQ/M5bJ1WQfvmp/btfIN9rPqW/3FYScz4PqVrAaE8ZZETNE7ROXbuys2KMOhQdIFb4="}"#;

async fn setup_server_and_api(auth_token: &str) -> (mockito::ServerGuard, HttpBrokerApi) {
    log::setup_logging("debug", log::LogType::Test);

    let server = Server::new_async().await;
    let url = server.url() + "/"; // For testing, our base URL will be the mockito server

    log::info!("Setting up mock server and API client");
    let (private_key, public_key) = get_debug_kem_keypair_1024();

    let api = HttpBrokerApi::new(&url, auth_token, false).with_keys(private_key, public_key);
    // Pass the base url (without /ui) to the API
    (server, api)
}

#[tokio::test]
async fn test_http_broker() {
    let auth_token = "test_token";
    let (mut server, api) = setup_server_and_api(auth_token).await;
    let ticket: Ticket = TICKET_ID.as_bytes().try_into().unwrap();
    let ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 27, 0, 1)), 0);
    let _m = server
        .mock("POST", "/")
        .match_header(
            TUNNEL_AUTH_HEADER,
            format!("Bearer {}{}", TUNNEL_AUTH_NAMESPACE_PREFIX, auth_token).as_str(),
        )
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(TICKET_RESPONSE_JSON)
        .create();
    let response = api.start_connection(&ticket, ip).await.unwrap();
    assert_eq!(response.remotes[0].host, "example.com");
    assert_eq!(response.remotes[0].port, 12345);
    assert_eq!(response.notify, "notify_ticket");
    assert_eq!(
        *response.get_shared_secret().unwrap().as_ref(),
        [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67,
            0x89, 0xab, 0xcd, 0xef
        ]
    );
}

#[tokio::test]
async fn test_http_broker_sends_sk_prefixed_auth_header() {
    // Operator pre-configured the new namespace prefix; the header MUST
    // carry the prefix exactly once, NOT be doubled.
    let auth_token = "sk-abc123def456";
    let (mut server, api) = setup_server_and_api(auth_token).await;
    let ticket: Ticket = TICKET_ID.as_bytes().try_into().unwrap();
    let ip = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(172, 27, 0, 1)), 0);
    let _m = server
        .mock("POST", "/")
        .match_header(TUNNEL_AUTH_HEADER, "Bearer sk-abc123def456")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(TICKET_RESPONSE_JSON)
        .create();
    let response = api.start_connection(&ticket, ip).await.unwrap();
    assert_eq!(response.remotes[0].host, "example.com");
}

#[tokio::test]
async fn test_http_broker_stop() {
    let auth_token = "test_token";
    let (mut server, api) = setup_server_and_api(auth_token).await;
    let ticket: Ticket = [b'A'; TICKET_LENGTH].into();
    let _m = server
        .mock("POST", "/")
        .match_header(
            TUNNEL_AUTH_HEADER,
            format!("Bearer {}{}", TUNNEL_AUTH_NAMESPACE_PREFIX, auth_token).as_str(),
        )
        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
            "command": "stop",
            "ticket": ticket.as_str(),
            "sent": 1234,
            "recv": 5678,
        })))
        .with_status(200)
        .create();
    let result = api.stop_connection(&ticket, 1234, 5678).await;
    assert!(result.is_ok());
}
