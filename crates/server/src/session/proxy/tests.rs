// BSD 3-Clause License
// Copyright (c) 2026, Virtual Cable S.L.
// All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
//
// 1. Redistributions of source code must retain the above copyright notice,
//    this list of conditions and the following disclaimer.
//
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
//
// 3. Neither the name of the copyright holder nor the names of its contributors
//    may be used to endorse or promote products derived from this software
//    without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
// DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
// SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
// CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
// OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

// Authors: Adolfo Gómez, dkmaster at dkmon dot com
use super::*;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use shared::{crypt::types::SharedSecret, protocol::ticket::Ticket};

use crate::session::Session;

const TEST_CHANNEL_ID: u16 = 1;

// Create an "remote server" for testing, and return the host:port, a stop trigger,
// a sender to send data to the server, and a receiver to get data from the server
async fn create_test_server() -> (
    String,
    Trigger,
    flume::Sender<Vec<u8>>,
    flume::Receiver<Vec<u8>>,
) {
    let stop = Trigger::new();
    let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = TcpListener::bind(&addr).await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let host_port = format!("{}:{}", local_addr.ip(), local_addr.port());
    let stop_clone = stop.clone();
    let (tx, rx) = flume::bounded(100);
    let (tx2, rx2) = flume::bounded::<Vec<u8>>(100);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_clone.wait_async() => {
                    break;
                }
                result = listener.accept() => {
                    match result {
                        Ok((stream, _)) => {
                            let tx_clone = tx.clone();
                            let rx2 = rx2.clone();
                            let stop_inner = stop_clone.clone();
                            tokio::spawn(async move {
                                let (mut reader, mut writer) = stream.into_split();
                                let mut buf = vec![0u8; 1024];
                                loop {
                                    tokio::select! {
                                        _ = stop_inner.wait_async() => {
                                            log::debug!("Test server stopping");
                                            break;
                                        }
                                        result = reader.read(&mut buf) => {
                                            match result {
                                                Ok(0) => break, // Connection closed
                                                Ok(n) => {
                                                    log::debug!("Test server received {} bytes", n);
                                                    tx_clone.send_async(buf[..n].to_vec()).await.unwrap();
                                                }
                                                Err(e) => {
                                                    log::error!("Error reading from stream: {}", e);
                                                    break;
                                                }
                                            }
                                        }
                                        msg = rx2.recv_async() => {
                                            match msg {
                                                Ok(data) => {
                                                    log::debug!("Test server sending {} bytes", data.len());
                                                    if let Err(e) = writer.write_all(&data).await {
                                                        log::error!("Error writing to stream: {}", e);
                                                        break;
                                                    }
                                                }
                                                Err(e) => {
                                                    log::error!("Error receiving from channel: {}", e);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            log::error!("Error accepting connection: {}", e);
                            break;
                        }
                    }
                }
            }
        }
    });
    (host_port, stop, tx2, rx)
}

async fn wait_for_session_existence(session_id: &SessionId, must_exists: bool) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let exists = SessionManager::get_instance()
                .get_session(session_id)
                .is_some();
            if exists == must_exists {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await?;
    Ok(())
}

fn new_session_for_test(remote: &str) -> Session {
    Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        Trigger::new(),
        "127.0.0.1:0".parse().unwrap(),
        vec![remote.to_string()],
    )
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn attach_detach_basic() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);

    let stop = Trigger::new();
    let session = new_session_for_test("127.0.0.1:1234");
    let session = SessionManager::get_instance().add_session(session)?;
    let (proxy, handle) = Proxy::new(stop.clone());
    let _task = proxy.run(*session.id());

    let server = handle.start_server().await?;

    assert!(!server.tx.is_disconnected());

    handle.stop_server().await; // Will end proxy, and in turn, the session 

    // Should trigger stop, check on a timeout to avoid test lock
    assert!(
        stop.wait_timeout_async(std::time::Duration::from_secs(2))
            .await
            .is_ok()
    );
    Ok(())
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn messages_preserve_order() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);

    let (host_port, stop_server, _server_tx, server_rx) = create_test_server().await;

    let stop = Trigger::new();
    let (proxy, handle) = Proxy::new(stop.clone());
    let session = SessionManager::get_instance().add_session(Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        stop.clone(),
        "127.1.2.3:1234".parse().unwrap(),
        vec![host_port],
    ))?;
    let _task = proxy.run(*session.id());

    let server = handle.start_server().await?;
    // Send open channel command
    server
        .tx
        .send_async(
            protocol::Command::OpenChannel {
                channel_id: TEST_CHANNEL_ID,
            }
            .to_message(),
        )
        .await?;

    let count = 1000;

    for i in 0u32..count {
        server
            .tx
            .send_async(protocol::PayloadWithChannel::new(
                TEST_CHANNEL_ID,
                i.to_be_bytes().as_slice(),
            ))
            .await?;
    }

    // read and verify order
    // Note that this channel can contain more than 1 message per recv, so we need to handle that
    let mut received = 0u32;
    while received < count {
        let data = server_rx.recv_async().await?;
        for chunk in data.chunks(4) {
            let value = u32::from_be_bytes(chunk.try_into().unwrap());
            assert_eq!(value, received);
            received += 1;
        }
    }
    assert_eq!(received, count);

    // Stop TCP server, will close the connection and the proxy should close the client
    // But we do not have a method to check that, so we just stop everything

    // (So this part is only for debugginb purposes better than actual test)
    stop_server.trigger();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Stop proxy
    stop.trigger();
    // Session should be removed
    wait_for_session_existence(session.id(), false).await?;
    Ok(())
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn buffer_size_works() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);

    let stop = Trigger::new();
    let session = new_session_for_test("127.0.0.1:1234");
    let session = SessionManager::get_instance().add_session(session)?;

    let (proxy, handle) = Proxy::new(stop.clone());
    let _task = proxy.run(*session.id());

    let server = handle.start_server().await?;
    // No client, will cause buffer to fill up
    // Send until full buffer
    for _ in 0..(protocol::consts::CHANNEL_SIZE) {
        server.tx.try_send(protocol::PayloadWithChannel::new(
            TEST_CHANNEL_ID,
            &[1, 2, 3],
        ))?;
    }
    // No fail yet

    // Next send should fail
    if let Err(e) = server.tx.try_send(protocol::PayloadWithChannel::new(
        TEST_CHANNEL_ID,
        &[1, 2, 3],
    )) {
        log::info!("Expected error on full buffer: {}", e);
    } else {
        panic!("Expected error on full buffer");
    }

    // No panic, no deadlock
    stop.trigger();
    Ok(())
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn reattach_server_works() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);
    let (host_port, stop_server, server_tx, server_rx) = create_test_server().await;

    let stop = Trigger::new();
    let (proxy, handle) = Proxy::new(stop.clone());
    let session = SessionManager::get_instance().add_session(Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        stop.clone(),
        "127.1.2.3:1234".parse().unwrap(),
        vec![host_port],
    ))?;
    let _task = proxy.run(*session.id());

    let server1 = handle.start_server().await?;

    // Send open channel command
    server1
        .tx
        .send_async(
            protocol::Command::OpenChannel {
                channel_id: TEST_CHANNEL_ID,
            }
            .to_message(),
        )
        .await?;

    // let client = handle.attach_client(TEST_CHANNEL_ID).await?;
    server1
        .tx
        .send_async(protocol::PayloadWithChannel::new(TEST_CHANNEL_ID, b"first"))
        .await?;
    let msg = server_rx.recv_async().await?;
    assert_eq!(msg, b"first");

    server_tx.send_async(b"from server".to_vec()).await?;
    let msg = server1.rx.recv_async().await?;
    assert_eq!(msg.payload.as_ref(), b"from server");
    assert_eq!(msg.channel_id, TEST_CHANNEL_ID);

    // Fail server will allow us to reattach
    handle.fail_server().await;

    let server2 = handle.start_server().await?;
    server2
        .tx
        .send_async(protocol::PayloadWithChannel::new(
            TEST_CHANNEL_ID,
            b"second",
        ))
        .await?;
    let msg = server_rx.recv_async().await?;
    assert_eq!(msg, b"second");

    assert!(!stop.is_triggered());

    server_tx.send_async(b"from server".to_vec()).await?;
    let msg = server2.rx.recv_async().await?;
    assert_eq!(msg.payload.as_ref(), b"from server");
    assert_eq!(msg.channel_id, TEST_CHANNEL_ID);

    // Close server will trigger stop as server is gone
    handle.stop_server().await;
    assert!(
        stop.wait_timeout_async(std::time::Duration::from_secs(1))
            .await
            .is_ok()
    );

    // Session should be removed
    wait_for_session_existence(session.id(), false).await?;

    // Stop our test server
    stop_server.trigger();

    Ok(())
}

// Regression tests for the bounds-check on `create_client`. Without
// these checks an attacker (or buggy client) holding a valid ticket
// could either grow `clients_senders` up to `u16::MAX` (memory DoS)
// or trigger an out-of-bounds index into `session.remotes` (panic).
#[serial_test::serial(manager)]
#[tokio::test]
async fn create_client_rejects_channel_id_zero() -> Result<()> {
    use super::channels::ClientChannels;

    let session = std::sync::Arc::new(new_session_for_test("127.0.0.1:1"));
    let mut channels = ClientChannels::new();

    let err = channels.create_client(0, session).await.unwrap_err();
    assert!(
        err.to_string().contains("reserved for the control channel"),
        "{}",
        err
    );
    assert_eq!(channels.slots_len(), 0);
    Ok(())
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn create_client_rejects_id_above_remotes_len() -> Result<()> {
    use super::channels::ClientChannels;

    // Session has exactly one remote, so any id > 1 must be rejected.
    let session = std::sync::Arc::new(new_session_for_test("127.0.0.1:1"));
    let mut channels = ClientChannels::new();

    let err = channels
        .create_client(2, session.clone())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("only 1 remotes available"),
        "{}",
        err
    );
    assert_eq!(channels.slots_len(), 0);

    // u16::MAX must be rejected before any allocation happens.
    let err = channels.create_client(u16::MAX, session).await.unwrap_err();
    // Could be the remotes check or the hard cap; either way no allocation.
    assert!(
        err.to_string().contains("only 1 remotes available")
            || err.to_string().contains("exceeds hard cap"),
        "{}",
        err
    );
    assert_eq!(channels.slots_len(), 0);
    Ok(())
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn create_client_rejects_id_above_hard_cap() -> Result<()> {
    use super::channels::ClientChannels;

    // Hard cap is MAX_CHANNEL_ID; use a remote that is *not* a real
    // server (port 1 is reserved) so that, even if the cap check were
    // missing, the test would block on TcpStream::connect for a long time
    // instead of returning quickly. The hard cap must reject before any
    // network call.
    let session = std::sync::Arc::new(new_session_for_test("127.0.0.1:1"));
    let mut channels = ClientChannels::new();

    let above_cap = shared::protocol::consts::MAX_CHANNEL_ID + 1;
    let err = channels
        .create_client(above_cap, session)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds hard cap"), "{}", err);
    assert_eq!(channels.slots_len(), 0);
    Ok(())
}

// Regression tests for `close_client` bounds. Channel 0 is the control
// channel: `CloseChannel { channel_id: 0 }` from an authenticated peer
// used to index `clients_senders[(0 - 1) as usize]`, panicking (debug
// overflow / release out-of-bounds). The panic aborts the spawned proxy
// task before its `stop.trigger()` + `remove_session` cleanup runs, so
// the session leaks in the SessionManager indefinitely.
#[tokio::test]
async fn close_client_channel_zero_is_noop() {
    use super::channels::ClientChannels;

    let mut channels = ClientChannels::new();
    // Must not panic and must not touch any slot.
    channels.close_client(0);
    assert_eq!(channels.slots_len(), 0);
}

#[tokio::test]
async fn close_client_rejects_out_of_range_ids() {
    use super::channels::ClientChannels;

    let mut channels = ClientChannels::new();
    // No client ever created: any id is out of range, must not panic.
    channels.close_client(1);
    channels.close_client(u16::MAX);
    assert_eq!(channels.slots_len(), 0);
}

// Full proxy-level regression: the client channel of an established
// session sends `CloseChannel { channel_id: 0 }` on the control channel
// (exactly the PoC of the leak). The proxy must survive the command
// (the guard turns it into a no-op); before the fix the panic aborted
// the proxy task and bypassed its session cleanup, leaking the session.
#[serial_test::serial(manager)]
#[tokio::test]
async fn proxy_survives_close_channel_zero_and_reaps_session() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);

    let (host_port, stop_server, _server_tx, _server_rx) = create_test_server().await;

    let stop = Trigger::new();
    let (proxy, handle) = Proxy::new(stop.clone());
    let session = SessionManager::get_instance().add_session(Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        stop.clone(),
        "127.1.2.3:1234".parse().unwrap(),
        vec![host_port],
    ))?;
    let task = proxy.run(*session.id());

    let server = handle.start_server().await?;

    // Open a legitimate channel, then close channel 0 from the client side
    server
        .tx
        .send_async(
            protocol::Command::OpenChannel {
                channel_id: TEST_CHANNEL_ID,
            }
            .to_message(),
        )
        .await?;
    server
        .tx
        .send_async(protocol::PayloadWithChannel::new(
            0,
            protocol::Command::CloseChannel { channel_id: 0 }
                .to_bytes()
                .as_slice(),
        ))
        .await?;

    // Give the proxy time to process the command. On the unfixed code the
    // panic here aborts the task and the session never leaves the manager.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    // The proxy task must be alive (the command was a no-op).
    assert!(
        !task.is_finished(),
        "proxy task aborted: CloseChannel(0) panicked inside the session proxy"
    );

    // On clean shutdown, the proxy must reap the session it leaked before
    // the fix (the panic path skipped this cleanup).
    handle.stop_server().await;
    wait_for_session_existence(session.id(), false).await?;
    stop_server.trigger();

    Ok(())
}

// B1 regression (unit): the slot's generation must follow the newest
// `create_client`. A replacement mints a fresh generation, so death
// notices from the replaced stream no longer match the slot.
#[serial_test::serial(manager)]
#[tokio::test]
async fn slot_generation_tracks_the_latest_create_client() -> Result<()> {
    use super::channels::ClientChannels;

    let (host_port, stop_server, _server_tx, _server_rx) = create_test_server().await;
    let session = std::sync::Arc::new(new_session_for_test(&host_port));
    let mut channels = ClientChannels::new();

    channels
        .create_client(TEST_CHANNEL_ID, session.clone())
        .await?;
    assert!(channels.generation_matches(TEST_CHANNEL_ID, 0));
    assert!(!channels.generation_matches(TEST_CHANNEL_ID, 1));

    // Reopen the same channel: replaces the slot with a new generation.
    channels.create_client(TEST_CHANNEL_ID, session).await?;
    assert!(channels.generation_matches(TEST_CHANNEL_ID, 1));
    assert!(
        !channels.generation_matches(TEST_CHANNEL_ID, 0),
        "a notice from the replaced generation must not match the current slot"
    );

    stop_server.trigger();
    Ok(())
}

// Audit regression (openchannel-unbounded-channel-replacement-churn):
// reopening a live channel forces a remote-facing TcpStream::connect per
// OpenChannel command. The per-session token bucket must reject unbounded
// churn: the initial burst (MAX_CHANNEL_ID connects) is allowed, the next
// immediate reopen is refused, and a paced retry succeeds once a token
// refills. The legitimate reconnect-after-death path still works.
#[serial_test::serial(manager)]
#[tokio::test]
async fn channel_reopen_churn_is_rate_limited() -> Result<()> {
    use super::channels::ClientChannels;
    use shared::protocol::consts::MAX_CHANNEL_ID;

    let (host_port, stop_server, _server_tx, _server_rx) = create_test_server().await;
    let mut channels = ClientChannels::new();

    // One session naming the test server as every remote, so each of the
    // MAX_CHANNEL_ID channels maps to a valid remote index.
    let remotes = vec![host_port.clone(); MAX_CHANNEL_ID as usize];
    let session = Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        Trigger::new(),
        "127.0.0.1:0".parse().unwrap(),
        remotes,
    );
    let session = std::sync::Arc::new(session);

    // Initial burst: up to MAX_CHANNEL_ID connects must all succeed.
    for i in 0..MAX_CHANNEL_ID {
        channels
            .create_client(i + 1, session.clone())
            .await
            .unwrap_or_else(|e| panic!("burst connect {} must be allowed: {e}", i + 1));
    }

    // Sustained churn: the next immediate reopen must be refused.
    let err = channels
        .create_client(1, session.clone())
        .await
        .expect_err("churn connect beyond the burst must be rate limited");
    assert!(
        err.to_string().contains("rate limit"),
        "unexpected error: {err}"
    );

    // Paced retry: after one refill interval a connect is allowed again.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    channels
        .create_client(1, session)
        .await
        .expect("paced reconnect after refill must succeed");

    stop_server.trigger();
    Ok(())
}

// B1 regression (end to end): a stop notice carrying a generation that no
// longer owns the channel slot must be ignored by the proxy.
//
// History: the proxy used to stop and clear the slot by channel id alone.
// When a channel was reopened (`create_client` replacing the live slot),
// the replaced generation's stream dies and its `ClientStopped` notice can
// arrive once the newer generation already owns the slot. Judging by
// channel id alone, the stale notice stopped the new stream and cleared
// its sender, so every frame the server kept forwarding to that channel
// was silently dropped (`send_to_channel` on a cleared slot is a no-op).
// The notice now carries the stream's generation and the proxy only tears
// the slot down when it still matches. Explicit expirations — the notice
// of the generation that really owns the slot — keep working unchanged.
#[serial_test::serial(manager)]
#[tokio::test]
async fn stale_stop_notice_does_not_kill_the_reopened_channel() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);

    let (host_port, stop_server, _server_tx, server_rx) = create_test_server().await;

    let stop = Trigger::new();
    let (proxy, handle) = Proxy::new(stop.clone());
    let session = SessionManager::get_instance().add_session(Session::new(
        SharedSecret::new([0u8; 32]),
        Ticket::new_random(),
        stop.clone(),
        "127.1.2.3:1234".parse().unwrap(),
        vec![host_port],
    ))?;
    let _task = proxy.run(*session.id());

    let server = handle.start_server().await?;

    // Generation 0 owns the channel: traffic flows.
    server
        .tx
        .send_async(
            protocol::Command::OpenChannel {
                channel_id: TEST_CHANNEL_ID,
            }
            .to_message(),
        )
        .await?;
    server
        .tx
        .send_async(protocol::PayloadWithChannel::new(TEST_CHANNEL_ID, b"gen0"))
        .await?;
    let msg = server_rx.recv_async().await?;
    assert_eq!(msg, b"gen0");

    // Reopen the channel: the slot is owned by a newer generation now
    // (the second `create_client` of this proxy is generation id 1).
    server
        .tx
        .send_async(
            protocol::Command::OpenChannel {
                channel_id: TEST_CHANNEL_ID,
            }
            .to_message(),
        )
        .await?;
    // Let the replaced stream die and deliver its own (legitimate) notice
    // so the slot settles on the new generation before the test injects a
    // stale one.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // FIXED BEHAVIOUR PIN: deliver a notice for generation 0 — the
    // replaced generation, i.e. exactly the stale report of the old
    // stream. The slot belongs to generation 1, so the proxy must ignore
    // it. Pre-fix (notices judged by channel id alone) this stopped and
    // cleared the live slot: the payload below was silently dropped and
    // the receive timed out.
    handle.stop_client(TEST_CHANNEL_ID, 0).await;
    server
        .tx
        .send_async(protocol::PayloadWithChannel::new(TEST_CHANNEL_ID, b"gen1"))
        .await?;
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), server_rx.recv_async())
        .await
        .expect("stale stop notice tore down the live channel")?;
    assert_eq!(msg, b"gen1");

    // The matching arm must still work: a notice for the generation that
    // really owns the slot stops and closes it.
    handle.stop_client(TEST_CHANNEL_ID, 1).await;
    server
        .tx
        .send_async(protocol::PayloadWithChannel::new(TEST_CHANNEL_ID, b"gen2"))
        .await?;
    let gone = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        server_rx.recv_async(),
    )
    .await;
    assert!(
        gone.is_err(),
        "the slot still existed after the matching generation's stop notice"
    );

    handle.stop_server().await;
    wait_for_session_existence(session.id(), false).await?;
    stop_server.trigger();
    Ok(())
}
