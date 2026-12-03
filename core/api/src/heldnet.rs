//! The network port while the launch gate holds (always-required-update.md
//! §2.1; SL on #700: while `checking`, no dial, gossip, relay or signature).
//!
//! mvs-core opens the core on a [`HeldNetwork`] and starts the real node
//! only once the launch check releases it ([`crate::Core::wait_network_release`]),
//! then [`HeldNetwork::attach`]es it. Before that nothing exists to dial or
//! gossip: sends are dropped, fetches find nothing, and the settings the
//! core gives the network (unlock, servers to sync, invites to serve,
//! relay-only, member relay, port map, the startup reconcile, prunes) are
//! kept and handed to the node, in order, when it attaches. After that every
//! call goes straight through.
//!
//! A required update or `unverified` never attaches: the node never starts.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use records::{PublicKey, Record, RecordId, ServerId, SigningKey};
use zeroize::Zeroizing;

use crate::ports::{
    DeviceLinkAddr, DeviceLinkError, DeviceLinkInbound, Network, PreviousSecret, Reach, RelayPresence,
};

/// Prunes kept while held (B6-p, SL on #712). Past it, the rest are
/// dropped and [`HeldNetwork::attach`] says so: the caller re-prunes every
/// stub the core holds.
pub const MAX_HELD_PRUNES: usize = 4096;

/// What the core told the network while held, newest value each.
#[derive(Default)]
struct Kept {
    unlocked: Option<SigningKey>,
    notice_key: Option<SigningKey>,
    /// Open servers: the secret and the channels.
    servers: BTreeMap<ServerId, (Zeroizing<[u8; 32]>, BTreeSet<records::ChannelId>)>,
    previous: BTreeMap<ServerId, Vec<PreviousSecret>>,
    /// Invites to serve, by handle: the server, the publication, announce.
    invites: BTreeMap<[u8; 32], (ServerId, Vec<u8>, bool)>,
    presence_scope: Option<BTreeMap<ServerId, BTreeSet<PublicKey>>>,
    /// `clear_relay_presence` was called while held: the node deletes the
    /// log on disk too, so it is replayed before any newer scope.
    clear_presence: bool,
    relay_only: Option<bool>,
    member_relay: Option<(bool, u32, bool)>,
    port_map: Option<bool>,
    quiet: bool,
    /// GAP-27 (TL B1 on #720): the latest startup reconcile, the identity
    /// tag and the servers to keep. A server closed while held leaves keep,
    /// so the replayed reconcile purges it from store.db.
    retain: Option<([u8; 32], BTreeSet<ServerId>)>,
    /// B6-p (SL on #712): records pruned while held. The core never asks
    /// again (its entry is a stub already), so each is replayed on attach.
    pruned: BTreeSet<RecordId>,
    /// More than [`MAX_HELD_PRUNES`] came: some were dropped.
    pruned_overflow: bool,
}

enum State {
    Held(Box<Kept>),
    Live(Arc<dyn Network>),
}

/// See the module doc.
pub struct HeldNetwork {
    state: Mutex<State>,
}

impl Default for HeldNetwork {
    fn default() -> Self {
        HeldNetwork::new()
    }
}

impl HeldNetwork {
    pub fn new() -> HeldNetwork {
        HeldNetwork { state: Mutex::new(State::Held(Box::default())) }
    }

    /// Hands the kept settings to `net`, then goes live. Once only; a
    /// second call is ignored. True when prunes overflowed while held
    /// ([`MAX_HELD_PRUNES`]): the caller re-prunes every stub
    /// ([`crate::Core::reprune_stubs`]).
    #[must_use = "an overflow needs Core::reprune_stubs"]
    pub fn attach(&self, net: Arc<dyn Network>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let State::Held(kept) = &mut *state else { return false };
        let kept = std::mem::take(&mut **kept);
        if let Some(on) = kept.relay_only {
            net.set_relay_only(on);
        }
        if let Some(key) = &kept.unlocked {
            net.unlock(key);
        }
        if let Some(key) = &kept.notice_key {
            net.notice_unlock(key);
        }
        for (server, (secret, channels)) in &kept.servers {
            net.open_server(*server, secret, channels);
        }
        for (server, previous) in &kept.previous {
            net.set_previous_secrets(*server, previous);
        }
        // After the opens: sync never purges a server that is open.
        if let Some((identity, keep)) = &kept.retain {
            net.retain_servers(identity, keep);
        }
        for id in &kept.pruned {
            net.prune(*id);
        }
        for (handle, (server, publication, announce)) in &kept.invites {
            net.serve_invite(*server, *handle, publication, *announce);
        }
        if kept.clear_presence {
            net.clear_relay_presence();
        }
        if let Some(scope) = &kept.presence_scope {
            net.set_relay_presence_scope(scope);
        }
        if let Some((on, cap, role)) = kept.member_relay {
            net.set_member_relay(on, cap, role);
        }
        if let Some(on) = kept.port_map {
            net.set_port_map(on);
        }
        if kept.quiet {
            net.set_quiet();
        }
        *state = State::Live(net);
        kept.pruned_overflow
    }

    pub fn is_live(&self) -> bool {
        matches!(*self.state.lock().unwrap_or_else(|p| p.into_inner()), State::Live(_))
    }

    /// The live network, or `held(kept)` while held.
    fn with<T>(&self, live: impl FnOnce(&dyn Network) -> T, held: impl FnOnce(&mut Kept) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *state {
            State::Live(net) => {
                let net = net.clone();
                drop(state);
                live(&*net)
            }
            State::Held(kept) => held(kept),
        }
    }
}

/// A send while held: nothing should reach here, since may_sign and the
/// sync paths hold first (TL on #712). Dropped, logged, and a failure in
/// debug builds.
fn sent_while_held(what: &str) {
    eprintln!("mvs-core: {what} while the launch gate holds; dropped");
    debug_assert!(false, "{what} while the launch gate holds");
}

fn copy_previous(previous: &[PreviousSecret]) -> Vec<PreviousSecret> {
    previous
        .iter()
        .map(|p| PreviousSecret { secret: p.secret.clone(), replaced_by: p.replaced_by, until_ms: p.until_ms })
        .collect()
}

impl Network for HeldNetwork {
    fn net_counters(&self) -> crate::netdiag::RawCounters {
        self.with(|n| n.net_counters(), |_| Default::default())
    }
    fn publish(&self, record: &Record) {
        self.with(|n| n.publish(record), |_| sent_while_held("publish"))
    }
    fn fetch(&self, server: ServerId) -> Vec<Record> {
        self.with(|n| n.fetch(server), |_| Vec::new())
    }
    fn fetch_fresh(&self, server: ServerId) -> (Vec<Record>, bool) {
        self.with(|n| n.fetch_fresh(server), |_| (Vec::new(), false))
    }
    fn link_counts(&self) -> Option<(usize, usize)> {
        self.with(|n| n.link_counts(), |_| None)
    }
    fn unlock(&self, key: &SigningKey) {
        self.with(|n| n.unlock(key), |k| k.unlocked = Some(key.clone()))
    }
    fn lock(&self) {
        self.with(|n| n.lock(), |k| k.unlocked = None)
    }
    fn online(&self, server: ServerId) -> Option<BTreeSet<PublicKey>> {
        self.with(|n| n.online(server), |_| None)
    }
    fn presence(&self, server: ServerId) -> Option<Reach> {
        self.with(|n| n.presence(server), |_| None)
    }
    fn send_state(&self, id: records::RecordId) -> Option<crate::types::SendState> {
        self.with(|n| n.send_state(id), |_| None)
    }
    fn wake(&self) {
        self.with(|n| n.wake(), |_| ())
    }
    fn prune(&self, id: records::RecordId) {
        self.with(|n| n.prune(id), |k| {
            if k.pruned.len() < MAX_HELD_PRUNES {
                k.pruned.insert(id);
            } else if !k.pruned.contains(&id) {
                k.pruned_overflow = true;
            }
        })
    }
    fn retain_servers(&self, identity: &[u8; 32], keep: &BTreeSet<ServerId>) {
        self.with(|n| n.retain_servers(identity, keep), |k| k.retain = Some((*identity, keep.clone())))
    }
    fn serve_invite(&self, server: ServerId, handle: [u8; 32], publication: &[u8], announce: bool) -> bool {
        self.with(
            |n| n.serve_invite(server, handle, publication, announce),
            |k| {
                k.invites.insert(handle, (server, publication.to_vec(), announce));
                true
            },
        )
    }
    fn drop_invite(&self, handle: [u8; 32]) {
        self.with(|n| n.drop_invite(handle), |k| {
            k.invites.remove(&handle);
        })
    }
    fn drop_server_invites(&self, server: ServerId) {
        self.with(|n| n.drop_server_invites(server), |k| k.invites.retain(|_, (s, _, _)| *s != server))
    }
    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        self.with(|n| n.fetch_invite(handle), |_| Vec::new())
    }
    fn take_invite_publications(&self) -> Vec<(ServerId, Vec<u8>)> {
        self.with(|n| n.take_invite_publications(), |_| Vec::new())
    }
    fn take_unknown_records(&self) -> Vec<records::UnknownRecord> {
        self.with(|n| n.take_unknown_records(), |_| Vec::new())
    }
    fn relay_presence(&self) -> Option<RelayPresence> {
        self.with(|n| n.relay_presence(), |_| None)
    }
    fn set_relay_presence_scope(&self, scope: &BTreeMap<ServerId, BTreeSet<PublicKey>>) {
        self.with(|n| n.set_relay_presence_scope(scope), |k| k.presence_scope = Some(scope.clone()))
    }
    fn clear_relay_presence(&self) {
        self.with(|n| n.clear_relay_presence(), |k| {
            k.presence_scope = None;
            k.clear_presence = true;
        })
    }
    fn set_previous_secrets(&self, server: ServerId, previous: &[PreviousSecret]) {
        self.with(|n| n.set_previous_secrets(server, previous), |k| {
            k.previous.insert(server, copy_previous(previous));
        })
    }
    fn open_server(&self, server: ServerId, secret: &[u8; 32], channels: &BTreeSet<records::ChannelId>) {
        self.with(|n| n.open_server(server, secret, channels), |k| {
            k.servers.insert(server, (Zeroizing::new(*secret), channels.clone()));
        })
    }
    fn close_server(&self, server: ServerId) {
        self.with(|n| n.close_server(server), |k| {
            k.servers.remove(&server);
            k.previous.remove(&server);
            if let Some((_, keep)) = &mut k.retain {
                keep.remove(&server);
            }
        })
    }
    fn set_relay_only(&self, on: bool) {
        self.with(|n| n.set_relay_only(on), |k| k.relay_only = Some(on))
    }
    fn set_quiet(&self) {
        self.with(|n| n.set_quiet(), |k| k.quiet = true)
    }
    fn set_member_relay(&self, on: bool, daily_cap_mb: u32, role: bool) {
        self.with(|n| n.set_member_relay(on, daily_cap_mb, role), |k| k.member_relay = Some((on, daily_cap_mb, role)))
    }
    fn set_port_map(&self, on: bool) {
        self.with(|n| n.set_port_map(on), |k| k.port_map = Some(on))
    }
    fn port_map_state(&self) -> crate::types::PortMapStatus {
        self.with(|n| n.port_map_state(), |_| crate::types::PortMapStatus::Off)
    }
    fn close_port_map(&self) {
        self.with(|n| n.close_port_map(), |_| ())
    }
    fn relay_reachable(&self) -> bool {
        self.with(|n| n.relay_reachable(), |_| false)
    }
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        self.with(|n| n.put_backup(tag, blob), |_| sent_while_held("put_backup"))
    }
    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        self.with(|n| n.fetch_backup(tag), |_| Vec::new())
    }
    fn put_backup_to(&self, tag: [u8; 32], blob: &[u8], members: &[PublicKey]) {
        self.with(|n| n.put_backup_to(tag, blob, members), |_| sent_while_held("put_backup_to"))
    }
    fn put_notice(&self, blob: &[u8]) {
        self.with(|n| n.put_notice(blob), |_| sent_while_held("put_notice"))
    }
    fn fetch_notices(&self, tag_n: [u8; 32]) -> Vec<Vec<u8>> {
        self.with(|n| n.fetch_notices(tag_n), |_| Vec::new())
    }
    fn notice_unlock(&self, w_n: &SigningKey) {
        self.with(|n| n.notice_unlock(w_n), |k| k.notice_key = Some(w_n.clone()))
    }
    fn device_link_open(&self, rv: [u8; 32], e_new_pub: [u8; 32]) -> Option<DeviceLinkAddr> {
        self.with(|n| n.device_link_open(rv, e_new_pub), |_| None)
    }
    fn device_link_close(&self) {
        self.with(|n| n.device_link_close(), |_| ())
    }
    fn device_link_take(&self) -> Vec<DeviceLinkInbound> {
        self.with(|n| n.device_link_take(), |_| Vec::new())
    }
    fn device_link_find(&self, rv: [u8; 32]) -> Result<DeviceLinkAddr, DeviceLinkError> {
        self.with(|n| n.device_link_find(rv), |_| Err(DeviceLinkError::NotFound))
    }
    fn device_link_hello(&self, to: &DeviceLinkAddr, e_old_pub: [u8; 32]) -> Result<[u8; 32], DeviceLinkError> {
        self.with(|n| n.device_link_hello(to, e_old_pub), |_| Err(DeviceLinkError::Network))
    }
    fn device_link_send(&self, to: &DeviceLinkAddr, ciphertext: &[u8]) -> Result<(), DeviceLinkError> {
        self.with(|n| n.device_link_send(to, ciphertext), |_| Err(DeviceLinkError::Network))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what reaches it.
    #[derive(Default)]
    struct Spy(Mutex<Vec<String>>);

    impl Spy {
        fn log(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
        fn push(&self, s: String) {
            self.0.lock().unwrap().push(s);
        }
    }

    impl Network for Spy {
        fn publish(&self, _record: &Record) {
            self.push("publish".into());
        }
        fn fetch(&self, _server: ServerId) -> Vec<Record> {
            self.push("fetch".into());
            Vec::new()
        }
        fn unlock(&self, _key: &SigningKey) {
            self.push("unlock".into());
        }
        fn open_server(&self, server: ServerId, _secret: &[u8; 32], channels: &BTreeSet<records::ChannelId>) {
            self.push(format!("open {} {}", server.as_bytes()[0], channels.len()));
        }
        fn serve_invite(&self, _server: ServerId, handle: [u8; 32], _p: &[u8], announce: bool) -> bool {
            self.push(format!("serve {} {announce}", handle[0]));
            true
        }
        fn set_relay_only(&self, on: bool) {
            self.push(format!("relay-only {on}"));
        }
        fn set_member_relay(&self, on: bool, cap: u32, role: bool) {
            self.push(format!("member-relay {on} {cap} {role}"));
        }
        fn put_backup(&self, _tag: [u8; 32], _blob: &[u8]) {
            self.push("put_backup".into());
        }
        fn set_relay_presence_scope(&self, scope: &BTreeMap<ServerId, BTreeSet<PublicKey>>) {
            self.push(format!("scope {}", scope.len()));
        }
        fn clear_relay_presence(&self) {
            self.push("clear-presence".into());
        }
        fn set_previous_secrets(&self, server: ServerId, _previous: &[PreviousSecret]) {
            self.push(format!("previous {}", server.as_bytes()[0]));
        }
        fn retain_servers(&self, identity: &[u8; 32], keep: &BTreeSet<ServerId>) {
            let keep: Vec<u8> = keep.iter().map(|s| s.as_bytes()[0]).collect();
            self.push(format!("retain {} {keep:?}", identity[0]));
        }
        fn prune(&self, id: RecordId) {
            self.push(format!("prune {}", id.as_bytes()[0]));
        }
    }

    fn server(n: u8) -> ServerId {
        ServerId::from_bytes([n; 32])
    }

    #[test]
    fn nothing_goes_out_while_held_and_settings_reach_the_node_on_attach() {
        let held = HeldNetwork::new();
        let key = SigningKey::from_bytes(&[7; 32]);
        // Held: fetches find nothing.
        assert!(held.fetch(server(1)).is_empty());
        assert!(!held.relay_reachable());
        // Settings are kept, newest value each.
        held.set_relay_only(true);
        held.set_relay_only(false);
        held.unlock(&key);
        held.open_server(server(1), &[9; 32], &BTreeSet::new());
        held.open_server(server(2), &[9; 32], &BTreeSet::new());
        held.close_server(server(2));
        assert!(held.serve_invite(server(1), [3; 32], b"pub", true));
        held.serve_invite(server(1), [4; 32], b"pub", false);
        held.drop_invite([4; 32]);
        held.set_member_relay(true, 500, false);
        assert!(!held.is_live());

        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert!(held.is_live());
        assert_eq!(
            spy.log(),
            ["relay-only false", "unlock", "open 1 0", "serve 3 true", "member-relay true 500 false"],
            "nothing sent while held reaches the node; the settings do, once"
        );
        // Live: straight through.
        held.put_backup([1; 32], b"y");
        held.fetch(server(1));
        assert_eq!(spy.log()[5..], ["put_backup", "fetch"]);
        // A second attach changes nothing.
        let other = Arc::new(Spy::default());
        assert!(!held.attach(other.clone()));
        assert!(other.log().is_empty());
    }

    /// GAP-27 (TL B1, SL 2 on #712/#720): the startup reconcile while held
    /// reaches the node once on attach, the latest one, with the same tag,
    /// after the servers reopen; a server closed while held left its keep
    /// set, so the node purges it. Live: straight through.
    #[test]
    fn a_reconcile_while_held_is_replayed_once_after_the_opens_without_a_closed_server() {
        let held = HeldNetwork::new();
        held.open_server(server(1), &[9; 32], &BTreeSet::new());
        held.open_server(server(2), &[9; 32], &BTreeSet::new());
        held.set_previous_secrets(server(1), &[]);
        held.retain_servers(&[5; 32], &BTreeSet::from([server(9)]));
        held.retain_servers(&[7; 32], &BTreeSet::from([server(1), server(2), server(3)]));
        // A G-77 age purge (or any close) while held.
        held.close_server(server(2));
        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert_eq!(spy.log(), ["open 1 0", "previous 1", "retain 7 [1, 3]"], "once, the latest, after the opens");
        held.retain_servers(&[7; 32], &BTreeSet::new());
        assert_eq!(spy.log().last().unwrap(), "retain 7 []");
    }

    /// B6-p (SL on #712): a prune while held isn't lost: the core never
    /// asks again, so each id reaches the node on attach, once, after the
    /// servers reopen. Past the cap, attach says so.
    #[test]
    fn prunes_while_held_are_replayed_on_attach_and_an_overflow_is_reported() {
        let id = |n: u8| RecordId::from_bytes([n; 32]);
        let held = HeldNetwork::new();
        held.prune(id(4));
        held.open_server(server(1), &[9; 32], &BTreeSet::new());
        held.prune(id(3));
        held.prune(id(4));
        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert_eq!(spy.log(), ["open 1 0", "prune 3", "prune 4"]);
        held.prune(id(5));
        assert_eq!(spy.log().last().unwrap(), "prune 5", "live: straight through");

        let held = HeldNetwork::new();
        for n in 0..=MAX_HELD_PRUNES as u32 {
            let mut bytes = [0; 32];
            bytes[..4].copy_from_slice(&n.to_le_bytes());
            held.prune(RecordId::from_bytes(bytes));
        }
        let spy = Arc::new(Spy::default());
        assert!(held.attach(spy.clone()), "the overflow is reported");
        assert_eq!(spy.log().len(), MAX_HELD_PRUNES, "the cap is kept and replayed");
    }

    /// TL on #712: a send while held is a bug upstream; debug builds fail.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "put_notice while the launch gate holds")]
    fn a_send_while_held_fails_in_debug() {
        HeldNetwork::new().put_notice(b"notice");
    }

    #[test]
    fn a_lock_while_held_forgets_the_key() {
        let held = HeldNetwork::new();
        held.unlock(&SigningKey::from_bytes(&[7; 32]));
        held.lock();
        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert!(spy.log().is_empty());
    }

    #[test]
    fn a_presence_clear_while_held_reaches_the_node_before_a_newer_scope() {
        // Sign-out while held: the node must still delete its log on disk.
        let held = HeldNetwork::new();
        held.set_relay_presence_scope(&BTreeMap::from([(server(1), BTreeSet::new())]));
        held.clear_relay_presence();
        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert_eq!(spy.log(), ["clear-presence"], "the cleared scope is not replayed");

        let held = HeldNetwork::new();
        held.clear_relay_presence();
        held.set_relay_presence_scope(&BTreeMap::from([(server(1), BTreeSet::new())]));
        let spy = Arc::new(Spy::default());
        assert!(!held.attach(spy.clone()));
        assert_eq!(spy.log(), ["clear-presence", "scope 1"]);
    }
}
