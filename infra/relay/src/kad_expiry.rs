//! Expiry for the relay's Kademlia routing entries (0.7.x, TL follow-up).
//!
//! Kademlia's routing table has no TTL: a client that left stays in it, every
//! new client learns it from closer-peers answers, and its circuit requests to
//! that peer come back as NoReservation denials (the denial climb measured on
//! test relay a). This tracker marks a peer stale once it has neither a
//! connection to us nor a reservation, and hands it back for
//! `kademlia.remove_peer` after the TTL. Peers we only learned from other
//! nodes (never connected here) are stale from the moment they enter the
//! table. PEER_RELAYS peers are exempt: the relays share one DHT, and they
//! are the only bootstrap peers the relay is configured with (it bootstraps
//! its own table from them). The caller logs only how many entries it
//! removed, at debug level: never peer IDs or addresses.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use libp2p::PeerId;

/// Default time a peer with no connection and no reservation keeps its
/// routing entry: rides out reconnects and network blips (the swarm's idle
/// timeout is 60 s), far short of "forever".
pub const DEFAULT_TTL: Duration = Duration::from_secs(600);
/// RELAY_KAD_STALE_SECS bounds.
pub const MIN_TTL_SECS: u64 = 60;
pub const MAX_TTL_SECS: u64 = 86_400;
/// How often expired entries are removed.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
struct State {
    connected: bool,
    reserved: bool,
    /// When the peer last lost both its connection and its reservation.
    stale_since: Option<Instant>,
}

pub struct KadExpiry {
    ttl: Duration,
    exempt: HashSet<PeerId>,
    peers: HashMap<PeerId, State>,
}

impl KadExpiry {
    pub fn new(ttl: Duration, exempt: impl IntoIterator<Item = PeerId>) -> Self {
        Self { ttl, exempt: exempt.into_iter().collect(), peers: HashMap::new() }
    }

    fn update(&mut self, peer: PeerId, now: Instant, f: impl FnOnce(&mut State)) {
        if self.exempt.contains(&peer) {
            return;
        }
        let s = self.peers.entry(peer).or_default();
        f(s);
        s.stale_since = if s.connected || s.reserved { None } else { s.stale_since.or(Some(now)) };
    }

    /// The peer's first connection came up.
    pub fn connected(&mut self, peer: PeerId, now: Instant) {
        self.update(peer, now, |s| s.connected = true);
    }

    /// The peer's last connection closed (the relay drops its reservation
    /// with it).
    pub fn disconnected(&mut self, peer: PeerId, now: Instant) {
        self.update(peer, now, |s| {
            s.connected = false;
            s.reserved = false;
        });
    }

    pub fn reserved(&mut self, peer: PeerId, now: Instant) {
        self.update(peer, now, |s| s.reserved = true);
    }

    pub fn reservation_ended(&mut self, peer: PeerId, now: Instant) {
        self.update(peer, now, |s| s.reserved = false);
    }

    /// The peer entered (or changed in) the routing table. A peer we don't
    /// track yet and aren't connected to was learned from another node: its
    /// TTL starts now.
    pub fn routing_updated(&mut self, peer: PeerId, is_connected: bool, now: Instant) {
        self.update(peer, now, |s| s.connected |= is_connected);
    }

    /// Peers stale for at least the TTL, forgotten here; the caller removes
    /// their routing entries.
    pub fn expired(&mut self, now: Instant) -> Vec<PeerId> {
        let ttl = self.ttl;
        let gone: Vec<PeerId> = self
            .peers
            .iter()
            .filter(|(_, s)| s.stale_since.is_some_and(|t| now.duration_since(t) >= ttl))
            .map(|(p, _)| *p)
            .collect();
        for p in &gone {
            self.peers.remove(p);
        }
        gone
    }

    /// Tracked peers (for the stats line).
    pub fn len(&self) -> usize {
        self.peers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(600);

    #[test]
    fn a_peer_without_a_reservation_is_dropped_after_the_ttl_and_a_reserved_one_stays() {
        let t0 = Instant::now();
        let mut k = KadExpiry::new(TTL, []);
        let gone = PeerId::random();
        let reserved = PeerId::random();
        let connected = PeerId::random();
        k.connected(gone, t0);
        k.connected(reserved, t0);
        k.reserved(reserved, t0);
        k.connected(connected, t0);
        k.disconnected(gone, t0 + Duration::from_secs(5));

        // Before the TTL: nothing goes.
        assert!(k.expired(t0 + Duration::from_secs(5) + TTL - Duration::from_secs(1)).is_empty());
        // After it: only the peer with no connection and no reservation.
        assert_eq!(k.expired(t0 + Duration::from_secs(5) + TTL), vec![gone]);
        assert!(k.expired(t0 + 10 * TTL).is_empty(), "a live reservation and a connection keep their entries");
        assert_eq!(k.len(), 2);
    }

    #[test]
    fn a_reservation_that_ended_starts_the_ttl() {
        let t0 = Instant::now();
        let mut k = KadExpiry::new(TTL, []);
        let p = PeerId::random();
        k.reserved(p, t0);
        assert!(k.expired(t0 + 2 * TTL).is_empty());
        k.reservation_ended(p, t0 + 2 * TTL);
        assert!(k.expired(t0 + 3 * TTL - Duration::from_secs(1)).is_empty());
        assert_eq!(k.expired(t0 + 3 * TTL), vec![p]);
    }

    #[test]
    fn a_reconnect_within_the_ttl_cancels_the_expiry() {
        let t0 = Instant::now();
        let mut k = KadExpiry::new(TTL, []);
        let p = PeerId::random();
        k.connected(p, t0);
        k.disconnected(p, t0);
        k.connected(p, t0 + TTL / 2);
        assert!(k.expired(t0 + 5 * TTL).is_empty());
        // The next disconnect starts a fresh TTL.
        k.disconnected(p, t0 + 5 * TTL);
        assert!(k.expired(t0 + 6 * TTL - Duration::from_secs(1)).is_empty());
        assert_eq!(k.expired(t0 + 6 * TTL), vec![p]);
    }

    #[test]
    fn a_peer_learned_from_another_node_expires_and_peer_relays_never_do() {
        let t0 = Instant::now();
        let relay = PeerId::random();
        let mut k = KadExpiry::new(TTL, [relay]);
        let learned = PeerId::random();
        k.routing_updated(learned, false, t0);
        k.routing_updated(relay, false, t0);
        k.disconnected(relay, t0);
        // A later routing update doesn't restart a running TTL.
        k.routing_updated(learned, false, t0 + TTL / 2);
        assert_eq!(k.expired(t0 + TTL), vec![learned]);
        assert!(k.expired(t0 + 100 * TTL).is_empty());
        assert_eq!(k.len(), 0);
    }
}
