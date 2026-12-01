//! Soak: whole-server teardown / resource-leak invariants under
//! hostile-but-authenticated client behaviour.
//!
//! Self-contained (does not reuse the private helpers in `connection::tests`)
//! so it can live outside the files the other regression suites occupy.
//!
//! Adversary: a client that owns a valid ticket (so it can complete the Open
//! handshake) and then misbehaves at the protocol level right before or after
//! tearing the connection down. For every behaviour the invariant is the same:
//! the `SessionManager` must return to its pre-iteration size — a session that
//! survives the client is a slot leak and, repeated, a `max_sessions` DoS.
#![allow(unused_imports)]

use std::sync::Arc;
use std::time::Duration;

use mockito::{Matcher, Server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use shared::{
    crypt::{
        Crypt,
        tunnel::derive_tunnel_material,
        types::{PacketBuffer, SharedSecret},
    },
    protocol::{
        Command,
        consts::{HANDSHAKE_V2_SIGNATURE, TICKET_LENGTH, TUNNEL_AUTH_HEADER},
        handshake::HandshakeCommand,
        ticket::Ticket,
    },
};

use crate::{config, connection::handle_connection, session::SessionManager};

const TICKET_ID: &str = "c6s9FAa5fhb854BVMckqUBJ4hOXg2iE5i1FYPCuktks4eNZD";
const KNOWN_SECRET_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Pre-encrypted broker ticket response for `TICKET_ID` (deterministic
/// `cfg(test)` KEM keypair). One remote, notify = "B"*48.
const BROKER_RESPONSE: &str = r#"{"algorithm":"MLKEM1024-AES-256-GCM","ciphertext":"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","data":"pXBKXAcx78ZMZQ9cougOqFdpN4B3hp0W33yFd+3haO9UdNM1Zo4fbpSu0eLhkLP8IsxEC1BMvCSFpb1a8huX/j8RVZw58MqnwewucSAC41r9O4mnmGard4Fqluo0qF/9wnmZXIJj+kKoiVVB84TTvbd9RvaAyHT/n1c29EaOD89fesnX70teojLcC9V7tv3ebWUCnRwhJ7HtL4wuQF89pCIWda5QMNeykvOjaoqbvwdex/cjlzrV+RVcEGLwJHu/IcKMtTGH6UbDLWlfv/zWrI3eMuCFWdFU+SJIR7mGhtUyPASFqQGyiff6zTVkbxg="}"#;

async fn setup_broker() -> mockito::ServerGuard {
    let mut server = Server::new_async().await;
    {
        let cfg = config::get();
        let mut cfg = cfg.write().unwrap();
        cfg.use_proxy_protocol = Some(false);
        cfg.broker_auth_token = "test_token".to_string();
        cfg.dangerous_disable_ssl_verify = Some(false);
        cfg.ticket_api_url = server.url() + "/";
        cfg.max_sessions = None;
        cfg.max_sessions_per_remote = None;
        // NOTE: do not touch `udp_enabled` here — the UDP e2e tests rely on the
        // default and this global is not reset by the shared test setup.
    }
    server
        .mock("POST", "/")
        .match_header(TUNNEL_AUTH_HEADER, Matcher::Regex("Bearer sk-".into()))
        .match_body(Matcher::PartialJson(
            serde_json::json!({"command": "start"}),
        ))
        .with_status(200)
        .with_body(BROKER_RESPONSE)
        .create_async()
        .await;
    server
        .mock("POST", "/")
        .match_header(TUNNEL_AUTH_HEADER, Matcher::Regex("Bearer sk-".into()))
        .match_body(Matcher::PartialJson(serde_json::json!({"command": "stop"})))
        .with_status(200)
        .with_body("{}")
        .create_async()
        .await;
    server
}

fn client_crypts(ticket: &Ticket) -> (Crypt, Crypt) {
    let secret = SharedSecret::from_hex(KNOWN_SECRET_HEX).unwrap();
    let material = derive_tunnel_material(&secret, ticket).unwrap();
    // out = launcher->server, in = server->launcher
    (
        Crypt::new(&material.key_receive, 0),
        Crypt::new(&material.key_send, 0),
    )
}

#[derive(Debug, Clone, Copy)]
enum Abuse {
    /// Handshake only, never echo the ticket (server hits the 1 s confirm timeout).
    DropBeforeConfirm,
    /// Full handshake, then drop the socket (EOF teardown path, 5 s grace).
    DropAfterConfirm,
    /// Full handshake, then a proper `Close` control command.
    Close,
    /// Full handshake, then a `Nop` (keep-alive) and drop.
    Nop,
    /// Full handshake, then a non-UTF8 garbage frame on the control channel.
    Garbage,
    /// Full handshake, then `CloseChannel{1}` for a channel never opened.
    CloseUnoppened,
}

/// One iteration: drive a session with  and report whether the session
/// table came back to  within a bounded wait.
async fn one_iteration(abuse: Abuse) -> bool {
    let ticket = Ticket::new(TICKET_ID.as_bytes().try_into().unwrap());
    let manager = SessionManager::get_instance();
    let baseline = manager.count();

    let server = setup_broker().await;
    let (mut client, server_side) = tokio::io::duplex(128 * 1024);
    let (reader, writer) = tokio::io::split(server_side);
    let task = tokio::spawn(async move {
        let _ = handle_connection(reader, writer, "127.0.0.1:0".parse().unwrap()).await;
    });

    let (mut out, mut inc) = client_crypts(&ticket);

    let mut hs = Vec::new();
    hs.extend_from_slice(HANDSHAKE_V2_SIGNATURE);
    hs.push(HandshakeCommand::Open.into());
    hs.extend_from_slice(ticket.as_ref());
    client.write_all(&hs).await.ok();

    if !matches!(abuse, Abuse::DropBeforeConfirm) {
        out.write(&mut client, 1, ticket.as_ref()).await.ok();
        // Read the OpenResponse (it is one encrypted frame on any channel).
        let mut buffer = PacketBuffer::new();
        let _ =
            tokio::time::timeout(Duration::from_secs(3), inc.read(&mut client, &mut buffer)).await;

        let msg = match abuse {
            Abuse::Close => Some(Command::Close.to_message()),
            Abuse::Nop => Some(Command::Nop.to_message()),
            Abuse::CloseUnoppened => Some(Command::CloseChannel { channel_id: 1 }.to_message()),
            _ => None,
        };
        if let Some(msg) = msg {
            out.write(&mut client, 0, msg.payload.as_ref()).await.ok();
        }
        if matches!(abuse, Abuse::Garbage) {
            out.write(&mut client, 0, &[0xFFu8, 0xFE, 0xFD, 0xFC])
                .await
                .ok();
        }
    }

    drop(client); // abrupt close
    task.abort();

    // Abrupt drops take the designed 5 s recovery grace before the session is
    // reaped, so allow for it; the loop still exits as soon as the table drains.
    let tries = 120;
    for _ in 0..tries {
        if manager.count() <= baseline {
            drop(server);
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let after = manager.count();
    eprintln!("LEAK: abuse={abuse:?} baseline={baseline} after={after}");
    drop(server);
    false
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn teardown_never_leaks_a_session() {
    for abuse in [
        Abuse::DropBeforeConfirm,
        Abuse::Close,
        Abuse::Nop,
        Abuse::Garbage,
        Abuse::CloseUnoppened,
        Abuse::Close,
        Abuse::DropAfterConfirm,
    ] {
        assert!(one_iteration(abuse).await, "session leaked after {abuse:?}");
    }
}

/// Two sessions open at once, each torn down independently: neither the other's
/// teardown nor the shared proxy/manager state may keep a slot alive.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn two_concurrent_sessions_both_reap() {
    let ticket = Ticket::new(TICKET_ID.as_bytes().try_into().unwrap());
    let manager = SessionManager::get_instance();
    let baseline = manager.count();

    let server = setup_broker().await;
    let mut clients = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let (client, server_side) = tokio::io::duplex(128 * 1024);
        let (reader, writer) = tokio::io::split(server_side);
        tasks.push(tokio::spawn(async move {
            let _ = handle_connection(reader, writer, "127.0.0.1:0".parse().unwrap()).await;
        }));
        clients.push(client);
    }

    let mut crypts = Vec::new();
    for client in clients.iter_mut() {
        let (mut out, mut inc) = client_crypts(&ticket);
        let mut hs = Vec::new();
        hs.extend_from_slice(HANDSHAKE_V2_SIGNATURE);
        hs.push(HandshakeCommand::Open.into());
        hs.extend_from_slice(ticket.as_ref());
        client.write_all(&hs).await.unwrap();
        out.write(client, 1, ticket.as_ref()).await.unwrap();
        let mut buffer = PacketBuffer::new();
        let _ = tokio::time::timeout(Duration::from_secs(3), inc.read(client, &mut buffer)).await;
        crypts.push(out);
    }

    assert!(
        manager.count() >= baseline + 2,
        "expected two registered sessions, got {}",
        manager.count()
    );

    // Close both properly.
    for (client, out) in clients.iter_mut().zip(crypts.iter_mut()) {
        let msg = Command::Close.to_message();
        let _ = out.write(client, 0, msg.payload.as_ref()).await;
    }
    drop(clients);
    for t in tasks {
        t.abort();
    }

    let mut ok = false;
    for _ in 0..60 {
        if manager.count() <= baseline {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(server);
    assert!(ok, "sessions leaked: {}", manager.count());
}
