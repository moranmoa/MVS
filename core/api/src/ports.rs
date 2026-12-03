//! What the core needs from the outside, as traits, so the shell (Tauri,
//! Electron, tests) and not-yet-merged crates plug in without touching the
//! core logic.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use identity::{SecretStore, StoreError};
use records::{PublicKey, Record, ServerId};
use zeroize::Zeroizing;

use crate::types::Event;

/// Receives every event, in order. Called after the command's state change
/// is stored, never while the core holds its lock, so a sink may call back
/// into the core.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &Event);
}

/// Keeps events in memory; for tests and for shells that poll.
#[derive(Default)]
pub struct CollectingSink {
    events: Mutex<Vec<Event>>,
}

impl CollectingSink {
    pub fn new() -> CollectingSink {
        CollectingSink::default()
    }

    /// Everything emitted since the last call.
    pub fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().expect("not poisoned"))
    }
}

impl EventSink for CollectingSink {
    fn emit(&self, event: &Event) {
        self.events.lock().expect("not poisoned").push(event.clone());
    }
}

/// Milliseconds since the Unix epoch.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
    }
}

/// A clock the tests set by hand.
pub struct FixedClock(pub Mutex<u64>);

impl FixedClock {
    pub fn new(ms: u64) -> FixedClock {
        FixedClock(Mutex::new(ms))
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        let mut now = self.0.lock().expect("not poisoned");
        *now += 1;
        *now
    }
}

/// Moving records between peers.
///
/// TODO(sync, PR #5): adapter over `sync` (libp2p pull by have-markers plus
/// gossipsub push). Until then only [`LoopbackNetwork`] exists, which
/// connects cores inside one process.
///
/// For that adapter: `sync`'s Node drops events when its channel is full, so
/// an event is a hint, never the data. Treat a gap (a sequence number that
/// skips, or a `Lagged` event) as "re-read the store", and `Record::decode`
/// every record at ingest (GAP-1) before it reaches the core.
///
/// For sync's `Authorizer` (#55): `ControlLog` decodes the whole control log
/// for every channel record, so cache the monotone verdict ("owner, or has
/// a stored Join") per author per server, and drop the cache when a new
/// control record arrives.
///
/// Startup (#64): sync refuses to start when it can't lock down `node.key`
/// (the Windows ACL). Surface that as a clear error the UI shows, an error
/// code or a `notice`, never a silently dead sync.
pub trait Network: Send + Sync {
    /// NC-1: connection counts by purpose and path, and this device's
    /// reachability, in sync's own labels (`crate::netdiag` keeps only its
    /// fixed vocabulary). Nothing until sync implements it (NC-1 (a)).
    fn net_counters(&self) -> crate::netdiag::RawCounters {
        crate::netdiag::RawCounters::default()
    }

    /// Offers a record we made or accepted to peers of its server.
    fn publish(&self, record: &Record);
    /// Every record of `server` that reachable peers hold. Empty when nobody
    /// is online.
    fn fetch(&self, server: ServerId) -> Vec<Record>;
    /// G-53r: a join's fetch. Like [`Network::fetch`], but first asks peers
    /// for a fresh copy of the control log (bounded wait). The flag: a peer
    /// that holds the server answered, so the log isn't only this device's
    /// own (perhaps stale) copy. A join says `Removed` only on a confirmed
    /// log. The default (an in-memory network): always fresh.
    fn fetch_fresh(&self, server: ServerId) -> (Vec<Record>, bool) {
        (self.fetch(server), true)
    }
    /// Diagnostics (the join log): peers connected now, and how many of them
    /// directly. None for a network that doesn't know.
    fn link_counts(&self) -> Option<(usize, usize)> {
        None
    }

    /// GAP-4: the identity key for peer bindings, from unlock to lock.
    fn unlock(&self, key: &records::SigningKey) {
        let _ = key;
    }

    fn lock(&self) {}

    /// M2: who of `server` is online now (bound identities, members or
    /// not: the core shows members only). `None` if not tracked.
    fn online(&self, server: ServerId) -> Option<BTreeSet<PublicKey>> {
        let _ = server;
        None
    }

    /// M2 + #187: who of `server` is online, and which of them we reach
    /// directly (the rest go through the relay). One query where the network
    /// can; by default from `online` with nobody direct.
    fn presence(&self, server: ServerId) -> Option<Reach> {
        self.online(server).map(|online| Reach { online, direct: BTreeSet::new() })
    }

    /// B6: where a record written here stands; `None` if not tracked.
    fn send_state(&self, id: records::RecordId) -> Option<crate::types::SendState> {
        let _ = id;
        None
    }

    /// Asks the background sync loop (`Core::run_sync_loop`) for a round
    /// now rather than at its next tick. Nothing to do without one.
    fn wake(&self) {}

    /// B6-p: replace a held record by its stub, if the stub gate agrees.
    fn prune(&self, id: records::RecordId) {
        let _ = id;
    }

    /// T8-02: serve an invite publication under its envelope handle, to
    /// anyone who asks for exactly that handle; with `announce`, also push
    /// it to `server`'s connected members. The core calls it only for a
    /// verified publication of a live invite (C1, S1). False if not served
    /// (already served, or the network can't).
    fn serve_invite(&self, server: ServerId, handle: [u8; 32], publication: &[u8], announce: bool) -> bool {
        let _ = (server, handle, publication, announce);
        false
    }

    /// T8-02: stop serving one envelope handle (the invite died: S1).
    fn drop_invite(&self, handle: [u8; 32]) {
        let _ = handle;
    }

    /// T8-02: stop serving every envelope of `server` (left, or its secret
    /// rotated: S5).
    fn drop_server_invites(&self, server: ServerId) {
        let _ = server;
    }

    /// T8-02: every answer reachable peers give for an envelope handle.
    /// Untrusted (C3): the core tries each.
    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        let _ = handle;
        Vec::new()
    }

    /// T8-02: publications members pushed since the last call, for the core
    /// to verify (C1) before serving any.
    fn take_invite_publications(&self) -> Vec<(ServerId, Vec<u8>)> {
        Vec::new()
    }

    /// The detector: records peers sent that `records::Record::peek_unknown`
    /// reported (validly signed, of a kind this version doesn't know), since
    /// the last call. The network never stores, forwards or acks them, and
    /// reports each (server, author, code) at most once per run. The core
    /// decides what they mean (`ServerSummary.updateNeeded`).
    fn take_unknown_records(&self) -> Vec<records::UnknownRecord> {
        Vec::new()
    }

    /// Relay health (#638, #663, #686; the sync side is dev-sync's): per
    /// server in the scope, the buckets of the last 24 h this computer
    /// observed it in and each member relay's presence among them. Read only
    /// on the core's fixed 10-minute tick (SL), right after the scope is
    /// set. `None`: not available (no R1, an older sync, no scope set yet
    /// since start, or cleared), so no chip.
    fn relay_presence(&self) -> Option<RelayPresence> {
        None
    }

    /// Relay health (Security Lead on #667 and #686): who sync may keep
    /// presence data about: each server where I'm the owner or an admin,
    /// with its members (not kicked, not me), set on every tick before the
    /// read. Sync collects and keeps nothing for anyone else; a relay's bits
    /// stay while it is a member of any server in the map, but its presence
    /// counts against each server's own observed buckets. A server missing
    /// from the map drops its observed bits at once, and an empty map means
    /// collect and keep nothing. Sign-out and a purged
    /// server shrink it (sync also deletes its log on sign-out). "Never set
    /// since start" isn't "empty" (TL on #667): until the core's first call,
    /// sync keeps its persisted log as it is (it collects nothing new), or
    /// every restart would wipe a day of data.
    fn set_relay_presence_scope(&self, scope: &BTreeMap<ServerId, BTreeSet<PublicKey>>) {
        let _ = scope;
    }

    /// Relay health (SL condition 3): delete the presence log, in memory and
    /// on disk. Called at sign-out, after the identity is dropped.
    fn clear_relay_presence(&self) {}

    /// T17 (S3/S4, the sync side is dev-sync's): the secrets `server`'s
    /// rotations replaced, each with the rotation record `R` that replaced it
    /// and the time (core clock, ms) until it is kept, oldest first; expired ones are already left out. Called every
    /// round after [`Self::open_server`]. With them, sync reads (never
    /// writes: S4) each old secret's frozen prefix, the rotation record's
    /// causal past plus the record, control log only (S3), so a member who
    /// was offline during a rotation still finds the record sealed to them.
    /// Empty: nothing to keep.
    fn set_previous_secrets(&self, server: ServerId, previous: &[PreviousSecret]) {
        let _ = (server, previous);
    }

    /// GAP-4: sync `server` members-only, with its secret, and these
    /// channels (the ones authority knows). Called at load and whenever
    /// the channels change; opening again is harmless. T17: called again
    /// with a new secret after a rotation; the network must then move the
    /// server to it (topics, handles, the LAN beacon key: S5), never keep
    /// serving on the old one (S4).
    fn open_server(
        &self,
        server: ServerId,
        secret: &[u8; 32],
        channels: &BTreeSet<records::ChannelId>,
    ) {
        let _ = (server, secret, channels);
    }

    /// Server lifecycle: stop syncing `server` (left, deleted). Its secret
    /// is forgotten by the caller.
    fn close_server(&self, server: ServerId) {
        let _ = server;
    }

    /// GAP-27 (part 2), the startup reconcile: sync purges every server it
    /// holds that isn't in `keep` and isn't open (`Node::retain_servers`).
    /// `identity`: [`store_identity_tag`] of the identity `keep` was
    /// loaded for; sync refuses another identity's.
    fn retain_servers(&self, identity: &[u8; 32], keep: &BTreeSet<ServerId>) {
        let _ = (identity, keep);
    }

    /// GAP-6r: the user's relay-only setting, at start and on each change.
    /// On: no direct listener, no direct dials, peers through relay circuits
    /// only.
    fn set_relay_only(&self, on: bool) {
        let _ = on;
    }

    /// A required update (RU1): the node goes quiet for the rest of the
    /// process. No dialling, gossip, sync or relaying; update checks (over
    /// HTTPS, not this network) are the only traffic left.
    fn set_quiet(&self) {}

    /// Member relays (#368, slice 2): relay for bound current members of
    /// servers we share (`MemberRelay.effective`), up to `daily_cap_mb` a
    /// day; `role`: an owner or admin relay (members try those first). At
    /// start and on each change.
    fn set_member_relay(&self, on: bool, daily_cap_mb: u32, role: bool) {
        let _ = (on, daily_cap_mb, role);
    }

    /// R1b: ask the home router for our port (UPnP, NAT-PMP, PCP) while
    /// relaying, or remove it. The core decides: the person's opt-in and
    /// `MemberRelay.effective` (PM1). On each change.
    fn set_port_map(&self, on: bool) {
        let _ = on;
    }

    /// R1b: the mapping's state, for the sync round (never under a command:
    /// it may ask the network task). No addresses (PM11).
    fn port_map_state(&self) -> crate::types::PortMapStatus {
        crate::types::PortMapStatus::Off
    }

    /// R1b: the app is quitting or signing out: remove the router mapping
    /// and wait for it (bounded, PM4).
    fn close_port_map(&self) {}

    /// R1: whether a member's dial-back has confirmed us reachable now.
    fn relay_reachable(&self) -> bool {
        false
    }

    /// Restore servers, phase A (#291): hands my sealed backup to the
    /// holders (dev-sync's `/mvs/backup/1` stores and the relay mailbox, when
    /// they exist). Best effort; the next sync round writes again.
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        let _ = (tag, blob);
    }

    /// Every blob reachable holders keep under `tag`: untrusted answers,
    /// which the core checks (`backup::open`).
    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        let _ = tag;
        Vec::new()
    }

    /// G-91, phase B: hands my sealed backup to these co-members (identity
    /// keys), my backup buddies, as well as the mailboxes. The core's pick
    /// is advice, not authority: the network sends only to a peer bound to
    /// one of them as a current member of a server we share, checked at
    /// send time (Tech Lead). Best effort, like `put_backup`.
    fn put_backup_to(&self, tag: [u8; 32], blob: &[u8], members: &[PublicKey]) {
        let _ = (tag, blob, members);
    }

    // ---- holder notice slot (`notice-slot-spec.md`, dev-sync's network) ----

    /// Hands my notice (`"mvsn1" ‖ …`, exactly `sync::NOTICE_LEN` bytes) to
    /// the holders. Best effort.
    fn put_notice(&self, blob: &[u8]) {
        let _ = blob;
    }

    /// The notices holders keep under `tag_n` (the unlocked `w_n`'s tag;
    /// nothing while [`Network::notice_unlock`] hasn't been called).
    /// Untrusted answers: the core checks and opens each, removes
    /// duplicates by (`at`, hash), and ignores anything older than its last
    /// acknowledgement for that kind, since holders can replay.
    fn fetch_notices(&self, tag_n: [u8; 32]) -> Vec<Vec<u8>> {
        let _ = tag_n;
        Vec::new()
    }

    /// The notice write key `w_n`, which signs notice fetches, from unlock
    /// to [`Network::lock`].
    fn notice_unlock(&self, w_n: &records::SigningKey) {
        let _ = w_n;
    }

    // ---- device link (`device-link-port-api.md`, dev-sync's network) ----

    /// New device: starts (or replaces) the one link, provider of `rv` for
    /// 5 minutes, accepting one session on `/mvs/device-link/1`. `None`:
    /// no relay reservation yet.
    fn device_link_open(&self, rv: [u8; 32], e_new_pub: [u8; 32]) -> Option<DeviceLinkAddr> {
        let _ = (rv, e_new_pub);
        None
    }

    /// Stops providing and refuses further requests. Idempotent.
    fn device_link_close(&self) {}

    /// What arrived since the last call.
    fn device_link_take(&self) -> Vec<DeviceLinkInbound> {
        Vec::new()
    }

    /// Approving device, short-code path: who provides `rv`.
    fn device_link_find(&self, rv: [u8; 32]) -> Result<DeviceLinkAddr, DeviceLinkError> {
        let _ = rv;
        Err(DeviceLinkError::NotFound)
    }

    /// Sends Hello over the relay circuit only; the new device's key back.
    fn device_link_hello(&self, to: &DeviceLinkAddr, e_old_pub: [u8; 32]) -> Result<[u8; 32], DeviceLinkError> {
        let _ = (to, e_old_pub);
        Err(DeviceLinkError::Network)
    }

    /// Sends the sealed transfer to the same peer; Ok once it was received.
    fn device_link_send(&self, to: &DeviceLinkAddr, ciphertext: &[u8]) -> Result<(), DeviceLinkError> {
        let _ = (to, ciphertext);
        Err(DeviceLinkError::Network)
    }
}

/// Device link: where the new device can be reached (its peer ID, base58,
/// and its relay circuit address).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceLinkAddr {
    pub peer: String,
    pub circuit: String,
}

/// Device link: what reached the new device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceLinkInbound {
    /// The signed-in device's one-time key (the network already answered
    /// with ours).
    Hello { e_old_pub: [u8; 32] },
    /// The sealed transfer from that same peer.
    Sealed { ciphertext: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceLinkError {
    NotFound,
    Network,
    Refused,
}

/// The fake's one link: its rendezvous, address, key, inbox, and the key of
/// the first Hello (one session).
struct FakeLink {
    rv: [u8; 32],
    addr: DeviceLinkAddr,
    e_new_pub: [u8; 32],
    inbox: Vec<DeviceLinkInbound>,
    locked: Option<[u8; 32]>,
    sealed: bool,
}

/// An envelope handle, its server and the publication served under it.
type ServedInvite = ([u8; 32], ServerId, Vec<u8>);

/// What one buddy holds: tag -> blob.
type HeldBackups = HashMap<[u8; 32], Vec<u8>>;

/// All cores sharing one instance see each other's records instantly, and
/// every served invite publication (as if each core were a reachable peer).
/// GAP-27: what store.db is tagged with for an identity (never the key
/// itself), so sync's reconcile never runs across identities.
pub fn store_identity_tag(identity: &PublicKey) -> [u8; 32] {
    blake3::derive_key("mvs/sync/store-identity/v1", identity.as_bytes())
}

#[derive(Default)]
pub struct LoopbackNetwork {
    records: Mutex<HashMap<ServerId, Vec<Record>>>,
    invites: Mutex<Vec<ServedInvite>>,
    /// A holder of backups: the highest valid version per tag.
    backups: Mutex<HashMap<[u8; 32], Vec<u8>>>,
    /// G-91 phase B: what each buddy (by identity key) holds, per tag.
    buddies: Mutex<HashMap<[u8; 32], HeldBackups>>,
    /// Device link: the one open link (the frozen port's fake guidance).
    link: Mutex<Option<FakeLink>>,
    /// The detector: what `offer_raw` peeked, for `take_unknown_records`.
    unknown: Mutex<Vec<records::UnknownRecord>>,
    /// Relay health: what `relay_presence` answers (tests).
    relay_presence: Mutex<Option<RelayPresence>>,
    /// Relay health: the last scope the core set (tests).
    relay_scope: Mutex<BTreeMap<ServerId, BTreeSet<PublicKey>>>,
    /// Relay health: whether the core set a scope yet (tests; as #684).
    relay_scope_set: Mutex<bool>,
    /// Relay health: how often `clear_relay_presence` was called (tests).
    relay_cleared: std::sync::atomic::AtomicUsize,
    /// T17: what `set_previous_secrets` last got, per server (tests).
    previous: Mutex<HashMap<ServerId, Vec<[u8; 32]>>>,
    /// Latency: how many times a core asked for a sync round now (tests).
    wakes: std::sync::atomic::AtomicU64,
    /// GAP-27: every `retain_servers` call, in order (tests).
    retained: Mutex<Vec<([u8; 32], BTreeSet<ServerId>)>>,
}

impl LoopbackNetwork {
    pub fn new() -> LoopbackNetwork {
        LoopbackNetwork::default()
    }

    /// Tests: every `retain_servers` call so far.
    pub fn retained(&self) -> Vec<([u8; 32], BTreeSet<ServerId>)> {
        self.retained.lock().expect("not poisoned").clone()
    }

    /// Tests: how many times `wake` was called.
    pub fn wakes(&self) -> u64 {
        self.wakes.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tests: the mailbox loses everything (a wiped relay volume).
    pub fn wipe_mailbox(&self) {
        self.backups.lock().expect("not poisoned").clear();
    }

    /// Tests: the tags a buddy holds a backup for.
    pub fn held_by(&self, member: &PublicKey) -> Vec<[u8; 32]> {
        let buddies = self.buddies.lock().expect("not poisoned");
        buddies.get(member.as_bytes()).map(|held| held.keys().copied().collect()).unwrap_or_default()
    }

    /// Tests: how often the core cleared the presence log.
    pub fn relay_presence_cleared(&self) -> usize {
        self.relay_cleared.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tests: the scope the core last set for relay presence.
    pub fn relay_scope(&self) -> BTreeMap<ServerId, BTreeSet<PublicKey>> {
        self.relay_scope.lock().expect("not poisoned").clone()
    }

    /// Tests: what `relay_presence` answers from now on.
    pub fn set_relay_presence(&self, presence: Option<RelayPresence>) {
        *self.relay_presence.lock().expect("not poisoned") = presence;
    }

    /// Tests: the previous secrets the last core to open `server` handed
    /// over (T17 S3/S4).
    pub fn previous_secrets(&self, server: ServerId) -> Vec<[u8; 32]> {
        self.previous.lock().expect("not poisoned").get(&server).cloned().unwrap_or_default()
    }

    /// Tests: bytes a peer sent, as sync's ingest sees them. A record
    /// decodes and is published; one of a kind this version doesn't know
    /// goes to `take_unknown_records` if `peek_unknown` reports it; anything
    /// else is dropped.
    pub fn offer_raw(&self, bytes: &[u8]) {
        if let Ok(record) = Record::decode(bytes) {
            self.publish(&record);
        } else if let Some(unknown) = Record::peek_unknown(bytes) {
            self.unknown.lock().expect("not poisoned").push(unknown);
        }
    }
}

impl Network for LoopbackNetwork {
    fn retain_servers(&self, identity: &[u8; 32], keep: &BTreeSet<ServerId>) {
        self.retained.lock().expect("not poisoned").push((*identity, keep.clone()));
    }

    fn wake(&self) {
        self.wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn take_unknown_records(&self) -> Vec<records::UnknownRecord> {
        std::mem::take(&mut *self.unknown.lock().expect("not poisoned"))
    }

    fn relay_presence(&self) -> Option<RelayPresence> {
        // As sync (#684): nothing until the scope is first set.
        if !*self.relay_scope_set.lock().expect("not poisoned") {
            return None;
        }
        // And only for the servers in the scope (SL on #686).
        let scope = self.relay_scope.lock().expect("not poisoned").clone();
        let all = self.relay_presence.lock().expect("not poisoned").clone()?;
        Some(all.into_iter().filter(|(server, _)| scope.contains_key(server)).collect())
    }

    fn set_relay_presence_scope(&self, scope: &BTreeMap<ServerId, BTreeSet<PublicKey>>) {
        *self.relay_scope.lock().expect("not poisoned") = scope.clone();
        *self.relay_scope_set.lock().expect("not poisoned") = true;
    }

    fn clear_relay_presence(&self) {
        self.relay_cleared.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.relay_presence.lock().expect("not poisoned") = None;
    }

    fn set_previous_secrets(&self, server: ServerId, previous: &[PreviousSecret]) {
        let kept = previous.iter().map(|p| *p.secret).collect();
        self.previous.lock().expect("not poisoned").insert(server, kept);
    }

    fn publish(&self, record: &Record) {
        let mut records = self.records.lock().expect("not poisoned");
        let list = records.entry(record.server()).or_default();
        if !list.iter().any(|r| r.id() == record.id()) {
            list.push(record.clone());
        }
    }

    fn fetch(&self, server: ServerId) -> Vec<Record> {
        self.records.lock().expect("not poisoned").get(&server).cloned().unwrap_or_default()
    }

    /// As a holder would (design §2): checked before it's kept, and only a
    /// higher version replaces what's there.
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        let Ok((blob_tag, version)) = crate::backup::check(blob) else { return };
        if blob_tag != tag {
            return;
        }
        let mut backups = self.backups.lock().expect("not poisoned");
        let newer = backups
            .get(&tag)
            .and_then(|held| crate::backup::check(held).ok())
            .is_none_or(|(_, held)| version > held);
        if newer {
            backups.insert(tag, blob.to_vec());
        }
    }

    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        // The mailbox, then every buddy holding it (as DHT providers would).
        let mut out: Vec<Vec<u8>> = self.backups.lock().expect("not poisoned").get(&tag).cloned().into_iter().collect();
        let buddies = self.buddies.lock().expect("not poisoned");
        out.extend(buddies.values().filter_map(|held| held.get(&tag).cloned()));
        out
    }

    fn put_backup_to(&self, tag: [u8; 32], blob: &[u8], members: &[PublicKey]) {
        let Ok((blob_tag, version)) = crate::backup::check(blob) else { return };
        if blob_tag != tag {
            return;
        }
        let mut buddies = self.buddies.lock().expect("not poisoned");
        for member in members {
            let held = buddies.entry(*member.as_bytes()).or_default();
            let newer = held
                .get(&tag)
                .and_then(|old| crate::backup::check(old).ok())
                .is_none_or(|(_, old)| version > old);
            if newer {
                held.insert(tag, blob.to_vec());
            }
        }
    }

    fn device_link_open(&self, rv: [u8; 32], e_new_pub: [u8; 32]) -> Option<DeviceLinkAddr> {
        let peer = format!("fake-{}", hex::encode(&e_new_pub[..4]));
        let addr = DeviceLinkAddr { circuit: format!("/fake-relay/p2p-circuit/p2p/{peer}"), peer };
        let link = FakeLink { rv, addr: addr.clone(), e_new_pub, inbox: Vec::new(), locked: None, sealed: false };
        *self.link.lock().expect("not poisoned") = Some(link);
        Some(addr)
    }

    fn device_link_close(&self) {
        *self.link.lock().expect("not poisoned") = None;
    }

    fn device_link_take(&self) -> Vec<DeviceLinkInbound> {
        let mut link = self.link.lock().expect("not poisoned");
        link.as_mut().map(|l| std::mem::take(&mut l.inbox)).unwrap_or_default()
    }

    fn device_link_find(&self, rv: [u8; 32]) -> Result<DeviceLinkAddr, DeviceLinkError> {
        let link = self.link.lock().expect("not poisoned");
        link.as_ref().filter(|l| l.rv == rv).map(|l| l.addr.clone()).ok_or(DeviceLinkError::NotFound)
    }

    fn device_link_hello(&self, to: &DeviceLinkAddr, e_old_pub: [u8; 32]) -> Result<[u8; 32], DeviceLinkError> {
        let mut link = self.link.lock().expect("not poisoned");
        let l = link.as_mut().filter(|l| l.addr == *to && !l.sealed).ok_or(DeviceLinkError::NotFound)?;
        // One session: the first Hello's key; a repeat gets the same answer.
        match l.locked {
            Some(first) if first != e_old_pub => return Err(DeviceLinkError::Refused),
            Some(_) => {}
            None => {
                l.locked = Some(e_old_pub);
                l.inbox.push(DeviceLinkInbound::Hello { e_old_pub });
            }
        }
        Ok(l.e_new_pub)
    }

    fn device_link_send(&self, to: &DeviceLinkAddr, ciphertext: &[u8]) -> Result<(), DeviceLinkError> {
        let mut link = self.link.lock().expect("not poisoned");
        let l = link.as_mut().filter(|l| l.addr == *to).ok_or(DeviceLinkError::NotFound)?;
        if l.locked.is_none() || l.sealed {
            return Err(DeviceLinkError::Refused);
        }
        l.sealed = true;
        l.inbox.push(DeviceLinkInbound::Sealed { ciphertext: ciphertext.to_vec() });
        Ok(())
    }

    fn serve_invite(&self, server: ServerId, handle: [u8; 32], publication: &[u8], _: bool) -> bool {
        let mut invites = self.invites.lock().expect("not poisoned");
        if invites.iter().any(|(h, _, p)| *h == handle && p == publication) {
            return false;
        }
        invites.push((handle, server, publication.to_vec()));
        true
    }

    fn drop_invite(&self, handle: [u8; 32]) {
        self.invites.lock().expect("not poisoned").retain(|(h, _, _)| *h != handle);
    }

    fn drop_server_invites(&self, server: ServerId) {
        self.invites.lock().expect("not poisoned").retain(|(_, s, _)| *s != server);
    }

    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        let invites = self.invites.lock().expect("not poisoned");
        invites.iter().filter(|(h, _, _)| *h == handle).map(|(_, _, p)| p.clone()).collect()
    }
}

/// What happened to a server's encryption after a membership change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CipherOutcome {
    Unchanged,
    /// A new key epoch excludes removed members: the UI shows a notice.
    Renewed,
}

/// Per-server group encryption.
///
/// TODO(groupkeys, PR #9): adapter over `groupkeys::ChannelKeys`: rotate on
/// kick, wrap for members, encrypt and decrypt channel messages. Messages
/// aren't implemented in this core yet, so nothing is encrypted or sent in
/// the clear today. When they are: a decrypted message whose
/// `Decrypted.accepted` is false is shown as untrusted, never as a normal
/// message (issue #21). Rotations are deny-by-default: feed
/// `ChannelKeys::set_accepted` / `accept` with `authority::State::accepted` ∩
/// the channel's rotation IDs (GAP-5). As of #70 those are part record IDs:
/// every `KeyRotation` record is a part, so pass that intersection straight
/// through. Parts that `ChannelKeys` evicted under a flood (their IDs come
/// back from `apply`) are fetched again. A part we re-send is the same
/// stored record, never re-signed.
/// Messages with `Verdict::Pending` (auth_deps not here yet) are neither
/// shown nor forwarded until they resolve (B4).
/// API as of #51: build one `Arc<MemberSecret>` (`MemberSecret::new(
/// identity.signing_key())`) at unlock and share it across every
/// `ChannelKeys::new(server, channel, secret)`. `apply()` returns
/// `(Applied, Vec<RecordId>)`: hand the evicted IDs to sync to re-request.
/// GAP-8: a rotation that authority accepts after `ChannelKeys` evicted it
/// is fetched again (the evicted list can hold the rotation just applied),
/// and `ChannelKeys` exist only for channels authority knows.
///
/// How service.rs uses it:
/// - send: `encrypt(server, channel, plaintext)` and put the result in the
///   `Message` record body; on `RotationRequired`/`NoKey` tell the UI the
///   channel can't be written to yet;
/// - receive: for an accepted `Message` record, `decrypt(server, channel,
///   author, body)`; show `Opened { accepted: false }` as untrusted (#21);
/// - every `KeyRotation` record (accepted or not): `apply_rotation(record)`,
///   then re-request the evicted record IDs it returns;
/// - whenever authority's accepted set changes: `set_accepted(server, ids)`
///   with that server's accepted `KeyRotation` record IDs.
///
/// The caller MUST, after every `unlock`: call `set_channels` and
/// `set_accepted` for each server, then replay every stored `KeyRotation`
/// record through `apply_rotation`. `lock` drops the secret and every
/// channel's keys. It keeps only public bookkeeping (known channels, member
/// sets, accepted record IDs), which may be stale by the next `unlock`, hence
/// the calls above.
pub trait GroupCipher: Send + Sync {
    fn membership_changed(&self, server: ServerId, members: &BTreeSet<PublicKey>) -> CipherOutcome;

    /// Seals a channel message from us under the channel's current key.
    fn encrypt(
        &self,
        server: ServerId,
        channel: records::ChannelId,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CipherError> {
        let _ = (server, channel, plaintext);
        Err(CipherError::Unavailable)
    }

    /// Current members who can't read the channel's current key (they
    /// joined since it was made): a message sealed now never reaches them.
    /// Empty when there is no key, or nobody is missing.
    fn missing_readers(&self, server: ServerId, channel: records::ChannelId) -> Vec<PublicKey> {
        let _ = (server, channel);
        Vec::new()
    }

    /// Opens a channel message body whose record `author` signed.
    fn decrypt(
        &self,
        server: ServerId,
        channel: records::ChannelId,
        author: PublicKey,
        body: &[u8],
    ) -> Result<Opened, CipherError> {
        let _ = (server, channel, author, body);
        Err(CipherError::Unavailable)
    }

    /// Takes in one `KeyRotation` record. Returns the part records evicted
    /// to stay within the probation caps, for sync to fetch again.
    fn apply_rotation(&self, record: &Record) -> Result<Vec<records::RecordId>, CipherError> {
        let _ = record;
        Err(CipherError::Unavailable)
    }

    /// T17: seals a fresh sync secret for `recipients` (the members now,
    /// minus the removed: SL S2) as the part bodies of one secret rotation,
    /// each to be signed in its own `SecretRotation` record. `epoch` 0 has
    /// no `prev`; each later one names the rotation it replaces.
    fn seal_secret(
        &self,
        server: ServerId,
        epoch: u64,
        prev: Option<records::RecordId>,
        recipients: &BTreeSet<PublicKey>,
    ) -> Result<SealedSecret, CipherError> {
        let _ = (server, epoch, prev, recipients);
        Err(CipherError::Unavailable)
    }

    /// T17: assembles one secret rotation from all its part records (one
    /// author, every part, no gaps: else `Err`) and opens my box, if I have
    /// one. Never logs or returns the secret but in [`OpenedSecret`].
    fn open_secret(&self, server: ServerId, parts: &[Record]) -> Result<OpenedSecret, CipherError> {
        let _ = (server, parts);
        Err(CipherError::Unavailable)
    }

    /// The `KeyRotation` records of `server` that authority accepts now
    /// (deny by default: only these can become a channel's key).
    fn set_accepted(&self, server: ServerId, accepted: &BTreeSet<records::RecordId>) {
        let _ = (server, accepted);
    }

    /// The channels of `server` that authority knows now (until B4-3: the
    /// default channel). Call it before anything else for the server, and
    /// whenever the set changes. Keys exist only for these; every other
    /// channel is refused without creating state, and a channel left out
    /// drops its keys.
    fn set_channels(&self, server: ServerId, channels: &BTreeSet<records::ChannelId>) {
        let _ = (server, channels);
    }

    /// B7-k: the members of `server` with an accepted 18+ claim, and its
    /// 18+ channels. An 18+ channel's readers are the members who are also
    /// adults: its key rotates to them only, and an adult who leaves that
    /// set is a removal (a re-key, as for a kick). Every other channel's
    /// readers are all members, as before.
    fn set_adults(
        &self,
        server: ServerId,
        adults: &BTreeSet<PublicKey>,
        adult_channels: &BTreeSet<records::ChannelId>,
    ) {
        let _ = (server, adults, adult_channels);
    }

    /// At identity unlock: `MemberSecret::new(signing_key)`. Until then
    /// everything but bookkeeping is `Unavailable`. See the MUST above.
    fn unlock(&self, secret: Arc<groupkeys::MemberSecret>) {
        let _ = secret;
    }

    /// At app lock and sign-out: drops the secret and every channel's keys.
    fn lock(&self) {}

    /// Server lifecycle: drops everything held for `server` (its channels'
    /// keys, members, accepted rotations, channel list).
    fn forget(&self, server: ServerId) {
        let _ = server;
    }

    /// The unsigned `KeyRotation` part bodies (at most 32) of a fresh key for
    /// `members`, built on the channel's current key. Service signs every
    /// part with our identity and publishes **all of them or none**, and never
    /// re-signs a part (a second record for one part gets the rotation
    /// refused); to retry, it resends the same records.
    fn rotate(
        &self,
        server: ServerId,
        channel: records::ChannelId,
        members: &BTreeSet<PublicKey>,
    ) -> Result<Vec<Vec<u8>>, CipherError> {
        let _ = (server, channel, members);
        Err(CipherError::Unavailable)
    }
}

/// Relay health (#686): what sync observed passively of member relays'
/// offers, per server in the scope (no queries, RR3). Kept on this device
/// only.
pub type RelayPresence = BTreeMap<ServerId, ServerPresence>;

/// One server's presence data over the last 24 h.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerPresence {
    /// Of the last 144 ten-minute buckets, those in which this computer got
    /// at least one verified sync answer for this server (PO on #686): off,
    /// asleep or offline time counts for nothing.
    pub observed_buckets: u16,
    pub relays: Vec<RelayStat>,
}

/// One member relay, by the identity bound to the offering peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayStat {
    pub member: PublicKey,
    /// Its offer was seen in this or the previous 10-minute bucket
    /// (sync's meaning, #684).
    pub current: bool,
    /// Of this server's observed buckets, those in which its offer was
    /// current.
    pub present_observed: u16,
}

/// A decrypted channel message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub plaintext: Vec<u8>,
    /// False: sealed under a rotation authority doesn't accept; show it as
    /// untrusted, never as a normal message.
    pub accepted: bool,
}

/// T17 (S3/S4): a secret a rotation replaced, kept for reading its frozen
/// prefix: `R`'s causal past plus `R`, control log only, read-only. Never
/// logged.
pub struct PreviousSecret {
    pub secret: Zeroizing<[u8; 32]>,
    /// The rotation's last part record (its causal past holds every part).
    pub replaced_by: records::RecordId,
    /// Kept until then (core clock, ms).
    pub until_ms: u64,
}

/// T17: a sealed secret rotation: the part bodies, in order, and the new
/// secret (zeroized on drop).
pub type SealedSecret = (Vec<Vec<u8>>, Zeroizing<[u8; 32]>);

/// T17: one assembled secret rotation.
pub struct OpenedSecret {
    /// The rotation's ID (every part names it; a later one's `prev`).
    pub rotation: records::RecordId,
    pub epoch: u64,
    /// The rotation it replaces (`None` for epoch 0: the server's first
    /// secret).
    pub prev: Option<records::RecordId>,
    /// Whom it was sealed for.
    pub recipients: BTreeSet<PublicKey>,
    /// Mine, if I'm a recipient. Never logged or put in an event.
    pub secret: Option<Zeroizing<[u8; 32]>>,
}

impl std::fmt::Debug for OpenedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedSecret")
            .field("rotation", &self.rotation)
            .field("epoch", &self.epoch)
            .field("recipients", &self.recipients.len())
            .field("secret", &self.secret.as_ref().map(|_| ".."))
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CipherError {
    /// No group encryption in this build.
    Unavailable,
    /// We hold no key for the channel, or for the message's epoch.
    NoKey,
    /// Removed members still hold the key; a moderator must rotate first.
    RotationRequired,
    /// Malformed or tampered input, or the author didn't hold the key.
    Rejected,
}

/// Stand-in until groupkeys is wired in: never claims a renewal it didn't do,
/// and refuses to encrypt or decrypt.
pub struct PendingGroupKeys;

impl GroupCipher for PendingGroupKeys {
    fn membership_changed(&self, _: ServerId, _: &BTreeSet<PublicKey>) -> CipherOutcome {
        CipherOutcome::Unchanged
    }

    fn encrypt(
        &self,
        _: ServerId,
        _: records::ChannelId,
        _: &[u8],
    ) -> Result<Vec<u8>, CipherError> {
        Err(CipherError::Unavailable)
    }

    fn decrypt(
        &self,
        _: ServerId,
        _: records::ChannelId,
        _: PublicKey,
        _: &[u8],
    ) -> Result<Opened, CipherError> {
        Err(CipherError::Unavailable)
    }

    fn apply_rotation(&self, _: &Record) -> Result<Vec<records::RecordId>, CipherError> {
        Err(CipherError::Unavailable)
    }

    fn set_accepted(&self, _: ServerId, _: &BTreeSet<records::RecordId>) {}
}

/// A shared [`SecretStore`], so the shell can hand in `OsKeychain` and tests a
/// `MemoryStore` they still inspect.
#[derive(Clone)]
pub struct SharedSecrets(pub Arc<dyn SecretStore + Send + Sync>);

impl SecretStore for SharedSecrets {
    fn load(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
        self.0.load(name)
    }

    fn save(&self, name: &str, secret: &[u8]) -> Result<(), StoreError> {
        self.0.save(name, secret)
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        self.0.delete(name)
    }
}

impl std::fmt::Debug for SharedSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedSecrets(..)")
    }
}

/// Everything a [`crate::Core`] is plugged into.
pub struct Ports {
    pub secrets: Arc<dyn SecretStore + Send + Sync>,
    pub network: Arc<dyn Network>,
    pub events: Arc<dyn EventSink>,
    pub clock: Arc<dyn Clock>,
    pub cipher: Arc<dyn GroupCipher>,
}

/// Who of a server is online, and which of them over a direct connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    pub online: BTreeSet<PublicKey>,
    pub direct: BTreeSet<PublicKey>,
}
