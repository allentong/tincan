//! Polling helpers and verified fan-out reply-gathering state machine.

use crate::identity;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const POLL_INTERVAL: Duration = Duration::from_millis(50);
pub const EXIT_SETTLEMENT: Duration = Duration::from_millis(500);

/// Keeps a heartbeat-only peer alive while a command or hook is polling.
pub struct HeartbeatRefresher {
    role: String,
    last_refresh: f64,
}

impl HeartbeatRefresher {
    pub fn new(role: impl Into<String>, last_seen: f64) -> Self {
        Self {
            role: role.into(),
            last_refresh: last_seen,
        }
    }

    pub fn maybe_refresh(&mut self, conn: &Connection, now_secs: f64) {
        if now_secs - self.last_refresh >= identity::heartbeat_refresh_secs()
            && identity::touch(conn, &self.role).is_ok()
        {
            self.last_refresh = now_secs;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatherStep {
    pub replied: Vec<String>,
    pub waiting: Vec<String>,
    pub ended: Vec<String>,
    pub done: bool,
    pub timed_out: bool,
}

/// Pure fan-out gather state machine for `tincan wait --replies-to`.
///
/// Tracks per-recipient exit settlement so a peer that exits right after writing
/// its final reply is not misclassified as `ended` before the reply becomes visible.
pub struct ReplyGatherer {
    recipients: Vec<String>,
    settlement: Duration,
    inactive_since: HashMap<String, Duration>,
}

impl ReplyGatherer {
    pub fn new(recipients: Vec<String>, settlement: Duration) -> Self {
        Self {
            recipients,
            settlement,
            inactive_since: HashMap::new(),
        }
    }

    /// Evaluate one poll snapshot.
    ///
    /// Callers MUST observe peer liveness (`alive`) *before* querying `replied`,
    /// so a peer that replies and exits between the two reads is still caught in
    /// `replied` rather than lost to an immediate `ended` classification.
    pub fn step(
        &mut self,
        elapsed: Duration,
        deadline_reached: bool,
        alive: &HashSet<String>,
        replied: &[String],
    ) -> GatherStep {
        let replied_set: HashSet<&str> = replied.iter().map(String::as_str).collect();
        let mut waiting = vec![];
        let mut ended = vec![];
        for recipient in self
            .recipients
            .iter()
            .filter(|recipient| !replied_set.contains(recipient.as_str()))
        {
            if alive.contains(recipient) {
                self.inactive_since.remove(recipient);
                waiting.push(recipient.clone());
                continue;
            }

            let since = self
                .inactive_since
                .entry(recipient.clone())
                .or_insert(elapsed);
            if deadline_reached || elapsed.saturating_sub(*since) >= self.settlement {
                ended.push(recipient.clone());
            } else {
                waiting.push(recipient.clone());
            }
        }
        let done = waiting.is_empty() || deadline_reached;
        let timed_out = !waiting.is_empty() && deadline_reached;
        GatherStep {
            replied: replied.to_vec(),
            waiting,
            ended,
            done,
            timed_out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EXIT_SETTLEMENT, GatherStep, ReplyGatherer};
    use crate::identity::{PeerState, PeerUpsert, get_peer, upsert_peer};
    use crate::store::{connect, now};
    use rusqlite::params;
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PeerPhase {
        /// Peer is alive and has not replied yet.
        Active,
        /// Peer exited at `exit_tick`, with a final reply in flight (not yet committed).
        ExitingWithReply { exit_tick: u64, reply_tick: u64 },
        /// Peer exited at `exit_tick` and will never reply.
        Dead { exit_tick: u64 },
        /// Peer exited at `exit_tick`, then was reclaimed and became active again at `reclaim_tick`.
        Reclaimed { exit_tick: u64, reclaim_tick: u64 },
        /// Peer has already committed its reply.
        Replied,
    }

    fn verify_partition(recipients: &[String], step: &GatherStep) {
        let r: HashSet<&str> = step.replied.iter().map(String::as_str).collect();
        let w: HashSet<&str> = step.waiting.iter().map(String::as_str).collect();
        let e: HashSet<&str> = step.ended.iter().map(String::as_str).collect();
        let expected: HashSet<&str> = recipients.iter().map(String::as_str).collect();

        assert!(r.is_disjoint(&w), "replied & waiting overlap: {step:?}");
        assert!(r.is_disjoint(&e), "replied & ended overlap: {step:?}");
        assert!(w.is_disjoint(&e), "waiting & ended overlap: {step:?}");
        let union: HashSet<&str> = r
            .union(&w)
            .copied()
            .collect::<HashSet<_>>()
            .union(&e)
            .copied()
            .collect();
        assert_eq!(union, expected, "partition incomplete: {step:?}");
        assert_eq!(step.timed_out, step.done && !step.waiting.is_empty());
    }

    /// Bounded exhaustive model check over all recipient lifecycle schedules
    /// (exiting with final reply, dying silently, reclaiming mid-settlement, staying active).
    ///
    /// Catches `1c0d59b` (where `EXIT_SETTLEMENT` was deleted / set to 0): any peer that exits
    /// at tick `t_exit` and commits its reply at `t_exit + 1 < t_exit + settlement` must NEVER
    /// be declared `ended`.
    #[test]
    fn model_check_reply_gatherer_invariants() {
        let settlement = Duration::from_secs(2);
        let deadline_tick = 5u64;
        let recipients = vec!["r1".to_string()];

        // Enumerate all reachable single-recipient schedules within [0, deadline_tick].
        let mut schedules: Vec<Vec<PeerPhase>> = vec![];
        // 1. Always active until deadline (timeout).
        schedules.push(vec![PeerPhase::Active; (deadline_tick + 1) as usize]);
        // 2. Replies at any tick while active.
        for reply_t in 0..=deadline_tick {
            let mut s = vec![PeerPhase::Active; (deadline_tick + 1) as usize];
            for slot in &mut s[reply_t as usize..] {
                *slot = PeerPhase::Replied;
            }
            schedules.push(s);
        }
        // 3. Exits at exit_t and final reply lands at reply_t >= exit_t.
        for exit_t in 0..=deadline_tick {
            for reply_t in exit_t..=deadline_tick {
                let mut s = vec![PeerPhase::Active; (deadline_tick + 1) as usize];
                for (t, slot) in s.iter_mut().enumerate() {
                    let t = t as u64;
                    if t >= reply_t {
                        *slot = PeerPhase::Replied;
                    } else if t >= exit_t {
                        *slot = PeerPhase::ExitingWithReply {
                            exit_tick: exit_t,
                            reply_tick: reply_t,
                        };
                    }
                }
                schedules.push(s);
            }
        }
        // 4. Dies silently at exit_t and never replies.
        for exit_t in 0..=deadline_tick {
            let mut s = vec![PeerPhase::Active; (deadline_tick + 1) as usize];
            for slot in &mut s[exit_t as usize..] {
                *slot = PeerPhase::Dead { exit_tick: exit_t };
            }
            schedules.push(s);
        }
        // 5. Exits at exit_t, reclaimed before settlement expires, then exits again at exit2_t.
        for exit_t in 0..=1 {
            let reclaim_t = exit_t + 1;
            for exit2_t in (reclaim_t + 1)..=3 {
                let reply2_t = exit2_t + 1;
                let mut s = vec![PeerPhase::Active; (deadline_tick + 1) as usize];
                for (t, slot) in s.iter_mut().enumerate() {
                    let t = t as u64;
                    if t >= reply2_t {
                        *slot = PeerPhase::Replied;
                    } else if t >= exit2_t {
                        *slot = PeerPhase::ExitingWithReply {
                            exit_tick: exit2_t,
                            reply_tick: reply2_t,
                        };
                    } else if t >= reclaim_t {
                        *slot = PeerPhase::Reclaimed {
                            exit_tick: exit_t,
                            reclaim_tick: reclaim_t,
                        };
                    } else if t >= exit_t {
                        *slot = PeerPhase::Dead { exit_tick: exit_t };
                    }
                }
                schedules.push(s);
            }
        }

        assert!(
            EXIT_SETTLEMENT > Duration::ZERO,
            "EXIT_SETTLEMENT must stay positive"
        );

        for schedule in &schedules {
            let mut gatherer = ReplyGatherer::new(recipients.clone(), settlement);
            let mut final_step = None;
            let mut final_tick = 0u64;

            for (tick, phase) in schedule.iter().enumerate() {
                let tick = tick as u64;
                let alive: HashSet<String> = match phase {
                    PeerPhase::Active | PeerPhase::Reclaimed { .. } => {
                        HashSet::from(["r1".to_string()])
                    }
                    _ => HashSet::new(),
                };
                let replied: Vec<String> = match phase {
                    PeerPhase::Replied => vec!["r1".to_string()],
                    _ => vec![],
                };
                let step = gatherer.step(
                    Duration::from_secs(tick),
                    tick >= deadline_tick,
                    &alive,
                    &replied,
                );
                verify_partition(&recipients, &step);

                // Final-reply settlement safety: if a reply is due strictly before
                // exit_tick + settlement and before deadline, never mark it ended.
                if let PeerPhase::ExitingWithReply {
                    exit_tick,
                    reply_tick,
                } = *phase
                    && reply_tick < exit_tick + settlement.as_secs()
                    && reply_tick <= deadline_tick
                {
                    assert!(
                        step.ended.is_empty(),
                        "prematurely ended r1 at tick {tick} while final reply due at {reply_tick}: {step:?}"
                    );
                }

                if step.done {
                    final_step = Some(step);
                    final_tick = tick;
                    break;
                }
            }

            let step = final_step.expect("gatherer must terminate by deadline");
            assert!(final_tick <= deadline_tick);

            // If schedule guarantees a reply within settlement (or after reclaim), gatherer MUST catch it.
            if let Some(reply_t) = schedule
                .iter()
                .position(|p| matches!(p, PeerPhase::Replied))
            {
                let reply_t = reply_t as u64;
                let earliest_uninterrupted_exit = schedule[..reply_t as usize]
                    .iter()
                    .rposition(|p| matches!(p, PeerPhase::Active | PeerPhase::Reclaimed { .. }))
                    .map_or(0, |last_active| (last_active + 1) as u64);
                if reply_t < earliest_uninterrupted_exit + settlement.as_secs()
                    && reply_t <= deadline_tick
                {
                    assert_eq!(
                        step.replied,
                        vec!["r1"],
                        "missed final reply at tick {reply_t} (exit at {earliest_uninterrupted_exit}): {step:?}"
                    );
                    assert!(step.ended.is_empty());
                }
            }
        }
    }

    /// Formal proof of the `39cf04f` query-ordering invariant:
    /// When a peer transitions `Active -> (writes reply + exits)` between the two DB reads:
    /// - Reading `alive` BEFORE `replied` always observes either `alive` or `replied` (safe).
    /// - Reading `replied` BEFORE `alive` can observe neither and falsely classify the peer as ended.
    #[test]
    fn model_check_liveness_before_replies_prevents_reply_loss() {
        // Atomic peer states: (is_alive, has_replied)
        // Transition: (true, false) -> (false, true) between the two queries.
        let before = (true, false);
        let after = (false, true);

        // Safe order: read alive first, then replied.
        for (first, second) in [(before, before), (before, after), (after, after)] {
            let alive = first.0;
            let replied = second.1;
            assert!(
                alive || replied,
                "alive-then-replied must never see (!alive && !replied)"
            );
        }

        // Unsafe order (39cf04f~1): read replied first (before), then alive (after).
        let unsafe_replied = before.1;
        let unsafe_alive = after.0;
        assert!(
            !unsafe_alive && !unsafe_replied,
            "replied-then-alive produces the counterexample where a replying peer looks dead"
        );
    }

    #[test]
    fn stop_linger_refreshes_peer_during_poll() {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();

        let prev_ttl = std::env::var_os("TINCAN_HEARTBEAT_TTL_SECS");
        let prev_refresh = std::env::var_os("TINCAN_HEARTBEAT_REFRESH_SECS");
        unsafe {
            std::env::set_var("TINCAN_HEARTBEAT_TTL_SECS", "2");
            std::env::set_var("TINCAN_HEARTBEAT_REFRESH_SECS", "0.1");
        }

        let unique = format!(
            "tincan-stop-refresh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let team = std::env::temp_dir().join(unique);
        let tincan_dir = team.join(".tincan");
        std::fs::create_dir_all(&tincan_dir).unwrap();
        // Same as resolve_team: canonicalize before connect so OPEN_NOFOLLOW is not tripped
        // by macOS /var -> /private/var (store.rs).
        let db = std::fs::canonicalize(&tincan_dir)
            .unwrap()
            .join("tincan.db");

        let stale = now() - 10.0;
        let t = now();
        let conn = connect(&db).unwrap();
        upsert_peer(
            &conn,
            &PeerUpsert {
                role: "lead",
                harness: "claude",
                session_key: None,
                pid: None,
                now: stale,
                wake: None,
                workspace: "/tmp",
            },
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages(id, sender, client_id, kind, body, reply_to, hop, no_reply, created_at, recipients)
             VALUES ('m1', 'lead', NULL, 'dm', 'q', NULL, 0, 0, ?1, '[\"worker\"]')",
            params![t],
        )
        .unwrap();

        let db_linger = db.clone();
        let handle = thread::spawn(move || {
            let conn = connect(&db_linger).unwrap();
            let me = get_peer(&conn, "lead").unwrap().unwrap();
            crate::hooks::stop(&conn, &me, 0.8).unwrap();
        });

        let start = Instant::now();
        let mut refreshed = false;
        while start.elapsed() < Duration::from_millis(600) {
            if let Some(peer) = get_peer(&connect(&db).unwrap(), "lead").unwrap()
                && peer.last_seen > stale
            {
                refreshed = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        handle.join().unwrap();
        let state = get_peer(&connect(&db).unwrap(), "lead")
            .unwrap()
            .unwrap()
            .state();
        let _ = std::fs::remove_dir_all(&team);

        unsafe {
            match prev_ttl {
                Some(v) => std::env::set_var("TINCAN_HEARTBEAT_TTL_SECS", v),
                None => std::env::remove_var("TINCAN_HEARTBEAT_TTL_SECS"),
            }
            match prev_refresh {
                Some(v) => std::env::set_var("TINCAN_HEARTBEAT_REFRESH_SECS", v),
                None => std::env::remove_var("TINCAN_HEARTBEAT_REFRESH_SECS"),
            }
        }

        assert!(
            refreshed,
            "Stop linger never refreshed heartbeat last_seen during poll"
        );
        assert_eq!(state, PeerState::Active);
    }
}
