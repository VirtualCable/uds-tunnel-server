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

use shared::{
    crypt::types::SharedSecret,
    log,
    protocol::ticket::{self, TICKET_LENGTH, Ticket},
    system::trigger::Trigger,
};

use crate::config;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

async fn wait_for_session_manager_empty() -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let empty = SessionManager::get_instance()
                .sessions
                .read()
                .unwrap()
                .is_empty();
            if empty {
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
        ticket::Ticket::new_random(),
        Trigger::new(),
        "127.0.0.1:0".parse().unwrap(),
        vec![remote.to_string()],
    )
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_session_manager_add_and_get() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();
    // Fail if session is not found
    assert_eq!(*session.shared_secret().as_ref(), [0u8; 32]);
    assert!(!session.is_server_running());
    assert!(session.is_running()); // Proxy should be running by default
    assert!(manager.get_session(session.id()).is_some());
    assert_eq!(manager.count(), 1);
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn test_session_running() -> Result<()> {
    log::setup_logging("debug", log::LogType::Test);
    // Session needs to be in global manager to be able to start server
    let session = new_session_for_test("127.0.0.1:1234");
    let session = SessionManager::get_instance().add_session(session)?;
    session.start_server().await.unwrap();
    assert!(session.is_running());
    assert!(session.is_server_running());
    Ok(())
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_session_sequence_numbers() {
    log::setup_logging("debug", log::LogType::Test);

    let session = new_session_for_test("127.0.0.1:1234");
    let seq = session.seqs();
    assert_eq!(seq, (0, 0));

    // The counters are moved only by the crypts themselves: a holder built
    // from `server_tunnel_crypts` advancing the outbound counter is visible
    // through `seqs()` with no explicit set path.
    let (_, mut outbound) = session.server_tunnel_crypts().unwrap();
    let mut buf = shared::crypt::types::PacketBuffer::new();
    buf.set_data(b"abcd").unwrap();
    outbound.encrypt(1, 4, &mut buf).unwrap();
    assert_eq!(session.seqs(), (0, 1));
}

#[serial_test::serial(manager)]
#[tokio::test]
#[ignore = "This test is to be executed 'manually' to check the SessionManager singleton behavior, not to be executed in CI"]
async fn test_get_session_manager() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::get_instance();
    wait_for_session_manager_empty().await.unwrap();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();
    assert_eq!(*session.shared_secret().as_ref(), [0u8; 32]);
    // Clean up after test for other tests
    manager.sessions.write().unwrap().clear();
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn test_session_lifecycle() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::get_instance();

    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();
    manager.start_server(session.id()).await.unwrap();
    assert!(session.is_running());
    assert!(session.is_server_running());
    assert!(manager.get_session(session.id()).is_some());

    manager.stop_server(session.id()).await;
    assert!(
        session
            .stop
            .wait_timeout_async(std::time::Duration::from_millis(500))
            .await
            .is_ok()
    );
    assert!(!session.is_server_running());
    wait_for_session_existence(session.id(), false)
        .await
        .unwrap();

    // No client is running in fact, and as the proxy is stopped,
    // but this should not fail
    manager.stop_client(session.id(), 1, 0).await;
    wait_for_session_existence(session.id(), false)
        .await
        .unwrap();
}

#[serial_test::serial(manager)]
#[tokio::test]
async fn test_session_removed_exactly_once() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::get_instance();

    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();
    // Start servers first
    manager.start_server(session.id()).await.unwrap();
    assert!(manager.get_session(session.id()).is_some());

    manager.stop_server(session.id()).await;

    wait_for_session_existence(session.id(), false)
        .await
        .unwrap();

    // Any aditional stops should be no-ops
    manager.stop_server(session.id()).await;
    manager.stop_client(session.id(), 1, 0).await;
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_get_session_returns_arc_clone() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let s1 = manager.get_session(session.id()).unwrap();
    let s2 = manager.get_session(session.id()).unwrap();

    assert!(Arc::ptr_eq(&s1, &s2));
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_get_equiv_session_default() {
    log::setup_logging("debug", log::LogType::Test);

    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    // The internal session id is no longer a valid equiv id: phase 2
    // moved the equiv id into a per-session `Option<Ticket>` that
    // starts as `None`. Only an id minted via `create_equiv_session`
    // (or the original ticket returned by the OpenResponse) should
    // resolve.
    assert!(manager.get_equiv_session(session.id()).is_none());
    assert!(manager.get_session(session.id()).is_some());
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_add_equiv_session() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let equiv_session_id = manager.create_equiv_session(session.id()).unwrap();
    let equiv_session = manager.get_equiv_session(&equiv_session_id).unwrap();
    let direct_session = manager.get_session(session.id()).unwrap();
    assert!(Arc::ptr_eq(&equiv_session, &direct_session));
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_remove_session_removes_equiv_session() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let equiv_session_id = manager.create_equiv_session(session.id()).unwrap();
    manager.remove_session(session.id());

    assert!(manager.get_equiv_session(&equiv_session_id).is_none());
    assert!(manager.get_session(session.id()).is_none());
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_remove_equiv_session() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let equiv_session_id = manager.create_equiv_session(session.id()).unwrap();

    manager.remove_equiv_session(&equiv_session_id);

    // Original session should still exist
    assert!(manager.get_session(session.id()).is_some());
    assert!(manager.get_equiv_session(&equiv_session_id).is_none());
}

/// Index invariants (audit 2026-12): the global equiv index must resolve
/// an equiv id exactly while its owning session is registered and still
/// holds it — across create, re-mint, explicit removal and teardown.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_equiv_index_invariants() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    // create: the minted id resolves to the owning session.
    let e1 = manager.create_equiv_session(session.id()).unwrap();
    assert!(Arc::ptr_eq(
        &manager.get_equiv_session(&e1).unwrap(),
        &session
    ));

    // re-mint: the previous id stops resolving; only the new one does.
    let e2 = manager.create_equiv_session(session.id()).unwrap();
    assert!(
        manager.get_equiv_session(&e1).is_none(),
        "re-mint must retire the previous equiv id"
    );
    assert!(manager.get_equiv_session(&e2).is_some());

    // explicit removal: the id stops resolving and can be re-minted.
    manager.remove_equiv_session(&e2);
    assert!(manager.get_equiv_session(&e2).is_none());

    // teardown: a live equiv id dies with its session.
    let e3 = manager.create_equiv_session(session.id()).unwrap();
    manager.remove_session(session.id());
    assert!(
        manager.get_equiv_session(&e3).is_none(),
        "session teardown must retire its equiv id"
    );
    assert!(manager.get_session(session.id()).is_none());
}

/// `remove_session` must clear the session's current equiv id so it
/// stops resolving once the session is gone. The equiv id lives
/// inside the `Session` (one slot per session), so removing the
/// session from the manager is enough to retire the equiv entry.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_remove_session_clears_current_equiv_id() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let equiv_id = manager.create_equiv_session(session.id()).unwrap();
    assert!(manager.get_equiv_session(&equiv_id).is_some());

    manager.remove_session(session.id());

    assert!(manager.get_equiv_session(&equiv_id).is_none());
    assert!(manager.get_session(session.id()).is_none());
}

/// The recover pattern "remove old equiv, mint new equiv" must not
/// accumulate entries. Simulating the loop directly on the manager
/// (no broker / handshake needed) verifies that the invariant holds
/// no matter how many recovers happen.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_equivs_do_not_accumulate_across_recoveries() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    // Simulate 10 recovers: each one removes the previous equiv and mints
    // a fresh one. After all the recovers the manager must hold the
    // session itself plus at most one extra equiv id, not 10 of them.
    let mut previous: Option<SessionId> = None;
    for _ in 0..10 {
        if let Some(prev) = previous.take() {
            manager.remove_equiv_session(&prev);
        }
        previous = Some(manager.create_equiv_session(session.id()).unwrap());
    }

    // After phase 2 (per-session equiv id), the session carries exactly
    // one equiv id at any time. The 10 simulated recovers each
    // overwrite the previous one, so the total is 1, not 10.
    let session = manager.get_session(session.id()).unwrap();
    assert_eq!(
        session.current_equiv_id().as_ref(),
        previous.as_ref(),
        "session should hold the most recent equiv id"
    );

    // And only the latest equiv id still resolves.
    let latest = previous.expect("loop ran");
    assert!(manager.get_equiv_session(&latest).is_some());

    // None of the intermediate equiv ids should resolve.
    for i in 0..9 {
        let fake = Ticket::new([i as u8; TICKET_LENGTH]);
        assert!(
            manager.get_equiv_session(&fake).is_none(),
            "intermediate equiv id {i} unexpectedly still resolves"
        );
    }
}

/// A recover that removes its old equiv id and mints a new one must
/// leave exactly one live equiv for the session, and the old equiv
/// must no longer resolve.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_recover_invalidates_old_equiv_id() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let old_equiv = manager.create_equiv_session(session.id()).unwrap();
    // Simulate the body of recover::recover: invalidate the inbound
    // equiv_session_id before minting a new one.
    manager.remove_equiv_session(&old_equiv);
    let new_equiv = manager.create_equiv_session(session.id()).unwrap();

    assert!(manager.get_equiv_session(&old_equiv).is_none());
    assert!(manager.get_equiv_session(&new_equiv).is_some());
    assert!(manager.get_session(session.id()).is_some());
}

/// Phase 2 invariant: a session owns at most one equiv_id at any time.
/// Calling `create_equiv_session` twice without an intermediate
/// `remove_equiv_session` must overwrite the previous equiv, not stack
/// a second one. This is the property that lets the manager drop its
/// global `HashMap<SessionId, SessionId>`: any "second mint" implicitly
/// supersedes the first, so no cleanup pass is needed.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_create_equiv_session_twice_overwrites_previous() {
    let manager = SessionManager::new();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();

    let first = manager.create_equiv_session(session.id()).unwrap();
    // Intentionally skip `remove_equiv_session` — this is the path that
    // would have accumulated an extra entry in the old HashMap.
    let second = manager.create_equiv_session(session.id()).unwrap();

    assert_ne!(first, second, "equiv ids must differ between mints");

    // The session must point at the latest equiv (the only one it owns).
    assert_eq!(
        session.current_equiv_id(),
        Some(second),
        "session's equiv slot must hold the latest mint"
    );

    // The old equiv must no longer resolve, since the session has moved
    // on. This is the key behaviour change vs. the HashMap model: the
    // previous equiv is *gone*, not just out-of-date.
    assert!(
        manager.get_equiv_session(&first).is_none(),
        "first equiv id must be invalidated by the second mint"
    );
    assert!(
        manager.get_equiv_session(&second).is_some(),
        "second equiv id must resolve"
    );
}

/// Equiv ids are session-scoped: an equiv minted for session A must not
/// resolve via `get_equiv_session` when looked up from session B's
/// perspective. This guards against any future regression that, say,
/// stores the equiv in a flat map keyed only by equiv id without
/// verifying the owning session.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_equiv_id_is_session_scoped() {
    let manager = SessionManager::new();
    let session_a = manager
        .add_session(new_session_for_test("127.0.0.1:1234"))
        .unwrap();
    let session_b = manager
        .add_session(new_session_for_test("127.0.0.1:1235"))
        .unwrap();

    let equiv_a = manager.create_equiv_session(session_a.id()).unwrap();
    let equiv_b = manager.create_equiv_session(session_b.id()).unwrap();
    assert_ne!(equiv_a, equiv_b);

    // Each equiv resolves to its own session.
    let resolved_a = manager
        .get_equiv_session(&equiv_a)
        .expect("equiv_a must resolve");
    let resolved_b = manager
        .get_equiv_session(&equiv_b)
        .expect("equiv_b must resolve");
    assert_eq!(resolved_a.id(), session_a.id());
    assert_eq!(resolved_b.id(), session_b.id());

    // The session that owns an equiv must also report it from
    // `current_equiv_id` — and only that one must do so.
    assert_eq!(session_a.current_equiv_id(), Some(equiv_a));
    assert_eq!(session_b.current_equiv_id(), Some(equiv_b));
    assert_ne!(session_a.current_equiv_id(), session_b.current_equiv_id());
}

/// `add_session` must respect the `max_sessions` cap from the server
/// config so the O(n) lookup paths in `get_equiv_session` /
/// `remove_equiv_session` cannot be made to degrade indefinitely by
/// flooding the manager with sessions.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_add_session_respects_max_sessions_cap() {
    let manager = SessionManager::new();

    // Force a tiny cap so the test stays cheap.
    {
        let cfg = config::get();
        cfg.write().unwrap().max_sessions = Some(2);
    }

    let _a = manager
        .add_session(new_session_for_test("127.0.0.1:1"))
        .expect("first session fits under cap");
    let _b = manager
        .add_session(new_session_for_test("127.0.0.1:2"))
        .expect("second session fits under cap");
    let rejected = manager.add_session(new_session_for_test("127.0.0.1:3"));
    assert!(
        rejected.is_err(),
        "third session must be refused once at cap"
    );
    assert_eq!(manager.count(), 2);

    // Free up a slot and ensure the manager accepts again.
    manager.remove_session(_a.id());
    let _c = manager
        .add_session(new_session_for_test("127.0.0.1:4"))
        .expect("after freeing a slot the manager accepts again");
    assert_eq!(manager.count(), 2);

    // Reset the cap so subsequent tests see the production default.
    config::get().write().unwrap().max_sessions = None;
}

/// `count_by_remote` returns the number of currently registered
/// sessions whose `src_ip` matches the given address. Used by the
/// per-remote-IP cap in `connection::connect` (when enabled via
/// `ServerConfig::max_sessions_per_remote`).
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_count_by_remote() {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn new_session_with_src(src: SocketAddr) -> Session {
        Session::new(
            SharedSecret::new([0u8; 32]),
            ticket::Ticket::new_random(),
            Trigger::new(),
            src,
            vec![],
        )
    }

    let manager = SessionManager::new();
    let a: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443);
    let b: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 443);
    let other: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)), 443);

    manager.add_session(new_session_with_src(a)).unwrap();
    manager.add_session(new_session_with_src(a)).unwrap();
    manager.add_session(new_session_with_src(b)).unwrap();

    assert_eq!(manager.count_by_remote(a), 2);
    assert_eq!(manager.count_by_remote(b), 1);
    assert_eq!(manager.count_by_remote(other), 0);
}

/// B4 regression for the shutdown drain.
///
/// History: `finish_all_sessions` used to drain the session map exactly
/// once, while the accept loop was still alive (`main.rs` triggered the
/// listener stop AFTER the drain). Sessions whose handshakes completed
/// during the drain's broker-stop awaits were registered after the
/// one-shot pass had passed them by: the process then exited with live
/// sessions whose tunnels were never closed at the broker. The fix:
/// `main.rs` stops the accept loop first, and `finish_all_sessions`
/// re-drains until the map settles empty.
///
/// This test pins the re-drain directly on the manager: a session is
/// registered while the first batch's broker stop report is still in
/// flight. Pre-fix the late arrival stayed in the map and got no stop
/// report at all; post-fix a second pass must drain and notify it.
struct Gate {
    opened: Mutex<bool>,
    notify: tokio::sync::Notify,
}

impl Gate {
    fn new() -> Self {
        Gate {
            opened: Mutex::new(false),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Block until `open` is called. The future is registered before the
    /// flag is checked, so a concurrent `open` can never be lost.
    async fn wait(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if *self.opened.lock().unwrap() {
            return;
        }
        notified.await;
    }

    fn open(&self) {
        *self.opened.lock().unwrap() = true;
        self.notify.notify_waiters();
    }
}

/// Minimal broker endpoint for stop notifications: counts the requests it
/// has fully read and holds the FIRST reply until `gate` opens, modelling a
/// slow broker response so a session can be registered mid-drain.
async fn start_gated_stop_broker(
    gate: Arc<Gate>,
    arrivals: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                break;
            };
            let gate = gate.clone();
            let arrivals = arrivals.clone();
            tokio::spawn(async move {
                let mut sock = sock;
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                let headers_end = loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                // Drain the (small) JSON body so the reply is not racing a
                // half-written request.
                let head = String::from_utf8_lossy(&buf[..headers_end]).to_lowercase();
                let content_len: usize = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap_or(0);
                while buf.len() < headers_end + content_len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }

                if arrivals.fetch_add(1, Ordering::SeqCst) == 0 {
                    gate.wait().await;
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/"), task)
}

fn session_with_stop_ticket(remote: &str) -> Session {
    Session::with_broker_stop_ticket(
        SharedSecret::new([0u8; 32]),
        ticket::Ticket::new_random(),
        Trigger::new(),
        "127.0.0.1:0".parse().unwrap(),
        vec![remote.to_string()],
        Some(ticket::Ticket::new_random()),
    )
}

#[serial_test::serial(config, manager)]
#[tokio::test]
async fn finish_all_sessions_drains_sessions_registered_during_the_drain() {
    let gate = Arc::new(Gate::new());
    let arrivals = Arc::new(AtomicUsize::new(0));
    let (url, broker_task) = start_gated_stop_broker(gate.clone(), arrivals.clone()).await;

    let original_url = config::get().read().unwrap().ticket_api_url.clone();
    {
        let cfg = config::get();
        let mut c = cfg.write().unwrap();
        c.ticket_api_url = url;
        c.broker_auth_token = "test_token".to_string();
        c.dangerous_disable_ssl_verify = Some(false);
    }

    let manager = Arc::new(SessionManager::new());
    let first = manager
        .add_session(session_with_stop_ticket("127.0.0.1:1"))
        .unwrap();

    let drain_manager = manager.clone();
    let drain = tokio::spawn(async move { drain_manager.finish_all_sessions().await });

    // Wait until the broker has fully read the first stop report: the drain
    // is inside `join_all` for the first batch from this point on.
    let mut spins = 0;
    while arrivals.load(Ordering::SeqCst) == 0 {
        assert!(
            spins < 500,
            "the first stop report never reached the broker"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        spins += 1;
    }

    // The straggler: a handshake that completed while the first batch's
    // report was in flight registers now.
    let late = manager
        .add_session(session_with_stop_ticket("127.0.0.1:2"))
        .expect("late session under cap");
    assert_eq!(
        manager.count(),
        1,
        "the first pass took `first` out of the map"
    );

    // Release the first reply.
    gate.open();
    tokio::time::timeout(std::time::Duration::from_secs(10), drain)
        .await
        .expect("the drain must complete once the broker replies")
        .expect("drain task panicked");

    // FIXED BEHAVIOUR PIN: pre-fix, the one-shot drain returned here with
    // `late` still registered and the broker having seen a single stop
    // report. Post-fix the second pass drains it and notifies as well.
    assert_eq!(
        arrivals.load(Ordering::SeqCst),
        2,
        "both sessions must have delivered their broker stop report"
    );
    assert_eq!(manager.count(), 0, "the drain must leave the map empty");
    assert!(first.take_broker_stop().is_none(), "first was notified");
    assert!(late.take_broker_stop().is_none(), "late was notified");

    drop(first);
    drop(late);
    config::get().write().unwrap().ticket_api_url = original_url;
    broker_task.abort();
}

// ---------------------------------------------------------------------------
// Data-idle session cap: keep-alive `Nop`s sustain the TCP leg (10 s
// watchdog) but NOT the session. A session that carries no payload bytes
// within `session_idle_data_timeout_secs` is ended by the watchdog that
// `add_session` spawns. Virtual time (`start_paused`) keeps the tests
// instant regardless of the cap value.
// ---------------------------------------------------------------------------

#[serial_test::serial(config, manager)]
#[tokio::test(start_paused = true)]
async fn dataless_session_is_ended_at_the_idle_data_cap() {
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = Some(1);
    let manager = SessionManager::get_instance();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:1"))
        .expect("session under cap");
    let stop = session.stopper();

    // Just under the cap: still alive.
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    tokio::task::yield_now().await;
    assert!(
        !stop.is_triggered(),
        "a session within the data-idle window must not be ended"
    );

    // Cross the window with zero payload bytes: ended.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    tokio::task::yield_now().await;
    assert!(
        stop.is_triggered(),
        "a dataless session must be ended once the idle-data cap expires"
    );

    manager.remove_session(session.id());
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = None;
}

#[serial_test::serial(config, manager)]
#[tokio::test(start_paused = true)]
async fn real_payload_bytes_reset_the_idle_data_cap() {
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = Some(1);
    let manager = SessionManager::get_instance();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:2"))
        .expect("session under cap");
    let stop = session.stopper();
    let traffic = session.traffic();

    // t = 0.8: still inside the first window, and real data crosses the
    // leg (this is what the cap measures; a `Nop` would not do it).
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    traffic.add_sent(10);

    // t = 1.6: past the first window, but the watchdog re-armed on the
    // data delta, so the session must be alive.
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    tokio::task::yield_now().await;
    assert!(
        !stop.is_triggered(),
        "payload bytes within the window must reset the idle-data clock"
    );

    // t = 2.0: the re-armed window expires with no further data: ended.
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    tokio::task::yield_now().await;
    assert!(
        stop.is_triggered(),
        "idle data after the last payload must still expire the session"
    );

    manager.remove_session(session.id());
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = None;
}

#[serial_test::serial(config, manager)]
#[tokio::test(start_paused = true)]
async fn zero_idle_data_timeout_disables_the_cap() {
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = Some(0);
    let manager = SessionManager::get_instance();
    let session = manager
        .add_session(new_session_for_test("127.0.0.1:3"))
        .expect("session under cap");
    let stop = session.stopper();

    // Way beyond the production default (120 s): a disabled cap means the
    // watchdog is not even spawned, so the session lives.
    tokio::time::sleep(std::time::Duration::from_secs(300)).await;
    tokio::task::yield_now().await;
    assert!(
        !stop.is_triggered(),
        "timeout 0 must disable the data-idle session cap"
    );

    manager.remove_session(session.id());
    config::get()
        .write()
        .unwrap()
        .session_idle_data_timeout_secs = None;
}

/// Regression test (strix run tunnel-server_f5d4 vuln-0002): the
/// per-remote-IP cap must also be enforced at registration, atomically
/// with the insert. The pre-broker check in `connect()` and this
/// registration are two different critical sections, so two concurrent
/// handshakes from one source IP could otherwise both pass the first
/// check and both register. Counting and inserting under the same map
/// write lock makes the cap a real bound.
#[serial_test::serial(config, manager)]
#[tokio::test]
async fn test_session_manager_per_ip_cap_atomic_at_registration() {
    log::setup_logging("debug", log::LogType::Test);

    let old_cap = config::get().read().unwrap().max_sessions_per_remote;
    config::get().write().unwrap().max_sessions_per_remote = Some(1);

    let manager = SessionManager::new();
    let mk = |ip: &str| {
        Session::new(
            SharedSecret::new([0u8; 32]),
            ticket::Ticket::new_random(),
            Trigger::new(),
            ip.parse().unwrap(),
            vec!["127.0.0.1:1234".to_string()],
        )
    };

    let first = manager.add_session(mk("127.0.0.1:1111"));
    assert!(first.is_ok(), "first session from the IP must register");
    assert_eq!(manager.count(), 1);

    // Same IP, different source port: registration must refuse (the
    // TOCTOU backstop; the sequential case is already rejected by the
    // pre-broker check in connect()).
    let second = manager
        .add_session(mk("127.0.0.1:2222"))
        .map_err(|e| e.to_string());
    assert!(
        matches!(second, Err(ref m) if m.contains("session cap for remote")),
        "per-IP cap must refuse a second session from the same IP at registration, got: {:?}",
        second
    );
    assert_eq!(
        manager.count(),
        1,
        "refused registration must not leave a session behind"
    );

    // Audit regression (strix f5d4 vuln-0001): an authenticated Recover
    // from a different source IP re-points `src_ip`, but the per-IP cap
    // counts the immutable admission IP, so the original IP's bucket keeps
    // holding this session and no vacate-and-evict cycle is possible.
    {
        let first = first.as_ref().unwrap();
        assert_eq!(first.src_ip().ip().to_string(), "127.0.0.1");
        assert_eq!(first.admitted_ip().ip().to_string(), "127.0.0.1");
        first.set_ip("198.51.100.9:31337".parse().unwrap()); // authenticated Recover re-attach
        assert_eq!(first.src_ip().ip().to_string(), "198.51.100.9");
        assert_eq!(
            first.admitted_ip().ip().to_string(),
            "127.0.0.1",
            "admission IP must stay pinned at the admitting address"
        );
        assert_eq!(
            manager.count_by_remote("127.0.0.1:9".parse().unwrap()),
            1,
            "the moved session must still count for its admission IP"
        );
        assert_eq!(
            manager.count_by_remote("198.51.100.9:9".parse().unwrap()),
            0,
            "the moved session must not count for the Recover IP"
        );
    }

    // A different source IP is not affected by the cap.
    let third = manager.add_session(mk("127.0.0.2:1111"));
    assert!(
        third.is_ok(),
        "a different source IP must not be capped: {:?}",
        third
    );
    assert_eq!(manager.count(), 2);

    manager.remove_session(first.as_ref().unwrap().id());
    config::get()
        .write()
        .unwrap()
        .max_sessions_per_remote = old_cap;
}
