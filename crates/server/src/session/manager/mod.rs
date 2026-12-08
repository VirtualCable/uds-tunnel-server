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

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::Result;
use shared::log;
use shared::protocol::{PayloadWithChannelReceiver, PayloadWithChannelSender};

use crate::broker::BrokerApi;
use crate::config;
use crate::session::SessionRecoveryBuffer;

use super::{Session, SessionId};

mod consts;

pub static SESSION_MANAGER: OnceLock<SessionManager> = OnceLock::new();

pub struct SessionManager {
    sessions: RwLock<HashMap<SessionId, Arc<Session>>>,
    /// External (equiv) session id -> owning internal session id.
    ///
    /// The Recover handshake resolves the session by the *client-supplied*
    /// equiv id before the peer is authenticated. A scan over `sessions`
    /// (the previous implementation) made every such handshake cost
    /// O(active sessions) under the global map lock; measured locally,
    /// ~0.75 ms of locked CPU per handshake at the default 8192-session
    /// cap — an affordable pre-auth CPU amplifier for a ticket holder.
    /// This keyed index turns the pre-auth lookup into a hash get. Every
    /// equiv-id mutation (create / remove / session teardown) maintains
    /// the index under the same discipline: entries exist only while the
    /// owning session is registered and still holds that equiv id.
    equiv_index: RwLock<HashMap<SessionId, SessionId>>,
}

impl fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("SessionManager")
            .field("sessions_count", &sessions.len())
            .finish()
    }
}

impl SessionManager {
    // New is private, use get_session_manager instead
    fn new() -> Self {
        SessionManager {
            sessions: RwLock::new(HashMap::new()),
            equiv_index: RwLock::new(HashMap::new()),
        }
    }

    /// Register a freshly built session.
    ///
    /// Rejects the insertion when the manager is already holding
    /// `config::ServerConfig::max_sessions()` entries (default 8192).
    /// Capping the active set bounds the per-session state (crypts,
    /// channels, buffers) even under session-flood conditions; the
    /// equiv-id lookup paths are keyed through `equiv_index`, so they
    /// do not depend on the active-set size at all.
    pub fn add_session(&self, session: Session) -> Result<Arc<Session>> {
        let max = config::get()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .max_sessions();
        let per_remote_cap = config::get()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .max_sessions_per_remote;
        let src_ip = session.src_ip();
        let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        if sessions.len() >= max {
            log::warn!(
                "Refusing new session: SessionManager at cap ({} of {})",
                sessions.len(),
                max
            );
            // Drop the local `Session` here so its Drop impl triggers
            // the proxy shutdown; the proxy's exit path will call
            // `remove_session(&self)` with an id that is not in the
            // map, which is a no-op under the `if let Some` guard.
            return Err(anyhow::anyhow!(
                "SessionManager at cap ({} sessions, max {})",
                sessions.len(),
                max
            ));
        }
        // Per-remote-IP cap, re-checked atomically with the insert: the
        // pre-broker check in `connect()` and this registration are two
        // different critical sections, so two concurrent handshakes from
        // one source IP could both pass the first check and both
        // register (TOCTOU — strix run tunnel-server_f5d4, vuln-0002).
        // Counting and inserting under the same map write lock makes the
        // cap a real bound. Rare path (the pre-broker check already
        // rejects the sequential case), so no stall here.
        if let Some(per_remote) = per_remote_cap {
            // Counted over the immutable admission IP: a later Recover
            // must not re-attribute a live session to a different IP
            // (audit 2026-12: strix f5d4 vuln-0001 — re-attribution
            // vacated the source-IP bucket and let one ticket evict other
            // holders of the same IP by recover-rebinding `src_ip`).
            let at_remote_cap = sessions
                .values()
                .filter(|s| s.admitted_ip().ip() == src_ip.ip())
                .count()
                >= per_remote;
            if at_remote_cap {
                log::warn!(
                    "Refusing new session from {}: per-remote-IP cap {} reached at registration",
                    src_ip.ip(),
                    per_remote
                );
                // Same Drop semantics as the global-cap refusal above:
                // the local `Session` is dropped, its proxy shuts down,
                // and its `remove_session` call is a no-op.
                return Err(anyhow::anyhow!(
                    "session cap for remote {} reached at registration",
                    src_ip.ip()
                ));
            }
        }
        let session = Arc::new(session);
        sessions.insert(session.id, session.clone());
        // Register any equiv id the session already carries (tests and
        // future call sites may set one before registration; production
        // mints it afterwards via `create_equiv_session`). This keeps the
        // invariant "an equiv id resolves exactly while its owning session
        // is registered and still holds it" true for every insertion path.
        if let Some(equiv) = session.current_equiv_id() {
            self.equiv_index
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(equiv, *session.id());
        }
        // If the session carries a UDP leg, publish its token in the
        // relay map so the shared UDP socket can demultiplex to it.
        // No-op when the relay is not running (e.g. tests, udp_enabled=false).
        if session.udp().is_some() {
            crate::udp::register_session(&session);
        }
        // Drop the map lock before spawning: the watchdog only needs the
        // session's own cheap handles (counters, stopper, id), never the
        // map.
        drop(sessions);
        Self::spawn_idle_data_watchdog(&session);
        Ok(session)
    }

    /// Data-idle cap: a session may hold its slot only while it carries
    /// real tunnel data. Keep-alive `Nop` frames refresh the launcher
    /// leg's 10 s watchdog (proving the TCP socket is alive) but never
    /// touch the traffic counters, so a pure-`Nop` zombie cannot sustain
    /// the session beyond `session_idle_data_timeout_secs` (default
    /// `DEFAULT_SESSION_IDLE_DATA_TIMEOUT_SECS`; `0` disables the cap).
    /// The clock is the session's shared `TrafficCounters`, so a
    /// `Recover` of a dataless launcher does not reset it — re-attaching
    /// a zombie keeps it a zombie. The window is pinned at registration
    /// time (config re-reads afterwards do not retarget live sessions).
    fn spawn_idle_data_watchdog(session: &Arc<Session>) {
        let window = match config::get()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .session_idle_data_timeout()
        {
            Some(window) => window,
            None => return, // cap disabled
        };
        // The watchdog is a spawned task; without a runtime there is
        // nothing to schedule it on (pure-sync unit use of the manager).
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let traffic = session.traffic();
        let stop = session.stopper();
        let id = *session.id();
        handle.spawn(async move {
            let mut last = traffic.total();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(window) => {}
                    // The session is ending for any other reason (clean
                    // close, cap-reject, shutdown): our job is done.
                    _ = stop.wait_async() => return,
                }
                let now = traffic.total();
                if now != last {
                    // Payload bytes crossed the leg within the window
                    // (TCP or UDP, either direction): earned another one.
                    last = now;
                    continue;
                }
                log::info!(
                    "Session {:?}: no data traffic within {:?}, ending it (keep-alive Nops alone cannot sustain a session)",
                    id,
                    window
                );
                // Same termination as any other session stop: the proxy
                // exits and removes the session from the map; the client
                // leg sees the drop.
                stop.trigger();
                return;
            }
        });
    }

    pub fn get_session(&self, id: &SessionId) -> Option<Arc<Session>> {
        let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        sessions.get(id).cloned()
    }

    pub fn remove_session(&self, id: &SessionId) {
        // Unlink under the lock, then work on the taken Arc after the
        // guard is released: if this call holds the last reference,
        // `Session::Drop` (stop trigger + broker notification) runs
        // without the global session map locked, so nothing the teardown
        // path touches can re-enter these manager methods under the lock.
        let session = {
            let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
            sessions.remove(id)
        };
        if let Some(session) = session {
            session.stop.trigger();
            // Drop the UDP leg from the relay token map, if any.
            if let Some(udp) = session.udp() {
                crate::udp::unregister_token(&udp.token);
            }
            // Retire the session's equiv-id index entry: the equiv id must
            // stop resolving the moment the session is gone (the session's
            // `current_equiv_id` dies with the Arc; the global index needs
            // this explicit cleanup).
            if let Some(equiv) = session.current_equiv_id() {
                let mut index = self.equiv_index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&equiv) == Some(id) {
                    index.remove(&equiv);
                }
            }
        }
    }

    pub async fn finish_all_sessions(&self) {
        // Drain repeatedly until a pass finds the map empty. The caller
        // closes the accept loop before invoking this (main triggers the
        // listener stop first), but connections already in flight can
        // reach `add_session` while this function awaits the broker stop
        // reports of the earlier batch. A session left in the map at the
        // end of shutdown gets no broker stop at all — the tunnel record
        // hangs until the broker's own validity window expires — so every
        // late arrival must be caught by a further pass. The rounds cap
        // only guards against a pathological endless supply; with the
        // accept loop closed, every in-flight `handle_connection` is
        // bounded by its own request/handshake timeouts, so the loop ends
        // after the stragglers drain.
        let mut round = 0usize;
        loop {
            round += 1;
            // Take the sessions out of the map but keep them alive until
            // the final stop reports are delivered: dropping the Arcs
            // earlier would stop the streams (and the traffic counters)
            // mid-drain, and the detached notifications spawned by
            // `Session::Drop` could be killed before the runtime shuts
            // down.
            let sessions: Vec<Arc<Session>> = {
                let mut sessions = self.sessions.write().unwrap_or_else(|e| e.into_inner());
                sessions.drain().map(|(_, session)| session).collect()
            };
            if sessions.is_empty() {
                break;
            }
            // The drained sessions' equiv entries go with them: explicit
            // index cleanup here, matching the discipline of every other
            // equiv mutator (the lazy cleanup in `get_equiv_session` is a
            // backstop, not the primary path).
            for session in &sessions {
                if let Some(equiv) = session.current_equiv_id() {
                    let mut index = self.equiv_index.write().unwrap_or_else(|e| e.into_inner());
                    if index.get(&equiv) == Some(session.id()) {
                        index.remove(&equiv);
                    }
                }
            }
            if round > 8 {
                // Should be unreachable; warn rather than loop forever.
                log::warn!(
                    "Shutdown drain still finding sessions after {} rounds ({} left)",
                    round,
                    sessions.len()
                );
                drop(sessions);
                break;
            }

            // Stop the streams first so the traffic counters freeze, then
            // snapshot them for the report (in-flight adds after this point
            // are at most one packet per leg, which is acceptable for
            // informational stats).
            for session in &sessions {
                session.stopper().trigger();
            }

            // Claim the one-shot broker notifications up front
            // (`take_broker_stop` is idempotent, so the `Session::Drop`
            // below will not re-send). Await the reports concurrently;
            // each has its own request timeout.
            let reports: Vec<_> = sessions
                .iter()
                .filter_map(|session| session.take_broker_stop())
                .map(|(notify, sent, recv)| {
                    tokio::spawn(async move {
                        if let Err(e) =
                            crate::broker::get().stop_connection(&notify, sent, recv).await
                        {
                            log::warn!(
                                "Broker stop notification failed on shutdown for notify ticket {:?}: {:?}",
                                notify.redacted(),
                                e
                            );
                        }
                    })
                })
                .collect();
            futures::future::join_all(reports).await;

            // Dropping the Arcs triggers each session's `Drop`, stopping
            // the proxy/streams just as `sessions.clear()` used to.
            drop(sessions);
        }
    }

    pub fn count(&self) -> usize {
        let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        sessions.len()
    }

    /// Effective cap from `ServerConfig::max_sessions()`. Convenience
    /// for tests and for the connection layer when logging rejections.
    pub fn max_sessions(&self) -> usize {
        config::get()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .max_sessions()
    }

    /// Number of currently registered sessions whose admission IP
    /// (`admitted_ip`, immutable) matches the given remote. O(N) — only
    /// call when a per-IP cap is
    /// configured, otherwise the global `add_session` cap already
    /// bounds the active set.
    /// Count sessions sharing the same source **IP** as `remote`.
    ///
    /// Keyed on the IP component only, never on the full `SocketAddr`:
    /// for direct (non-PROXY v2) connections every reconnect arrives from
    /// a fresh ephemeral source port, so comparing the port would make
    /// the counter read 0 forever and the cap would never trigger. With
    /// PROXY v2 the header already carries the real client address, so
    /// this also never lumps all frontend clients under the frontend's
    /// own address.
    pub fn count_by_remote(&self, remote: std::net::SocketAddr) -> usize {
        let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        sessions
            .values()
            .filter(|s| s.admitted_ip().ip() == remote.ip())
            .count()
    }

    pub async fn start_server(&self, id: &SessionId) -> Result<()> {
        if let Some(session) = self.get_session(id) {
            session.start_server().await?;
        }
        Ok(())
    }

    pub async fn stop_server(&self, id: &SessionId) {
        if let Some(session) = self.get_session(id) {
            log::debug!("Stopping session {:?} server side", id);
            session.stop_server().await;
        }
    }

    pub async fn fail_server(&self, id: &SessionId) {
        if let Some(session) = self.get_session(id) {
            log::debug!("Failing session {:?} server side", id);
            session.fail_server().await;
        }
    }

    pub async fn stop_client(&self, id: &SessionId, stream_channel_id: u16, generation: u64) {
        if let Some(session) = self.get_session(id) {
            log::debug!("Stopping session {:?} client side", id);
            session.stop_client(stream_channel_id, generation).await;
        }
    }

    /// Look up a session by its external (equiv) id. Only the equiv id
    /// that the client knows is accepted; the internal session id is
    /// never exposed and is not a valid key.
    pub fn get_equiv_session(&self, id: &SessionId) -> Option<Arc<Session>> {
        // O(1) index hit, then a keyed sessions lookup: no scan runs under
        // either lock. This path is reachable pre-authentication (Recover
        // handshake), so its cost must not scale with the session count.
        let session_id = {
            let index = self.equiv_index.read().unwrap_or_else(|e| e.into_inner());
            *index.get(id)?
        };
        let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
        let session = sessions.get(&session_id).cloned();
        // The invariant "index entry exists only while the session is
        // registered and still holds this equiv id" is maintained by every
        // mutator; the defensive check below (plus lazy cleanup) only fires
        // if some future change breaks it.
        match session {
            Some(session) if session.current_equiv_id().as_ref() == Some(id) => Some(session),
            other => {
                drop(sessions);
                if other.is_none() {
                    let mut index = self.equiv_index.write().unwrap_or_else(|e| e.into_inner());
                    if index.get(id) == Some(&session_id) {
                        index.remove(id);
                    }
                }
                None
            }
        }
    }

    /// Mint a new random equiv id for the given session, replacing any
    /// previous one. The old equiv id becomes unresolvable the moment
    /// the new one is installed.
    pub fn create_equiv_session(&self, to: &SessionId) -> Result<SessionId> {
        let from = SessionId::new_random();
        let session = self
            .get_session(to)
            .ok_or_else(|| anyhow::anyhow!("Session {:?} not found", to))?;
        // Retire the session's previous equiv entry (if any) before
        // installing the new one, so the index never holds stale keys.
        if let Some(previous) = session.current_equiv_id() {
            let mut index = self.equiv_index.write().unwrap_or_else(|e| e.into_inner());
            if index.get(&previous) == Some(to) {
                index.remove(&previous);
            }
        }
        self.equiv_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(from, *session.id());
        session.set_current_equiv_id(Some(from));
        log::debug!("Created equivalent session {:?} for {:?}", from, to);
        Ok(from)
    }

    /// Clear the equiv id of whichever session currently holds it, if
    /// any. Used by `recover::recover` to invalidate the inbound
    /// recover_session_id before minting a new one.
    pub fn remove_equiv_session(&self, from: &SessionId) {
        // Keyed removal: resolve the owner through the index, then clear
        // both the session slot and the index entry. No scan.
        let session_id = {
            let index = self.equiv_index.read().unwrap_or_else(|e| e.into_inner());
            index.get(from).copied()
        };
        if let Some(session_id) = session_id {
            let session = {
                let sessions = self.sessions.read().unwrap_or_else(|e| e.into_inner());
                sessions.get(&session_id).cloned()
            };
            if let Some(session) = session
                && session.current_equiv_id().as_ref() == Some(from)
            {
                log::debug!("Removing equivalent session {:?} from manager", from);
                session.set_current_equiv_id(None);
            }
            let mut index = self.equiv_index.write().unwrap_or_else(|e| e.into_inner());
            if index.get(from) == Some(&session_id) {
                index.remove(from);
            }
        }
    }

    pub fn get_recovery_buffer(&self, id: &SessionId) -> Result<SessionRecoveryBuffer> {
        if let Some(session) = self.get_session(id) {
            Ok(session.recovery_buffer())
        } else {
            Err(anyhow::anyhow!("Session not found for recovery buffer"))
        }
    }

    pub fn is_close_notified(&self, id: &SessionId) -> bool {
        if let Some(session) = self.get_session(id) {
            session.is_close_notified()
        } else {
            true // If no session, session is close
        }
    }

    pub fn close_notified(&self, id: &SessionId) {
        if let Some(session) = self.get_session(id) {
            session.close_notified();
        }
    }

    pub fn get_server_channels(
        &self,
        id: &SessionId,
    ) -> Result<(PayloadWithChannelSender, PayloadWithChannelReceiver)> {
        if let Some(session) = self.get_session(id) {
            Ok(session.get_server_channels())
        } else {
            Err(anyhow::anyhow!("Session not found"))
        }
    }

    pub fn get_proxy_channels(
        &self,
        id: &SessionId,
    ) -> Result<(PayloadWithChannelSender, PayloadWithChannelReceiver)> {
        if let Some(session) = self.get_session(id) {
            Ok(session.get_proxy_channels())
        } else {
            Err(anyhow::anyhow!("Session not found"))
        }
    }

    // Get the global session manager instance
    pub fn get_instance() -> &'static SessionManager {
        SESSION_MANAGER.get_or_init(SessionManager::new)
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
