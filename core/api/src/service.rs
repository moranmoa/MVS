//! The core: `CoreCommands` from `ui/src/core/api.ts`, one method each.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use authority::{Action, Cut};
use groupkeys::MemberSecret;
use identity::{PhraseError, RecoveryPhrase, Vault, VaultError, VaultState};
use rand_core::{OsRng, RngCore};
use records::{ChannelId, Draft, Kind, PublicKey, Record, RecordId, Scope, ServerId};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::applock;
use crate::avatar;
use crate::backup;
use crate::devicelink::{self, OneTimeKey, Target};
use crate::chat;
use crate::reaction;
use crate::report::{self, Reason, Report};
use crate::db::Db;
use crate::model::{self, GenesisBody, Log, ServerView};
use crate::ports::{CipherError, DeviceLinkAddr, DeviceLinkError, DeviceLinkInbound, GroupCipher, Network, Ports, Reach, SharedSecrets};
use crate::recovery;
use crate::rekey::JoinBucket;
use crate::types::*;
use crate::update::Updates;
use crate::typing::{self, TypingNet};
use crate::voice::{self, VoiceNet};
use updater::client::UpdateEvent;

const DEFAULT_STORAGE_LIMIT: u64 = 5 * 1024 * 1024 * 1024;

/// Latency (TL plan, 2026-12-03): a sync round phase that holds the core
/// lock longer than this is logged (debug, `mvs::lock`).
const SYNC_LOCK_SLOW_MS: u64 = 500;
/// Latency: a step inside `run` (the member relay check) logged when it
/// holds the lock longer than this.
const SLOW_LOCK_STEP_MS: u64 = 250;
/// GAP-29 RA-5: a personal invite's default lifetime (24 h); authority caps
/// it at 72 h.
const PERSONAL_INVITE_DEFAULT_MS: u64 = 24 * 60 * 60 * 1000;

/// Logs, on drop, a sync round phase that held the core lock for longer
/// than [`SYNC_LOCK_SLOW_MS`]. Durations only.
struct LockHold {
    phase: &'static str,
    since: std::time::Instant,
}

impl Drop for LockHold {
    fn drop(&mut self) {
        let held_ms = self.since.elapsed().as_millis() as u64;
        if held_ms > SYNC_LOCK_SLOW_MS {
            tracing::debug!(target: "mvs::lock", phase = self.phase, held_ms, "sync round held the core lock");
        }
    }
}
const KV_STORAGE_LIMIT: &str = "storage-limit";
const KV_UPDATE_CHANNEL: &str = "update-channel";
/// GAP-6r: `[1]` while relay-only is on. Per device, not per identity: it's
/// about this computer's network.
const KV_RELAY_ONLY: &str = "relay-only";
/// G-51: when this device last set a server's icon, per server (u64 LE ms).
const KV_ICON_SET_PREFIX: &str = "icon-set/";
/// G-51: at most one icon change per server per 10 minutes from this device:
/// every icon (up to 8 KiB) stays in the control log.
const ICON_EVERY_MS: u64 = 10 * 60_000;
/// Device link: "a new device was added" notices not yet acknowledged
/// (`ackDeviceNotice`), as JSON `[at, …]` (ms). Re-announced after each
/// start until acknowledged; the cross-device notice will feed it too.
const KV_DEVICE_NOTICES: &str = "device-notices";
/// At most this many notices are kept, the newest.
const MAX_DEVICE_NOTICES: usize = 32;
/// Member relays (#368, slice 1): `auto`, `on` or `off` (default `auto`);
/// the one-time disclosure seen (`[1]`); the daily cap in MB (u32le).
const KV_MEMBER_RELAY: &str = "member-relay";
const KV_MEMBER_RELAY_SEEN: &str = "member-relay-disclosure-seen";
/// R1b: the port-mapping choice, "on" or "off"; unset until chosen.
const KV_PORT_MAP: &str = "member-relay-port-map";
/// R1b: under "auto", the port-mapping question comes after R1 has found
/// this computer unreachable this long while relaying (owner v2 §1).
const PORT_MAP_ASK_AFTER_MS: u64 = 5 * 60_000;
const KV_MEMBER_RELAY_CAP: &str = "member-relay-cap-mb";
/// Slice 3b: the last verified `memberRelayOff` from the signed `flags.json`.
/// Written only by the update loop; there is no command for it.
const KV_MEMBER_RELAY_GLOBAL_OFF: &str = "member-relay-global-off";
/// G-29: "0" when "Show others when I'm typing" is off; absent is on.
const KV_TYPING_INDICATOR: &str = "typing-indicator";
/// The member relay's daily cap: default and accepted range, in MB.
pub const MEMBER_RELAY_CAP_DEFAULT_MB: u32 = 2_048;
pub const MEMBER_RELAY_CAP_MB: std::ops::RangeInclusive<u32> = 256..=51_200;

/// Fails closed: off only when never set or set to off (`[0]`); any other
/// value is on.
fn relay_only_in(db: &Db) -> CoreResult<bool> {
    Ok(!matches!(db.get(KV_RELAY_ONLY)?.as_deref(), None | Some([0])))
}

/// GAP-6r: the stored relay-only setting in the core database at
/// `db_path`, read before the network starts so the node starts with it.
/// Fails closed: a database that can't be opened or read means on, so an
/// error never starts a relay-only user with direct connections. A fresh
/// data dir (no `core.db` yet) is off: the database is created empty.
pub fn stored_relay_only(db_path: &Path) -> bool {
    match Db::open(Some(db_path)).and_then(|db| relay_only_in(&db)) {
        Ok(on) => on,
        Err(e) => {
            // No path: it names the user's profile folder.
            eprintln!("mvs-core: can't read the relay-only setting ({:?}); starting relay-only", e.code);
            true
        }
    }
}
const KV_RECOVERY_CHALLENGE: &str = "recovery-challenge";
/// Restore servers (#291): my servers as the backup last saw them, server
/// ID (hex) to when this device first listed it. Not secret.
const KV_BACKUP_KNOWN: &str = "backup-known";
/// G-21: per channel, `read/<channel hex>` = the last message read, as
/// JSON `[ts, "<record id hex>"]`. Local only (phase 3 syncs it).
const KV_READ_PREFIX: &str = "read/";
/// #354: a profile change waits to be published (coalesced).
const KV_PROFILE_PENDING: &str = "profile-pending";
/// Profile save (#378): the post limit's next-allowed time (GCRA's
/// theoretical arrival time, u64le ms). Replaces `profile-posted-at`.
const KV_PROFILE_POST_TAT: &str = "profile-post-tat";
/// #359 follow-up: servers whose profile post was refused (JSON hex list).
const KV_PROFILE_RETRY: &str = "profile-retry";
/// Profile posts (Tech Lead, #378): a burst of [`PROFILE_POST_BURST`] at
/// once, so an explicit save goes out right away, then one per this long
/// (later changes coalesce: the latest values go).
pub const PROFILE_POST_EVERY_MS: u64 = 10 * 60_000;
pub const PROFILE_POST_BURST: u64 = 3;
/// Restore servers: a restore still has servers to rejoin from the backup.
const KV_BACKUP_PENDING: &str = "backup-pending";
/// Restore servers: a fingerprint of the server set last backed up, and
/// when it was last put (u64le ms).
const KV_BACKUP_WRITTEN: &str = "backup-written";
const KV_BACKUP_PUT_AT: &str = "backup-put-at";
/// G-91 phase B: my backup buddies (JSON [`Buddies`]) and when each
/// co-member was last seen online (JSON hex key -> ms).
const KV_BACKUP_BUDDIES: &str = "backup-buddies";
const KV_MEMBER_SEEN: &str = "member-seen";
/// G-91 phase B: how many co-members hold my backup (design §2), one per
/// owner group (Tech Lead).
pub const BACKUP_BUDDIES: usize = 3;
/// G-91 phase B: how often the buddies are checked (a gone one is
/// replaced at the check after it went).
pub const BUDDY_CHECK_MS: u64 = 10 * 60_000;
/// Restore servers: an unchanged backup is put again this often (design
/// §4), so holders keep it and copies heal.
pub const BACKUP_REPUBLISH_MS: u64 = 24 * 3_600_000;
/// Restore servers: a restore still waiting (no backup found yet, or
/// servers nobody could be reached for) is retried after 1 min, doubling
/// to at most 1 h (Tech Lead); back to 1 min once it's done.
pub const BACKUP_RETRY_FIRST_MS: u64 = 60_000;
pub const BACKUP_RETRY_MAX_MS: u64 = 60 * 60_000;
/// G-91: once the backup is found, the servers still waiting are tried
/// this often (no backup fetch), so each is back within 2 minutes of a
/// member of it being reachable (PO acceptance).
pub const REJOIN_EVERY_MS: u64 = 30_000;

pub struct Config {
    /// `None` keeps everything in memory (tests).
    pub db_path: Option<PathBuf>,
    pub app_version: String,
}

/// What is stored about me, sealed in the local database.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    display_name: String,
    bio: Option<String>,
    avatar_data_url: Option<String>,
    country: String,
    birth_date: String,
    /// The UI language at sign-up; names what this identity creates
    /// (#general). Older profiles and restored identities have none: English.
    #[serde(default)]
    locale: Option<Locale>,
    /// B7 §9 / B13 §3 (decision 18): a birth date that raises my age over an
    /// earlier "not adult" claim counts only from `effective_at`; until
    /// then I count as under 18. `None`: nothing pending.
    #[serde(default)]
    pending_birth_date: Option<PendingBirth>,
    /// #354: the small picture and colour other members see.
    #[serde(default)]
    avatar_small: Option<String>,
    #[serde(default)]
    color: Option<String>,
    /// The birth date is the one my claims were made from: set at sign-up
    /// here, agreeing with a claim a server already holds, or past its 30
    /// days. Turning 18 with a trusted date is just a birthday: no wait.
    /// False after a restore (the date was entered again) until one of
    /// those happens. Profiles saved before this field: trusted.
    #[serde(default = "trusted")]
    birth_date_trusted: bool,
}

fn trusted() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingBirth {
    date: String,
    effective_at: u64,
    /// G-77: a correction (`correctBirthDate`) that raises my age. My
    /// birth date stays the current one until `effective_at`, then becomes
    /// `date`. False: the restore form, where the birth date is already
    /// `date` and I count as at most 17 until then.
    #[serde(default)]
    correction: bool,
    /// G-77: a correction made while a restore-form raise was waiting: I
    /// still count as at most 17 until `effective_at`.
    #[serde(default)]
    capped: bool,
}

/// Decision 18: a raise of the age takes effect this long after it was found.
pub const AGE_RAISE_DELAY_MS: u64 = 30 * 86_400_000;

impl Profile {
    /// A raise is waiting at `now`.
    fn raise_pending(&self, now: u64) -> bool {
        self.pending_birth_date.as_ref().is_some_and(|p| now < p.effective_at)
    }

    /// My age as it counts at `now`: from the birth date, but at most 17
    /// while a restore-form raise is pending (the earlier "not adult" claim
    /// stands). A pending correction counts from the current date.
    fn effective_age(&self, now: u64) -> Option<u32> {
        let age = model::age_on(&self.birth_date, now)?;
        Some(if self.cap_waiting(now) { age.min(17) } else { age })
    }

    /// A restore's cap (at most 17) is still waiting at `now`: a restore-form
    /// pending, or a correction made over one.
    fn cap_waiting(&self, now: u64) -> bool {
        self.raise_pending(now) && self.pending_birth_date.as_ref().is_some_and(|p| !p.correction || p.capped)
    }

    /// G-77: applies a correction already judged as `kind` (never
    /// `too-young`). A raise waits until `effective_at` and keeps a waiting
    /// restore cap. Same or lower: the date at once, but a waiting restore
    /// cap stays until its own time, for the new date, so a lowering can't
    /// lift it (Tech Lead on #512); cancel can't remove it (restore form).
    fn correct(&mut self, kind: AgeCorrectionKind, date: &str, effective_at: u64, now: u64) {
        let cap = self.cap_waiting(now);
        if kind == AgeCorrectionKind::Raise {
            self.pending_birth_date =
                Some(PendingBirth { date: date.to_owned(), effective_at, correction: true, capped: cap });
            return;
        }
        let until = self.pending_birth_date.as_ref().map_or(0, |p| p.effective_at);
        self.birth_date = date.to_owned();
        self.pending_birth_date = cap.then(|| PendingBirth {
            date: date.to_owned(),
            effective_at: until,
            correction: false,
            capped: false,
        });
    }

    /// A pending raise whose 30 days are up takes effect: a correction's
    /// date becomes my birth date. True if it did.
    fn settle(&mut self, now: u64) -> bool {
        match self.pending_birth_date.take() {
            Some(p) if now >= p.effective_at => {
                if p.correction {
                    self.birth_date = p.date;
                }
                self.birth_date_trusted = true;
                true
            }
            other => {
                self.pending_birth_date = other;
                false
            }
        }
    }
}

/// Kept in the store so a restart neither resets the count nor offers new
/// positions (B19 §6). Positions are 1-based. Not secret: they say which
/// words to ask for, not the words.
#[derive(Serialize, Deserialize)]
struct Challenge {
    positions: Vec<usize>,
    failures: u8,
    burned: bool,
}

pub const CHALLENGE_POSITIONS: usize = 3;
pub const MAX_CHECK_FAILURES: u8 = 5;
/// How often the background sync runs without a hint.
pub const SYNC_EVERY: Duration = Duration::from_secs(2);
/// How long a message held for its channel key (the re-key a moderator
/// makes when they read the join) waits before it is marked `failed`.
pub const KEY_PENDING_FOR: Duration = Duration::from_secs(120);
/// How long messages wait for a join re-key (lost-message P1): while
/// current members can't read the channel's key (they just joined), a new
/// message is held until a re-key covers them, so it isn't sealed under a
/// key they never get. Counted per channel from when those members were
/// first seen missing; past it (no moderator online to re-key), messages go
/// out under the current key again, and the joiners can't read those.
pub const JOIN_KEY_WAIT: Duration = Duration::from_secs(20);
/// Provisional IDs of messages held for their key.
pub const KEY_PENDING_PREFIX: &str = "pending-";
/// Messages held for their key per channel at once; more get `not-allowed`.
pub const MAX_KEY_PENDING: usize = 50;
/// A join that found nobody online is retried in the background: first
/// after `JOIN_RETRY_FIRST`, doubling up to `JOIN_RETRY_MAX`, for at most
/// `JOIN_RETRY_FOR` (until then the inviter may still come online).
pub const JOIN_RETRY_FIRST: Duration = Duration::from_secs(2);
pub const JOIN_RETRY_MAX: Duration = Duration::from_secs(30);
pub const JOIN_RETRY_FOR: Duration = Duration::from_secs(10 * 60);
/// Server lifecycle: how long a closed server stays listed, read-only,
/// after its close was received (the Tech Lead's #229 answer).
pub const CLOSED_RETENTION_MS: u64 = 30 * 24 * 3600 * 1000;
/// The shortest wait the sync loop takes for a due join re-key.
pub const REKEY_WAKE_FLOOR: Duration = Duration::from_millis(250);

struct Me {
    /// Held only until the recovery check passes, so the UI can show and
    /// check the words; dropped (zeroized) after. TODO(#31): with the app
    /// lock, re-read from the vault after re-authentication instead.
    phrase: Option<RecoveryPhrase>,
    identity: identity::Identity,
    profile: Profile,
}

impl Me {
    fn key(&self) -> PublicKey {
        self.identity.public_key()
    }
}

/// Device link, the new device's side: the one-time key, until when, and
/// the approving device's key once its Hello came (one session).
struct NewLink {
    key: OneTimeKey,
    expires_at: u64,
    old_pub: Option<[u8; 32]>,
    /// My user said the digits match (`confirmDeviceLink(true)`). Nothing
    /// is applied before: a DHT server that saw the rendezvous could race
    /// the first Hello and send its own seed (Security Lead on #394).
    confirmed: bool,
    /// The opened account, held until `confirmed`.
    held: Option<devicelink::Payload>,
}

/// Device link, the approving device's side, per link: the one-time key
/// (the same for a retry, so the one session stays ours), the attempts, and
/// once a Hello was answered, the address, the new device's key and when
/// it ends.
struct Approval {
    key: OneTimeKey,
    attempts: u32,
    link: Option<(DeviceLinkAddr, [u8; 32])>,
    expires_at: u64,
}

struct Inner {
    db: Db,
    /// The core clock (G-26: the reaction fold skips records from the future).
    clock: Arc<dyn crate::ports::Clock>,
    vault: Vault<SharedSecrets>,
    me: Option<Me>,
    /// The OS keychain failed at startup (QA-20).
    keyring_unavailable: bool,
    /// Member relays: the value last announced (`memberRelay.changed` fires
    /// when it differs). `None` until first worked out.
    member_relay: Option<MemberRelay>,
    /// Slice 3a: the shell says the network is metered (`setMetered`). In
    /// memory only, and fail-closed (SL on #640): metered from every start
    /// until the shell first says otherwise.
    metered: bool,
    /// R1b: the router mapping's state as of the last sync round (the
    /// network is never asked under a command).
    port_map_state: crate::types::PortMapStatus,
    /// R1b: since when (ms) relaying has been on but R1 found us not
    /// reachable, for the one-time ask under "auto".
    unreachable_since: Option<u64>,
    /// R1: whether a member's dial-back confirmed us reachable, as of the
    /// last sync round.
    reachable: bool,
    /// R1b: what the network was last told about mapping.
    port_map_told: Option<bool>,
    /// RR2 (SL): the shell says this device runs on battery (`setOnBattery`).
    /// In memory only, and fails closed: on battery from every start until
    /// the shell says otherwise.
    on_battery: bool,
    /// Device link, the new device: my one link.
    device_link: Option<NewLink>,
    /// Device link, the approving device: by link (the QR's key or the
    /// code's rendezvous), with the one in progress.
    approvals: HashMap<[u8; 32], Approval>,
    approving: Option<[u8; 32]>,
    /// Loaded on first use per server, then kept current record by record.
    logs: HashMap<ServerId, Log>,
    /// Messages already announced to the UI, per server, with what was
    /// announced (edit time, deleted), so sync emits only what is new.
    announced: HashMap<ServerId, HashMap<RecordId, Announced>>,
    /// For my messages' send state (B6).
    net: Arc<dyn Network>,
    /// The online members last reported per server (M2).
    presence_seen: HashMap<ServerId, Reach>,
    /// G-91: when each co-member was last seen online (core clock), for
    /// picking backup buddies; persisted with each buddy check.
    member_seen: HashMap<PublicKey, u64>,
    /// Who each channel was last keyed for by our own rotation, so a
    /// moderator re-keys when members join (in memory: once after a restart).
    keyed_for: HashMap<(ServerId, ChannelId), BTreeSet<PublicKey>>,
    /// Join re-key tokens per server (GAP-8, `rekey`), and the servers
    /// whose joiners wait for the next token.
    join_buckets: HashMap<ServerId, JoinBucket>,
    join_waiting: BTreeSet<ServerId>,
    /// Voice calls: mine, and who is in which call.
    calls: voice::Calls,
    /// G-29: who is typing, what I sent, the replay cache. Never stored.
    typing: typing::Typing,
    /// A required update (RU1): `Some` once an accepted manifest revoked
    /// this version, for the rest of the process. Inside, the newer version
    /// on offer. While set, the core signs nothing and syncs nothing.
    update_required: Option<Option<String>>,
    /// The launch gate (always-required-update.md §2): `Some` while the
    /// launch check runs or past its grace. Held like RU1: nothing signed,
    /// nothing synced, and the network not even started.
    update_hold: Option<UpdateHold>,
    /// G-53r-2 (TL, SL): rotations this core didn't move to because their
    /// `replaces` named no secret it held before them. Their count is in
    /// `exportDiagnostics`; nothing else about them is kept or logged.
    rotations_ignored: HashSet<RecordId>,
    /// G-48: delivers report boxes (sync); `None` without a network.
    report_net: Option<Arc<dyn crate::report::ReportNet>>,
    /// G-48: reports kept per server ([`MAX_STORED_REPORTS`]; lower only in
    /// tests, feature `test-hooks`).
    report_store_cap: usize,
    /// Messages written before their channel key reached me (a member who
    /// just joined), oldest first: sent by the sync loop when it comes.
    /// In memory only (never the plain text on disk): lost on restart.
    key_pending: Vec<KeyPending>,
    /// Channels whose current key some members can't read, and since when
    /// (ms), for [`JOIN_KEY_WAIT`]. One entry per channel at most; dropped
    /// once nobody is missing.
    /// Who was missing then: a new joiner (someone not in that set) starts
    /// a wait of its own (dev-identity on #517).
    join_key_wait: HashMap<(ServerId, ChannelId), (BTreeSet<PublicKey>, u64)>,
    /// LM-2: accepted Joins of others this process has applied, and what
    /// it re-sealed for each ([`Inner::reseal_for_joins`]). No plain text:
    /// the text is re-read from the log when sealing.
    reseal: HashMap<(ServerId, RecordId), Reseal>,
    /// LM-2: Joins whose re-seal window is over (bounded: cleared when
    /// full; a cleared Join only finds messages it already covers).
    reseal_done: HashSet<RecordId>,
    /// LM-2: when my last re-seals went out (ms), for the per-author rate.
    reseal_sent: std::collections::VecDeque<u64>,
    /// B7-k K2: servers whose `adult-keys-outdated` notice was sent; cleared
    /// once every member posts the cap, so it comes again if it reopens.
    adult_keys_warned: HashSet<ServerId>,
    /// The detector: servers where a current member wrote a record of a
    /// kind this version doesn't know (`ServerSummary.updateNeeded`). In
    /// memory only, so a restart (after an update) clears it.
    update_needed: BTreeSet<ServerId>,
    /// Relay health (#663): the last tick's snapshot per server, the tick it
    /// was taken on, and whether I could see it then (staff). In memory.
    relay_health: HashMap<ServerId, crate::relay_health::RelayHealth>,
    relay_tick: Option<u64>,
    relay_staff: HashMap<ServerId, bool>,
    /// T17: whether this core writes secret rotations. Off until the release
    /// that requires updating (Tech Lead on #592): an older core refuses kind 25
    /// and stalls on the rest of the control log.
    write_secret_rotation: bool,
}

/// A message held for its channel key (`Core::send_message`).
/// LM-2: one accepted Join of someone else, as this core handles it.
struct Reseal {
    /// When this core first applied it (ms, my clock).
    applied_at: u64,
    /// Who joined.
    joiner: PublicKey,
    /// My messages already re-sealed for it.
    sealed: HashSet<RecordId>,
    /// Re-seals per channel, against [`RESEAL_PER_CHANNEL`].
    per_channel: HashMap<ChannelId, usize>,
}

/// LM-2 (SL and TL): a message is re-sealed for a joiner only if its `ts`
/// is at most this long before the Join's `ts`: an honest joiner sees
/// about this much of propagation slack, never older history (D30).
const RESEAL_BEFORE_JOIN_MS: u64 = 60_000;
/// LM-2: and only if I sent it at most this long before I applied the
/// Join: a backdated `Join.ts` exposes at most this much.
const RESEAL_SENT_WITHIN_MS: u64 = 600_000;
/// LM-2: at most this many re-seals per channel per Join.
const RESEAL_PER_CHANNEL: usize = 50;
/// LM-2: at most this many re-seals a minute, all Joins together.
const RESEAL_PER_MINUTE: usize = 100;
/// LM-2: finished Joins remembered before the set starts over.
const RESEAL_DONE_MAX: usize = 4096;

struct KeyPending {
    /// Provisional, `pending-` + 16 random hex: never a record ID.
    id: String,
    server: ServerId,
    channel: ChannelId,
    author: PublicKey,
    body: Zeroizing<String>,
    created_at: u64,
    failed: bool,
}

impl KeyPending {
    fn message(&self, index: usize) -> Message {
        Message {
            id: self.id.clone(),
            channel_id: model::hex_id(self.channel.as_bytes()),
            index,
            author_id: model::hex_id(self.author.as_bytes()),
            body: self.body.as_str().to_owned(),
            created_at: self.created_at,
            edited_at: None,
            deleted: None,
            send_state: Some(if self.failed { SendState::Failed } else { SendState::Pending }),
            replaces: None,
            mentions: None,
            mentions_me: None,
            reactions: None,
            unreadable: None,
        }
    }
}

pub struct Core {
    inner: Mutex<Inner>,
    ports: Ports,
    app_version: String,
    /// In-app update; `None` unless `--update-root` (see `with_updates`).
    updates: Option<Arc<Updates>>,
    /// Joins that found nobody online yet, by link: retried by `sync_now`.
    pending_joins: Mutex<HashMap<String, PendingJoin>>,
    /// Where `core.db` lives (`None` in memory): sign-out leaves its wipe
    /// marker beside it.
    db_path: Option<PathBuf>,
    /// Signed out: the shell restarts the core, which finishes the wipe.
    signed_out: AtomicBool,
    /// Restore servers: the first sync round after start backs up (login).
    backup_started: AtomicBool,
    /// Device link: the stored notices were announced since this start.
    notices_announced: AtomicBool,
    /// Restore servers: when the next retry of a pending restore is due and
    /// the wait after it (ms, core clock): 1 min doubling to 1 h, reset
    /// once the restore is done.
    backup_retry: Mutex<(u64, u64)>,
    /// G-91 phase B: when the buddies were last checked (core clock).
    buddies_checked: Mutex<Option<u64>>,
    /// G-91: the restore under way, once its backup is found.
    restore: Mutex<RestoreProgress>,
    /// The app lock is on (`lock_keys` until `unlock_keys`): a restore
    /// waits, holding no server secrets.
    keys_locked: AtomicBool,
    /// G-81: the `voiceFrame` fast path's gate (`voice_media`).
    media: Arc<crate::voice_media::MediaGate>,
    /// G-78: app-lock attempts run one at a time, so the counter can't be
    /// raced past its delay.
    app_lock_gate: Mutex<()>,
    /// The launch gate's hand to mvs-core: whether the network may start.
    net_gate: (Mutex<NetGate>, std::sync::Condvar),
}

/// [`Core::wait_network_release`]'s state.
#[derive(Clone, Copy)]
struct NetGate {
    open: bool,
    stopped: bool,
}

/// G-91: a restore's progress. The backup is fetched until found (with
/// backoff: a holder lookup is slow); after that only the servers still
/// waiting are tried, every [`REJOIN_EVERY_MS`], so each comes back soon
/// after a member of it is reachable (PO: within 2 minutes).
struct RestoreProgress {
    /// Live servers the backup lists (`None` until it's found).
    found: Option<u32>,
    /// Those not back yet: server → its sync secret.
    waiting: BTreeMap<ServerId, Zeroizing<[u8; 32]>>,
    /// What `getServerRestore` answers; announced when it changes.
    status: ServerRestore,
}

impl RestoreProgress {
    fn new(state: ServerRestoreState) -> RestoreProgress {
        RestoreProgress { found: None, waiting: BTreeMap::new(), status: ServerRestore { state, found: 0, waiting: 0 } }
    }
}

/// G-91 phase B: my backup buddies, as stored.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buddies {
    /// When this set was picked (core clock, ms).
    picked_at: u64,
    list: Vec<Buddy>,
}

/// One buddy: its identity key and the owner group it was picked
/// through (both hex).
#[derive(Serialize, Deserialize)]
struct Buddy {
    member: String,
    owner: String,
}

struct PendingJoin {
    next: Instant,
    wait: Duration,
    until: Instant,
}

/// Events collected while the lock is held, emitted after it is released.
type Events = Vec<Event>;

/// T17-W1: this release writes `SecretRotation` records; reading them is
/// always on. On since 0.7.0, which ships everything the flip waited for
/// (Tech Lead and Security Lead on #609):
/// - S3/S4 (#702): sync moves to a rotated secret and serves the old one's
///   frozen prefix, so a member offline during a rotation catches up;
/// - S5 (#630): re-issued invites with the owner notice, and the backup and
///   LAN beacon key following the rotation;
/// - a required release: 0.7.0 revokes every earlier version, so a 0.6.0
///   core (which follows the secret but can't move its sync) stops at RU1's
///   "update required" instead of stalling silently.
const WRITE_SECRET_ROTATION: bool = true;

/// T17 (Q2, Security Lead T17-W1): how long the secret a rotation replaced
/// stays, sealed, for reading the old secret's frozen prefix.
pub const PREVIOUS_SECRET_FOR_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// T17 (Security Lead Q1 on #609): how old a leave must be before an admin,
/// not only the owner, rotates for it.
pub const ADMIN_LEAVE_ROTATE_MS: u64 = 24 * 60 * 60 * 1000;
/// T17: the most an admin waits on top, from a hash of its key and the
/// server, so several admins rarely rotate at once.
pub const ADMIN_LEAVE_JITTER_MS: u64 = 6 * 60 * 60 * 1000;

/// G-53r-2: the control-log handle of a server's sync secret (what a
/// `SecretRotation` names in `replaces`). Never logged.
fn control_handle(secret: &[u8; 32]) -> [u8; 32] {
    *sync::ServerSecret::from_bytes(*secret).handle(sync::Scope::Control).as_bytes()
}

/// G-53r-2: one rotation's (author, rotation ID), its `replaces`, and its
/// parts.
type RotationGroup = ((PublicKey, RecordId), [u8; 32], Vec<Record>);

/// G-53r-2 (TL, SL conditions 1 and 2): whether this link's secret, by its
/// control handle, was rotated away for `me`. Then the link no longer works
/// for me, whatever the log says about a kick: the kick and undo logic only
/// judge a log under the current secret.
/// - Only authority-accepted parts count (`secret_rotations`: a forged or
///   voided part never does), in complete rotations that open, grouped by
///   (author, rotation) as `current_secret_rotation` does.
/// - Only the current chain counts: the latest complete rotation in linear
///   order (the one members move to) and the ones it names as `prev`, back
///   to epoch 0. A concurrent rotation that lost names nothing current.
/// - Rotated away: a rotation on that chain names `handle` in `replaces`,
///   and the latest one isn't sealed for me. If it is, I move to it once in
///   (a restore from an older backup, a member offline through it).
/// - A withheld rotation leaves no evidence, and the old secret still opens
///   nothing current.
fn rotated_away(view: &ServerView, cipher: &dyn GroupCipher, me: &PublicKey, handle: &[u8; 32]) -> bool {
    let by_id: HashMap<RecordId, &Record> = view.records.iter().map(|r| (r.id(), r)).collect();
    // (author, rotation) -> its `replaces` and parts, ordered by where each
    // group's latest part sits in linear order.
    let mut groups: Vec<RotationGroup> = Vec::new();
    for record in view.state.secret_rotations.iter().filter_map(|id| by_id.get(id)) {
        let Some(Action::SecretRotation { rotation, replaces, .. }) = Action::from_record(record) else { continue };
        let key = (record.author(), rotation);
        match groups.iter().position(|(k, _, _)| *k == key) {
            Some(at) => {
                let mut group = groups.remove(at);
                group.2.push((*record).clone());
                groups.push(group);
            }
            None => groups.push((key, replaces, vec![(*record).clone()])),
        }
    }
    let opened: Vec<(crate::ports::OpenedSecret, [u8; 32])> = groups
        .iter()
        .filter_map(|(_, replaces, parts)| cipher.open_secret(view.id, parts).ok().map(|o| (o, *replaces)))
        .collect();
    let Some((latest, _)) = opened.last() else { return false };
    if latest.recipients.contains(me) {
        return false;
    }
    // The chain, from the latest back through `prev` (bounded: each step is
    // a different rotation).
    let mut at = opened.last();
    for _ in 0..opened.len() {
        let Some((rotation, replaces)) = at else { break };
        if replaces == handle {
            return true;
        }
        at = rotation.prev.and_then(|prev| opened.iter().rev().find(|(o, _)| o.rotation == prev));
    }
    false
}

/// T17: the rotation whose secret this device moved to, per server.
fn secret_rotation_key(server: ServerId) -> String {
    format!("secret-rotation/{}", hex::encode(server.as_bytes()))
}

/// T17: when this core first saw an accepted `Leave` (core clock, ms), for
/// the admin leave rotation: never the record's own `ts` (Tech Lead on #630).
fn leave_seen_key(server: ServerId, leave: RecordId) -> String {
    format!("leave-seen/{}/{}", hex::encode(server.as_bytes()), hex::encode(leave.as_bytes()))
}

fn vault_error(e: VaultError) -> CoreError {
    match e {
        // QA-20: the OS keychain failed (no Secret Service, locked, denied).
        VaultError::Store(_) => ErrorCode::KeyringUnavailable.into(),
        VaultError::AlreadyExists => ErrorCode::NotAllowed.into(),
        VaultError::NotFound => ErrorCode::NotFound.into(),
        VaultError::RecoveryCheckRequired => ErrorCode::RecoveryCheckRequired.into(),
        // TODO(app lock): commands to unlock and set a passphrase.
        VaultError::Locked | VaultError::WrongPassphrase => ErrorCode::NotAllowed.into(),
        _ => ErrorCode::Internal.into(),
    }
}

/// Beside `core.db`: present from a sign-out until its files are gone.
fn sign_out_marker(db_path: &Path) -> PathBuf {
    db_path.with_file_name("signed-out")
}

/// A sign-out's marker is still there after [`finish_sign_out`]: the
/// keychain couldn't be read, so its files weren't deleted. The network
/// must stay off (the old `node.key`).
pub fn sign_out_pending(db_path: &Path) -> bool {
    sign_out_marker(db_path).exists()
}

/// Sign-out, at the next start, before the database or the network opens.
/// The marker beside `db_path` is an intent; `secret_present` is what the
/// keychain says now (`None`: it can't be read).
/// - No marker: nothing to do.
/// - Marker, secret gone: the sign-out happened. Deletes `core.db` (and its
///   `-wal`/`-shm`) and `sync_dir`, then the marker, and returns true.
/// - Marker, secret still there: the sign-out never deleted it. The intent
///   is cleared and nothing else is touched.
/// - Marker, keychain unreadable: nothing is touched and the marker stays
///   for the next start.
///
/// An error leaves the marker, so the next start tries again; the caller
/// must not start the network on an error (the old `node.key` would link
/// the next identity here to the last one).
pub fn finish_sign_out(
    db_path: &Path,
    sync_dir: &Path,
    secret_present: Option<bool>,
) -> std::io::Result<bool> {
    let marker = sign_out_marker(db_path);
    if !marker.exists() {
        return Ok(false);
    }
    match secret_present {
        None => return Ok(false),
        Some(true) => {
            std::fs::remove_file(marker)?;
            return Ok(false);
        }
        Some(false) => {}
    }
    let gone = |r: std::io::Result<()>| match r {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    gone(std::fs::remove_dir_all(sync_dir))?;
    for suffix in ["", "-wal", "-shm"] {
        let mut name = db_path.as_os_str().to_owned();
        name.push(suffix);
        gone(std::fs::remove_file(PathBuf::from(name)))?;
    }
    std::fs::remove_file(marker)?;
    Ok(true)
}

fn phrase_error(e: PhraseError) -> CoreError {
    let positions = e.positions().into_iter().map(|p| p + 1).collect();
    CoreError { code: ErrorCode::InvalidWords, positions: Some(positions), servers: None }
}

fn parse_user(id: &str) -> CoreResult<PublicKey> {
    model::parse_hex32(id).map(PublicKey::from_bytes).ok_or_else(|| ErrorCode::NotFound.into())
}

/// G-47: where the name known when `user` was blocked is kept. Local only:
/// never in the account backup (`backup_set` holds server secrets only) or
/// `exportDiagnostics` (counts only); `tests/blocked.rs` checks the export.
fn blocked_name_key(user: &PublicKey) -> String {
    format!("blocked-name/{}", model::hex_id(user.as_bytes()))
}

fn parse_server(id: &str) -> CoreResult<ServerId> {
    model::parse_hex32(id).map(ServerId::from_bytes).ok_or_else(|| ErrorCode::NotFound.into())
}

/// A rollout gate (#229, G-26): every current, non-kicked member but `me`
/// has `cap` in their latest profile post (none counts as needing an
/// update).
fn gate_open(view: &ServerView, me: PublicKey, cap: &str) -> bool {
    if cap == model::SERVER_LIFECYCLE_CAP && !model::LIFECYCLE_GATE {
        return true;
    }
    view.lacking(cap, me).is_empty()
}

impl Core {
    pub fn open(config: Config, ports: Ports) -> CoreResult<Core> {
        let db = Db::open(config.db_path.as_deref())?;
        let vault = Vault::new(SharedSecrets(ports.secrets.clone()));
        let mut inner = Inner {
            db,
            clock: ports.clock.clone(),
            vault,
            me: None,
            keyring_unavailable: false,
            member_relay: None,
            metered: true,
            on_battery: true,
            port_map_state: crate::types::PortMapStatus::Off,
            unreachable_since: None,
            reachable: false,
            port_map_told: None,
            device_link: None,
            approvals: HashMap::new(),
            approving: None,
            logs: HashMap::new(),
            announced: HashMap::new(),
            net: ports.network.clone(),
            presence_seen: HashMap::new(),
            member_seen: HashMap::new(),
            keyed_for: HashMap::new(),
            join_buckets: HashMap::new(),
            join_waiting: BTreeSet::new(),
            calls: voice::Calls::default(),
            typing: typing::Typing::default(),
            update_required: None,
            update_hold: None,
            rotations_ignored: HashSet::new(),
            report_net: None,
            report_store_cap: MAX_STORED_REPORTS,
            key_pending: Vec::new(),
            join_key_wait: HashMap::new(),
            reseal: HashMap::new(),
            reseal_done: HashSet::new(),
            reseal_sent: std::collections::VecDeque::new(),
            adult_keys_warned: HashSet::new(),
            update_needed: BTreeSet::new(),
            relay_health: HashMap::new(),
            relay_tick: None,
            relay_staff: HashMap::new(),
            write_secret_rotation: WRITE_SECRET_ROTATION,
        };
        // GAP-6r: the stored relay-only setting, applied before anything
        // else reaches the network.
        let relay_only = relay_only_in(&inner.db)?;
        inner.calls.set_relay_only(relay_only);
        ports.network.set_relay_only(relay_only);
        // QA-20: without a usable keychain the core still starts, and says so
        // (`keyring-unavailable`) instead of crashing or looking empty.
        let state = match inner.vault.state() {
            Ok(state) => Some(state),
            Err(VaultError::Store(e)) => {
                eprintln!("mvs-core: the OS keychain is unavailable: {}", e.0);
                inner.keyring_unavailable = true;
                None
            }
            Err(e) => return Err(vault_error(e)),
        };
        if state == Some(VaultState::Ready) {
            inner.open_stored(&ports)?;
        }
        // The first member relay value: later changes are announced.
        inner.check_member_relay(&ports, &mut Vec::new());
        // G-91: a restore that was still bringing servers back before a
        // restart searches again.
        let restore_state = if inner.db.get(KV_BACKUP_PENDING)?.is_some() {
            ServerRestoreState::Searching
        } else {
            ServerRestoreState::None
        };
        Ok(Core {
            inner: Mutex::new(inner),
            ports,
            app_version: config.app_version,
            updates: None,
            pending_joins: Mutex::default(),
            db_path: config.db_path,
            signed_out: AtomicBool::new(false),
            backup_started: AtomicBool::new(false),
            notices_announced: AtomicBool::new(false),
            backup_retry: Mutex::new((0, BACKUP_RETRY_FIRST_MS)),
            buddies_checked: Mutex::new(None),
            restore: Mutex::new(RestoreProgress::new(restore_state)),
            keys_locked: AtomicBool::new(false),
            media: Arc::default(),
            app_lock_gate: Mutex::new(()),
            net_gate: (Mutex::new(NetGate { open: true, stopped: false }), std::sync::Condvar::new()),
        })
    }

    /// What the app lock and sign-out call: the group cipher drops our
    /// secret and every channel key, and we leave any call. TODO(app lock):
    /// the commands.
    pub fn lock_keys(&self) {
        // G-81 (SL on #556): the frame gate shuts first, whatever leaving
        // the call does, and stays shut until unlock.
        self.media.shut();
        let _ = self.leave_call();
        // Messages held for a key: their text is dropped (zeroized) at lock
        // and sign-out, never kept past them (lost-message P1, SL C3). Each
        // one still listed turns `failed` with no text (`message.updated`),
        // so the UI never shows it as about to be sent (dev-identity on
        // #517). Before the cipher locks: the index needs the count.
        let _ = self.run(|inner, ports, events| {
            let held = std::mem::take(&mut inner.key_pending);
            inner.join_key_wait.clear();
            let mut before: HashMap<ChannelId, usize> = HashMap::new();
            for mut p in held {
                let earlier = before.entry(p.channel).or_default();
                let index = inner.message_count(&*ports.cipher, p.server, p.channel).unwrap_or(0) + *earlier;
                *earlier += 1;
                p.failed = true;
                p.body = Zeroizing::new(String::new());
                events.push(Event::MessageUpdated(p.message(index)));
            }
            Ok(())
        });
        self.ports.cipher.lock();
        self.ports.network.lock();
        self.keys_locked.store(true, Ordering::SeqCst);
        // G-91 (Security Lead on #457): the server secrets a restore took
        // from the backup go too; the backup is fetched again after unlock.
        let mut restore = self.restore.lock().expect("not poisoned");
        restore.found = None;
        restore.waiting.clear();
        drop(restore);
        *self.backup_retry.lock().expect("not poisoned") = (0, BACKUP_RETRY_FIRST_MS);
    }

    /// `signOut({ words } | { withoutWords: true })`: removes this identity
    /// from this computer. The UI first makes sure the user has their
    /// words: `words` must be this identity's 12 words (`invalid-words` for
    /// unknown words, `not-allowed` for another identity's); `withoutWords`
    /// is the explicit "I accept losing this account" path.
    ///
    /// Fail safe, in this order:
    /// 1. the keychain secret is deleted; if that fails nothing changed
    ///    (`keyring-unavailable`) and the identity still opens;
    /// 2. once it's gone, the local database is emptied and a wipe marker
    ///    is written beside it; the next start deletes `core.db` and the
    ///    sync folder (its `node.key` too, so a new identity here gets a
    ///    new peer ID) before opening anything ([`finish_sign_out`]);
    /// 3. the core then exits, and the shell restarts it at "create or
    ///    restore".
    ///
    /// With the secret gone the identity can't come back on its own; a
    /// later failure only leaves data nobody can open, and the marker
    /// retries its deletion at every start.
    pub fn sign_out(&self, words: Option<Vec<String>>, without_words: bool) -> CoreResult<()> {
        {
            let inner = self.lock();
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            match words {
                Some(words) => {
                    let phrase =
                        RecoveryPhrase::parse(&words.join(" ")).map_err(phrase_error)?;
                    if phrase.identity().public_key() != me.key() {
                        return Err(ErrorCode::NotAllowed.into());
                    }
                }
                None if without_words => {}
                None => return Err(ErrorCode::BadRequest.into()),
            }
        }
        // G-81 (SL on #556): the frame gate shuts first, for good.
        self.media.shut();
        let _ = self.leave_call();
        self.pending_joins.lock().expect("not poisoned").clear();
        let mut inner = self.lock();
        // 1. The intent: the marker, before anything is deleted. Without it
        //    a crash could leave the files of a gone identity. It can't be
        //    written: nothing changed.
        let marker = self.db_path.as_deref().map(sign_out_marker);
        if let Some(marker) = &marker {
            if let Err(e) = std::fs::write(marker, b"") {
                eprintln!("mvs-core: the sign-out marker wasn't written: {}", e.kind());
                return Err(ErrorCode::Internal.into());
            }
        }
        // 2. The keychain: the identity is gone once its secret is. If that
        //    fails, the intent is withdrawn and nothing changed. (A marker
        //    that can't be removed is cleared at the next start, since the
        //    secret is still there: `finish_sign_out`.)
        match inner.vault.forget() {
            Ok(true) => {}
            Ok(false) => eprintln!("mvs-core: signed out; the recovery-check marker stays"),
            Err(e) => {
                if let Some(marker) = &marker {
                    let _ = std::fs::remove_file(marker);
                }
                return Err(vault_error(e));
            }
        }
        // 3. Nothing below may stop the sign-out: the identity is gone.
        self.ports.cipher.lock();
        self.ports.network.lock();
        if let Ok(servers) = inner.db.servers() {
            for server in servers {
                self.ports.network.close_server(server);
            }
        }
        if let Err(e) = inner.db.wipe() {
            eprintln!("mvs-core: the database wasn't emptied: {:?}", e.code);
        }
        inner.me = None;
        // Relay health (SL condition 3): sync's presence log goes with the
        // identity, in memory too (dev-sync), and the core's snapshots.
        self.ports.network.clear_relay_presence();
        inner.relay_health.clear();
        inner.relay_staff.clear();
        inner.relay_tick = None;
        inner.logs.clear();
        inner.calls = voice::Calls::default();
        inner.key_pending.clear();
        inner.join_key_wait.clear();
        self.signed_out.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Signed out: the request loop answers this request, then stops, and
    /// the shell restarts the core.
    pub fn signed_out(&self) -> bool {
        self.signed_out.load(Ordering::SeqCst)
    }

    /// After the app lock: the cipher gets our secret back. The next read or
    /// send replays what it lost (see `unlock_cipher`).
    pub fn unlock_keys(&self) {
        self.keys_locked.store(false, Ordering::SeqCst);
        unlock_cipher(&self.ports, self.lock().me.as_ref());
        // Never reopened while a required update or the launch gate holds (RU1).
        if !self.lock().sync_held() {
            self.media.unshut();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("a panic inside the core poisoned its lock")
    }

    fn emit(&self, events: Events) {
        for event in &events {
            self.ports.events.emit(event);
        }
    }

    /// Runs `f` under the lock, then emits what it collected.
    fn run<T>(
        &self,
        f: impl FnOnce(&mut Inner, &Ports, &mut Events) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let mut events = Vec::new();
        let result = {
            let mut inner = self.lock();
            let result = f(&mut inner, &self.ports, &mut events);
            // SL on #715: what a prune or purge deleted leaves the WAL too.
            // Never fails the command; a failed scrub stays pending.
            if let Err(e) = inner.db.scrub() {
                eprintln!("mvs-core: the WAL wasn't checkpointed: {:?}", e.code);
            }
            // Member relays: anything the command changed is announced.
            let started = std::time::Instant::now();
            inner.check_member_relay(&self.ports, &mut events);
            let relay_ms = started.elapsed().as_millis() as u64;
            if relay_ms > SLOW_LOCK_STEP_MS {
                tracing::debug!(target: "mvs::lock", relay_ms, "member relay check held the core lock");
            }
            // G-81: my call changed: the frame gate and the node follow, the
            // gate first (SL on #554).
            if events.iter().any(|e| matches!(e, Event::CallState(_))) {
                self.media.apply(inner.calls.media_call());
            }
            result
        };
        self.emit(events);
        result
    }

    // ---- identity -------------------------------------------------------

    pub fn get_identity(&self) -> CoreResult<Option<Identity>> {
        let mut inner = self.lock();
        inner.recheck_keyring(&self.ports)?;
        inner.me.as_ref().map(|me| inner.identity_json(me)).transpose()
    }

    pub fn create_identity(&self, input: NewIdentityInput) -> CoreResult<CreatedIdentity> {
        self.run(|inner, ports, events| {
            inner.recheck_keyring(ports)?;
            if inner.me.is_some() {
                return Err(ErrorCode::NotAllowed.into());
            }
            let progress = |step, percent| Event::IdentityProgress { step, percent };
            events.push(progress(ProgressStep::Keys, 25));
            let phrase = inner.vault.create().map_err(vault_error)?;
            events.push(progress(ProgressStep::Storage, 55));
            let profile = Profile {
                country: input.country,
                birth_date: input.birth_date,
                locale: Some(input.locale),
                // Entered at sign-up here: my claims come from it.
                birth_date_trusted: true,
                ..Profile::default()
            };
            let me = inner.new_me(phrase, profile)?;
            events.push(progress(ProgressStep::Encryption, 85));
            let phrase = me.phrase.as_ref().ok_or(ErrorCode::Internal)?;
            let words = phrase.words().iter().map(|w| (*w).to_owned()).collect();
            let identity = inner.identity_json(&me)?;
            inner.me = Some(me);
            unlock_cipher(ports, inner.me.as_ref());
            events.push(progress(ProgressStep::Done, 100));
            Ok(CreatedIdentity { identity, words })
        })
    }

    /// The current word check (B19 §6): [`CHALLENGE_POSITIONS`] 1-based
    /// positions, the same until passed or burned. `too-many-attempts`
    /// while burned; `not-allowed` once the check has passed.
    pub fn get_recovery_challenge(&self) -> CoreResult<RecoveryChallenge> {
        let inner = self.lock();
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
        // Already passed: the phrase is gone (see `Me::phrase`).
        me.phrase.as_ref().ok_or(ErrorCode::NotAllowed)?;
        let challenge = match inner.challenge()? {
            Some(c) if c.burned => return Err(ErrorCode::TooManyAttempts.into()),
            Some(c) => c,
            None => {
                let positions = identity::check_positions(CHALLENGE_POSITIONS)
                    .into_iter()
                    .map(|p| p + 1)
                    .collect();
                let fresh = Challenge { positions, failures: 0, burned: false };
                inner.save_challenge(&fresh)?;
                fresh
            }
        };
        Ok(RecoveryChallenge { positions: challenge.positions })
    }

    /// Answers for exactly the current challenge's positions (1-based),
    /// else `not-allowed`. The [`MAX_CHECK_FAILURES`]th failure burns the
    /// challenge and itself rejects with `too-many-attempts`.
    pub fn check_recovery_words(
        &self,
        answers: BTreeMap<usize, String>,
    ) -> CoreResult<RecoveryCheckResult> {
        self.run(|inner, _, events| {
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let phrase = me.phrase.as_ref().ok_or(ErrorCode::NotAllowed)?;
            let mut challenge = inner.challenge()?.ok_or(ErrorCode::NotAllowed)?;
            if challenge.burned {
                return Err(ErrorCode::TooManyAttempts.into());
            }
            if !answers.keys().copied().eq(challenge.positions.iter().copied()) {
                return Err(ErrorCode::NotAllowed.into());
            }
            let wrong: Vec<usize> = answers
                .iter()
                .filter(|(p, w)| !phrase.check_words(&[(*p - 1, w.as_str())]))
                .map(|(p, _)| *p)
                .collect();
            if wrong.is_empty() {
                let answers: Vec<(usize, &str)> =
                    answers.iter().map(|(p, w)| (p - 1, w.as_str())).collect();
                if !inner.vault.confirm_recovery_check(phrase, &answers).map_err(vault_error)? {
                    return Err(ErrorCode::Internal.into());
                }
                inner.db.delete(KV_RECOVERY_CHALLENGE)?;
                inner.me.as_mut().expect("checked above").phrase = None;
                let me = inner.me.as_ref().expect("checked above");
                events.push(Event::IdentityChanged(inner.identity_json(me)?));
                return Ok(RecoveryCheckResult::passed());
            }
            challenge.failures += 1;
            challenge.burned = challenge.failures >= MAX_CHECK_FAILURES;
            inner.save_challenge(&challenge)?;
            if challenge.burned {
                return Err(ErrorCode::TooManyAttempts.into());
            }
            Ok(RecoveryCheckResult::wrong(wrong))
        })
    }

    /// Only before the recovery check passes: one XSS in the UI must not be
    /// able to read the words any time later. Success lifts a burned
    /// challenge (the next one has new positions and a fresh count).
    /// TODO(app lock, #31): OS authentication first (`auth-cancelled`),
    /// and the words again after the check, behind it.
    pub fn get_recovery_words(&self) -> CoreResult<Vec<String>> {
        let inner = self.lock();
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let phrase = me.phrase.as_ref().ok_or(ErrorCode::NotAllowed)?;
        if inner.challenge()?.is_some_and(|c| c.burned) {
            inner.db.delete(KV_RECOVERY_CHALLENGE)?;
        }
        Ok(phrase.words().iter().map(|w| (*w).to_owned()).collect())
    }

    pub fn restore_identity(&self, words: Vec<String>) -> CoreResult<Identity> {
        self.restore_identity_with(words, None)
    }

    /// `restoreIdentity(words, input?)`: the words don't carry the country
    /// or birth date (spec, age §), so the UI asks them again before the
    /// words and passes them here, as `createIdentity` takes them. Without
    /// `input` this device has neither, and a rejoin keeps what my servers
    /// already hold (no age claim from no date).
    pub fn restore_identity_with(
        &self,
        words: Vec<String>,
        input: Option<NewIdentityInput>,
    ) -> CoreResult<Identity> {
        // TODO(backup): the spec restores these from the encrypted identity
        // backup (docs/design, restore servers); until then the UI asks
        // again. The name comes after, from `updateProfile`.
        let profile = match input {
            Some(input) => Profile {
                country: input.country,
                birth_date: input.birth_date,
                locale: Some(input.locale),
                ..Profile::default()
            },
            None => Profile::default(),
        };
        self.restore_with_profile(&words.join(" "), profile)
    }

    /// The restore path: the words into the keychain, `profile` sealed, then
    /// my servers back from my backup (#291). Device link comes here too,
    /// with the profile the approving device sent.
    fn restore_with_profile(&self, words: &str, profile: Profile) -> CoreResult<Identity> {
        let identity = self.run(|inner, ports, _| {
            inner.recheck_keyring(ports)?;
            if inner.me.is_some() {
                return Err(ErrorCode::NotAllowed.into());
            }
            let phrase = RecoveryPhrase::parse(words).map_err(phrase_error)?;
            inner.vault.restore(&phrase).map_err(vault_error)?;
            // Relay health (SL on #684): an identity restored here starts
            // with no presence data of whoever used this device before.
            ports.network.clear_relay_presence();
            inner.db.delete(KV_RECOVERY_CHALLENGE)?;
            let me = inner.new_me(phrase, profile)?;
            let identity = inner.identity_json(&me)?;
            inner.me = Some(me);
            unlock_cipher(ports, inner.me.as_ref());
            Ok(identity)
        })?;
        // Restore servers (#291 phase A): my backup on the network brings
        // my servers back, rejoined as the same member (the #290 path).
        self.lock().db.set(KV_BACKUP_PENDING, b"1")?;
        *self.restore.lock().expect("not poisoned") = RestoreProgress::new(ServerRestoreState::None);
        self.set_restore_status(ServerRestoreState::Searching);
        let done = self.restore_from_backup();
        self.schedule_backup_retry(done);
        Ok(identity)
    }

    /// G-91: `getServerRestore`.
    pub fn get_server_restore(&self) -> ServerRestore {
        self.restore.lock().expect("not poisoned").status
    }

    /// Sets the restore's state (counts from the progress) and announces
    /// `serverRestore.changed` if anything changed.
    fn set_restore_status(&self, state: ServerRestoreState) {
        let changed = {
            let mut progress = self.restore.lock().expect("not poisoned");
            let status = ServerRestore {
                state,
                found: progress.found.unwrap_or(0),
                waiting: progress.waiting.len() as u32,
            };
            let changed = progress.status != status;
            progress.status = status;
            changed.then_some(status)
        };
        if let Some(status) = changed {
            self.emit(vec![Event::ServerRestoreChanged(status)]);
        }
    }

    /// Restore servers (#291 phase A): fetches my backup from the holders,
    /// keeps the newest valid one, and rejoins each live server I don't have
    /// yet as the same member (`Inner::join`: no new join, nothing posted
    /// over what the server holds). A server it lists that no longer has
    /// me as a member isn't entered (a stale backup can't undo a leave or a
    /// kick). Servers nobody can be reached for are tried again (G-91: every
    /// [`REJOIN_EVERY_MS`], without fetching the backup again) until all
    /// are in. Returns whether the restore is done.
    fn restore_from_backup(&self) -> bool {
        let Some(keys) = self.lock().me.as_ref().map(|me| me.identity.backup_keys()) else {
            return true;
        };
        if self.restore.lock().expect("not poisoned").found.is_none() {
            let answers = self.ports.network.fetch_backup(keys.tag());
            // No backup found (yet): try again later.
            let Some(plain) = backup::newest(&keys, &answers) else {
                self.set_restore_status(ServerRestoreState::Searching);
                return false;
            };
            let live: Vec<(ServerId, Zeroizing<[u8; 32]>)> = plain
                .servers
                .iter()
                .filter(|(_, e)| e.live())
                .filter_map(|(id, entry)| {
                    Some((
                        model::parse_hex32(id).map(ServerId::from_bytes)?,
                        model::parse_hex32(&entry.secret).map(Zeroizing::new)?,
                    ))
                })
                .collect();
            let mut progress = self.restore.lock().expect("not poisoned");
            progress.found = Some(live.len() as u32);
            progress.waiting = live.into_iter().collect();
        }
        let tries: Vec<(ServerId, Zeroizing<[u8; 32]>)> = {
            let progress = self.restore.lock().expect("not poisoned");
            progress.waiting.iter().map(|(server, secret)| (*server, secret.clone())).collect()
        };
        for (server, secret) in tries {
            if self.lock().db.has_server(server).unwrap_or(true) {
                self.restore.lock().expect("not poisoned").waiting.remove(&server);
                continue;
            }
            let (fetched, confirmed) = self.open_and_fetch(server, &secret);
            // "Invalid" is final only with evidence in the log (Security Lead
            // on #457): a partial log could otherwise drop a server I'm in.
            // And only on a log a peer that holds the server refreshed (G-53r).
            let me = self.lock().me.as_ref().map(Me::key);
            let judged = confirmed && me.is_some_and(|me| removal_shown(server, me, &fetched));
            let status = self.run(|inner, ports, events| {
                // No invite: a member I still am needs none; anyone else is
                // refused by authority and nothing is stored or sent.
                let none = RecordId::from_bytes([0; 32]);
                inner.join(ports, server, none, &secret, "", fetched, events)
            });
            if restore_settles(&status, judged) {
                self.restore.lock().expect("not poisoned").waiting.remove(&server);
                if !matches!(status, Ok(JoinStatus::Joined { .. })) {
                    let _ = self.close_candidate(server);
                }
            }
        }
        let done = self.restore.lock().expect("not poisoned").waiting.is_empty();
        if done {
            let _ = self.lock().db.delete(KV_BACKUP_PENDING);
        }
        self.set_restore_status(if done { ServerRestoreState::Done } else { ServerRestoreState::Waiting });
        done
    }

    /// After a restore attempt that isn't done: while the backup isn't
    /// found, the next fetch after the current wait, and the wait after
    /// that doubled, at most [`BACKUP_RETRY_MAX_MS`]; once it's found, the
    /// waiting servers again after [`REJOIN_EVERY_MS`]. `done`: back to
    /// [`BACKUP_RETRY_FIRST_MS`].
    fn schedule_backup_retry(&self, done: bool) {
        let now = self.ports.clock.now_ms();
        let found = self.restore.lock().expect("not poisoned").found.is_some();
        let mut retry = self.backup_retry.lock().expect("not poisoned");
        *retry = if done {
            (0, BACKUP_RETRY_FIRST_MS)
        } else if found {
            (now + REJOIN_EVERY_MS, retry.1)
        } else {
            (now + retry.1, (retry.1 * 2).min(BACKUP_RETRY_MAX_MS))
        };
    }

    /// Each sync round: a pending restore is tried again only when its
    /// wait is up (dev-sync on #339: a real holder lookup is slow; G-91:
    /// found servers every [`REJOIN_EVERY_MS`]).
    fn retry_backup_restore(&self) {
        if self.keys_locked.load(Ordering::SeqCst) {
            return;
        }
        if self.lock().db.get(KV_BACKUP_PENDING).ok().flatten().is_none() {
            return;
        }
        let due = self.backup_retry.lock().expect("not poisoned").0 <= self.ports.clock.now_ms();
        if due {
            let done = self.restore_from_backup();
            self.schedule_backup_retry(done);
        }
    }

    /// One backup round (Tech Lead on #317): decide under the lock, fetch
    /// outside it, merge and seal under it, put outside it. Nothing at all
    /// happens on a round with nothing due (`Inner::backup_due`).
    fn backup_round(&self) {
        let now = self.ports.clock.now_ms();
        let login = !self.backup_started.load(Ordering::SeqCst);
        // G-91 phase B: the buddies, checked every BUDDY_CHECK_MS; a new set
        // makes this round write.
        {
            let mut checked = self.buddies_checked.lock().expect("not poisoned");
            if checked.is_none_or(|at| now.saturating_sub(at) >= BUDDY_CHECK_MS) {
                let mut inner = self.lock();
                if inner.me.is_some() {
                    if let Err(e) = inner.buddy_check(now) {
                        eprintln!("mvs-core: the backup buddies weren't checked: {:?}", e.code);
                    }
                    *checked = Some(now);
                }
            }
        }
        let tag = {
            let inner = self.lock();
            match inner.backup_due(now, login) {
                Ok(true) => inner.me.as_ref().map(|me| me.identity.backup_keys().tag()),
                Ok(false) => None,
                Err(e) => {
                    eprintln!("mvs-core: the server backup wasn't checked: {:?}", e.code);
                    None
                }
            }
        };
        let Some(tag) = tag else {
            if login && self.lock().me.is_some() {
                self.backup_started.store(true, Ordering::SeqCst);
            }
            return;
        };
        let answers = self.ports.network.fetch_backup(tag);
        let blob = self.lock().backup_merge(now, &answers);
        match blob {
            Ok(Some(blob)) => {
                self.ports.network.put_backup(tag, &blob);
                // G-91 phase B: and to my buddies (the network re-checks each
                // is a bound current co-member at send time).
                let buddies: Vec<PublicKey> = match self.lock().buddies() {
                    Ok(b) => b.list.iter().filter_map(|b| model::parse_hex32(&b.member)).map(PublicKey::from_bytes).collect(),
                    Err(_) => Vec::new(),
                };
                if !buddies.is_empty() {
                    self.ports.network.put_backup_to(tag, &blob, &buddies);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("mvs-core: the server backup wasn't written: {:?}", e.code),
        }
        self.backup_started.store(true, Ordering::SeqCst);
    }

    pub fn update_profile(&self, input: ProfileInput) -> CoreResult<Identity> {
        self.run(|inner, ports, events| {
            model::check_profile(&input)?;
            // #354: the picture and colour other members see. Absent:
            // unchanged; "": cleared (published as "", so it clears for
            // everyone); otherwise checked strictly.
            let ok = |v: &Option<String>, valid: fn(&str) -> bool| {
                v.as_deref().is_none_or(|s| s.is_empty() || valid(s))
            };
            if !ok(&input.avatar_small, avatar::valid_avatar) || !ok(&input.color, avatar::valid_color) {
                return Err(ErrorCode::BadRequest.into());
            }
            let me = inner.me.as_mut().ok_or(ErrorCode::NotFound)?;
            let name = input.display_name.trim().to_owned();
            let small = input.avatar_small.or_else(|| me.profile.avatar_small.clone());
            let color = input.color.or_else(|| me.profile.color.clone());
            // The whole post must fit a control Post (Tech Lead).
            let authority::Action::Post { text } =
                model::profile_action_with(&name, small.as_deref(), color.as_deref())
            else {
                unreachable!("a profile is a post")
            };
            if text.len() > records::Kind::Post.max_body() {
                return Err(ErrorCode::ProfileTooLarge.into());
            }
            let changed =
                me.profile.display_name != name || me.profile.avatar_small != small || me.profile.color != color;
            me.profile.display_name = name;
            me.profile.bio = input.bio;
            me.profile.avatar_data_url = input.avatar_data_url;
            me.profile.avatar_small = small;
            me.profile.color = color;
            let profile = me.profile.clone();
            let key = *me.identity.storage_key().expose_secret();
            inner.db.save_profile(&key, &serde_json::to_vec(&profile).expect("plain struct"))?;
            // A change goes to every server I'm still in, as a new profile
            // post (the latest wins): at once while the burst lasts, then once
            // per PROFILE_POST_EVERY_MS (coalesced; the pending one survives a
            // restart). The bio and the large picture stay on this device.
            if changed {
                inner.db.set(KV_PROFILE_PENDING, b"1")?;
                inner.flush_profile(ports)?;
                // Profile save (#378, acceptance 7): my row in every server
                // I'm a member of, so each place that shows me updates now.
                // The profile is saved already: a server that fails here is
                // logged, not an error.
                let key = inner.me.as_ref().expect("checked above").key();
                for server in inner.db.servers()? {
                    let row = (|| -> CoreResult<Option<Event>> {
                        if inner.db.closed_at(server)?.is_some() {
                            return Ok(None);
                        }
                        inner.load(server)?;
                        let view = inner.view(server)?;
                        if view.state.closed.is_some() || !view.state.is_member(key) {
                            return Ok(None);
                        }
                        Ok(Some(Event::MembersChanged {
                            server_id: model::hex_id(server.as_bytes()),
                            members: inner.members_json(&view)?,
                        }))
                    })();
                    match row {
                        Ok(event) => events.extend(event),
                        Err(e) => eprintln!("mvs-core: members.changed after a profile save: {:?}", e.code),
                    }
                }
            }
            let identity = inner.identity_json(inner.me.as_ref().expect("checked above"))?;
            events.push(Event::IdentityChanged(identity.clone()));
            Ok(identity)
        })
    }

    // ---- servers ----------------------------------------------------------

    pub fn list_servers(&self) -> CoreResult<Vec<ServerSummary>> {
        let mut inner = self.lock();
        let mut out = Vec::new();
        for id in inner.db.servers()? {
            inner.load(id)?;
            // G-21 and G-24: the server rail's unread dot and mention badge.
            let summary = inner.counted_summary(&*self.ports.cipher, id)?;
            out.push(summary);
        }
        Ok(out)
    }

    pub fn list_channels(&self, server_id: &str) -> CoreResult<Vec<Channel>> {
        let mut inner = self.lock();
        let server = inner.load_mine(parse_server(server_id)?)?;
        let me = inner.me.as_ref().map(Me::key);
        let mut list = inner.view(server)?.channels(me);
        inner.fill_unread(&*self.ports.cipher, server, &mut list)?;
        Ok(list)
    }

    pub fn list_members(&self, server_id: &str) -> CoreResult<Vec<Member>> {
        let mut inner = self.lock();
        let server = inner.load_mine(parse_server(server_id)?)?;
        inner.members_json(&inner.view(server)?)
    }

    pub fn create_server(
        &self,
        name: &str,
        age_restriction: AgeRestriction,
    ) -> CoreResult<ServerSummary> {
        self.run(|inner, ports, events| {
            // RU1: a genesis is signed here, not through `publish_control`.
            inner.may_sign()?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            inner.vault.require_recovery_check(&me.identity).map_err(vault_error)?;
            let name = name.trim();
            if name.is_empty()
                || name.chars().count() > model::MAX_NAME_CHARS
                || !authority::display_text_ok(name)
            {
                return Err(ErrorCode::BadRequest.into());
            }
            let mut nonce = [0u8; records::GENESIS_NONCE_LEN];
            OsRng.fill_bytes(&mut nonce);
            let body = GenesisBody { v: 1, name: name.to_owned(), age_restriction };
            // The genesis and #general (UX-04). #general keeps the derived ID,
            // so peers and sync agree on its log without reading the record.
            let server = ServerId::derive(&me.key(), &nonce);
            let [genesis, general] = authority::sign_new_server(
                me.identity.signing_key(),
                nonce,
                ports.clock.now_ms(),
                &serde_json::to_vec(&body).expect("plain struct"),
                model::default_channel(server),
                model::general_name(me.profile.locale),
            )
            .map_err(|_| ErrorCode::BadRequest)?;
            debug_assert_eq!(genesis.server(), server);
            // The owner is a member from the genesis: the first invite (for
            // the link) and the profile post follow.

            let sign = |seq, deps, action: &Action| {
                authority::sign_control(
                    me.identity.signing_key(),
                    server,
                    seq,
                    deps,
                    ports.clock.now_ms(),
                    action,
                )
                .map_err(|_| CoreError::from(ErrorCode::BadRequest))
            };
            let invite = sign(2, vec![general.id()], &model::FIRST_INVITE)?;
            let profile =
                sign(3, vec![invite.id()], &model::profile_action_with(&me.profile.display_name, me.profile.avatar_small.as_deref(), me.profile.color.as_deref()))?;
            inner.logs.insert(server, Log::new(server, []));
            // GAP-4: a fresh sync secret, sealed, and sync opened with it
            // before anything is published.
            let mut secret = Zeroizing::new([0u8; 32]);
            OsRng.fill_bytes(secret.as_mut());
            inner.save_secret(server, &secret)?;
            ports.network.open_server(server, &secret, &inner.known(server)?);
            for record in [genesis, general, invite, profile] {
                ports.network.publish(&record);
                inner.store(server, record)?;
            }
            if let Some(claim) = inner.age_claim(ports, server)? {
                ports.network.publish(&claim);
                inner.store(server, claim)?;
            }
            inner.db.add_server(server, ports.clock.now_ms())?;
            let summary = inner.summary(server)?;
            events.push(Event::ServerAdded(summary.clone()));
            Ok(summary)
        })
    }

    /// Resolves with the first status; the outcome follows as `join.status`.
    pub fn join_server(&self, link: &str) -> CoreResult<JoinStatus> {
        let link = link.trim().to_owned();
        if crate::invite_link::parse(&link).is_err() {
            return Ok(JoinStatus::Invalid { link });
        }
        let searching = JoinStatus::Searching { link: link.clone() };
        self.ports.events.emit(&Event::JoinStatus(searching.clone()));
        let short = matches!(crate::invite_link::parse(&link), Ok(crate::invite_link::InviteLink::V1 { .. }));
        tracing::info!(target: "mvs::join", short_link = short, "join: started");
        self.log_links("join: links at start");
        let status = self.try_join(&link)?;
        tracing::info!(target: "mvs::join", outcome = join_status_name(&status), "join: first attempt done");
        if matches!(status, JoinStatus::Joined { .. }) {
            // Latency (TL plan, target: first keyed send ≤ 6 s): a sync round
            // now, not at the next tick, so the join re-key is fetched (and a
            // send held for it goes out) as soon as the inviter publishes it.
            self.ports.network.wake();
        }
        if matches!(status, JoinStatus::NobodyOnline { .. }) {
            // The inviter may not be reachable yet: keep trying (`retry_joins`).
            let now = Instant::now();
            let retry = PendingJoin {
                next: now + JOIN_RETRY_FIRST,
                wait: JOIN_RETRY_FIRST,
                until: now + JOIN_RETRY_FOR,
            };
            self.pending_joins.lock().expect("not poisoned").insert(link, retry);
        }
        self.ports.events.emit(&Event::JoinStatus(status));
        Ok(searching)
    }

    /// One attempt, for either link format (`crate::invite_link`).
    fn try_join(&self, link: &str) -> CoreResult<JoinStatus> {
        use crate::invite_link::InviteLink;
        match crate::invite_link::parse(link) {
            Ok(InviteLink::V0 { server, invite, secret }) => {
                // A server closed while we were in it: never opened again.
                if self.lock().db.closed_at(server)?.is_some() {
                    return Ok(JoinStatus::Closed { link: link.to_owned() });
                }
                let (fetched, confirmed) = self.open_and_fetch(server, &secret);
                tracing::info!(target: "mvs::join", records = fetched.len(), confirmed, "join: fetched the server's control log");
                // Latency (TL plan): how long the join waits for the core lock,
                // and how long its core work takes. Durations only.
                let asked = std::time::Instant::now();
                let status = self.run(|inner, ports, events| {
                    let waited = asked.elapsed().as_millis() as u64;
                    tracing::debug!(target: "mvs::join", lock_wait_ms = waited, "join: core lock taken");
                    inner.join(ports, server, invite, &secret, link, fetched, events)
                })?;
                let took = asked.elapsed().as_millis() as u64;
                tracing::debug!(target: "mvs::join", run_ms = took, "join: core work done");
                let status = unconfirmed_removed_retries(status, confirmed);
                if matches!(status, JoinStatus::Removed { .. }) {
                    // Final for me: don't stay subscribed to the server.
                    self.close_candidate(server)?;
                }
                Ok(status)
            }
            Ok(InviteLink::V1 { key, server_prefix }) => self.try_join_short(link, &key, &server_prefix),
            Err(_) => Ok(JoinStatus::Invalid { link: link.to_owned() }),
        }
    }

    /// Opens `server` with its secret and fetches what reachable peers hold;
    /// with whether a peer that holds the server answered (G-53r).
    fn open_and_fetch(&self, server: ServerId, secret: &[u8; 32]) -> (Vec<Record>, bool) {
        // GAP-4: only the secret lets us ask for the server's logs.
        let general = BTreeSet::from([model::default_channel(server)]);
        self.ports.network.open_server(server, secret, &general);
        // Fetch without the lock, so UI commands don't wait on the network.
        let (records, confirmed) = self.ports.network.fetch_fresh(server);
        (records.into_iter().filter(|r| r.server() == server).collect(), confirmed)
    }

    /// T8-02: a short link carries only k and a server-ID prefix. Ask peers
    /// for the envelope under `h`, and try each answer (C3, untrusted):
    /// it must be named `h`, open under k for this prefix, name its own
    /// invite (`names`), and, once the server's control log is in, be
    /// signed by that invite's author (C1). The genesis check against the
    /// full server ID is the join's own. The first answer that joins wins;
    /// a bad one only moves on to the next.
    fn try_join_short(&self, link: &str, key: &[u8; 16], prefix: &[u8; 16]) -> CoreResult<JoinStatus> {
        use crate::crypto::invite::{handle, open, InvitePublication};
        let h = handle(key);
        let mut status = JoinStatus::NobodyOnline { link: link.to_owned() };
        let answers = self.ports.network.fetch_invite(h);
        tracing::info!(target: "mvs::join", answers = answers.len(), "join: asked peers for the invite");
        for answer in answers {
            let Some(publication) = InvitePublication::decode(&answer) else {
                tracing::info!(target: "mvs::join", "join: an answer didn't decode");
                continue;
            };
            if *publication.handle() != h {
                tracing::info!(target: "mvs::join", "join: an answer named another invite");
                continue;
            }
            let Some(opened) = open(key, prefix, publication.envelope()) else {
                tracing::info!(target: "mvs::join", "join: an answer didn't open with this link");
                continue;
            };
            if !publication.names(key, &opened) {
                tracing::info!(target: "mvs::join", "join: an answer didn't name its invite");
                continue;
            }
            let server = opened.server;
            // A server closed while we were in it: never opened again.
            if self.lock().db.closed_at(server)?.is_some() {
                return Ok(JoinStatus::Closed { link: link.to_owned() });
            }
            let (fetched, confirmed) = self.open_and_fetch(server, &opened.secret);
            tracing::info!(target: "mvs::join", records = fetched.len(), confirmed, "join: fetched the server's control log");
            let author = ServerView::build(server, &Log::new(server, fetched.clone()))
                .and_then(|view| view.state.invites.get(&opened.invite).map(|invite| invite.author));
            if !fetched.is_empty() && !author.is_some_and(|author| publication.verify(&author)) {
                tracing::info!(target: "mvs::join", invite_known = author.is_some(), "join: the answer's signature didn't check");
            }
            let joined = if fetched.is_empty() {
                JoinStatus::NobodyOnline { link: link.to_owned() }
            } else if !author.is_some_and(|author| publication.verify(&author)) {
                JoinStatus::Invalid { link: link.to_owned() }
            } else {
                let status = self.run(|inner, ports, events| {
                    inner.join(ports, server, opened.invite, &opened.secret, link, fetched, events)
                })?;
                unconfirmed_removed_retries(status, confirmed)
            };
            match joined {
                JoinStatus::Invalid { .. } | JoinStatus::NobodyOnline { .. } => {
                    // Opened for this answer only (tech lead): don't leave a
                    // candidate a bad answer named subscribed. A real one is
                    // opened again by the next attempt.
                    self.close_candidate(server)?;
                    if !matches!(status, JoinStatus::Invalid { .. }) {
                        status = joined;
                    }
                }
                JoinStatus::Removed { .. } => {
                    // Final for me: don't stay subscribed to the server.
                    self.close_candidate(server)?;
                    return Ok(joined);
                }
                _ => return Ok(joined),
            }
        }
        Ok(status)
    }

    /// Closes a server opened only to try a join, unless I'm in it.
    fn close_candidate(&self, server: ServerId) -> CoreResult<()> {
        if !self.lock().db.has_server(server)? {
            self.ports.network.close_server(server);
        }
        Ok(())
    }

    /// Joins that found nobody online, tried again with backoff until they
    /// get an answer, are cancelled, or `JOIN_RETRY_FOR` runs out. "Nobody
    /// online" again isn't re-announced: the UI still shows the first one.
    fn retry_joins(&self) {
        let now = Instant::now();
        let due: Vec<String> = {
            let mut pending = self.pending_joins.lock().expect("not poisoned");
            pending.retain(|_, p| now < p.until);
            pending.iter().filter(|(_, p)| now >= p.next).map(|(link, _)| link.clone()).collect()
        };
        for link in due {
            self.log_links("join: retrying");
            let status = match self.try_join(&link) {
                Ok(status) => status,
                Err(e) => {
                    eprintln!("mvs-core: retrying a join failed: {:?}", e.code);
                    continue;
                }
            };
            tracing::info!(target: "mvs::join", outcome = join_status_name(&status), "join: retry done");
            let mut pending = self.pending_joins.lock().expect("not poisoned");
            if matches!(status, JoinStatus::NobodyOnline { .. }) {
                if let Some(p) = pending.get_mut(&link) {
                    p.wait = (p.wait * 2).min(JOIN_RETRY_MAX);
                    p.next = Instant::now() + p.wait;
                }
                continue;
            }
            // Cancelled meanwhile: say nothing.
            if pending.remove(&link).is_some() {
                drop(pending);
                self.ports.events.emit(&Event::JoinStatus(status));
            }
        }
    }

    /// The join log's view of the network: how many peers we're connected to
    /// (through the relay or directly). Counts only, never who.
    fn log_links(&self, step: &str) {
        match self.ports.network.link_counts() {
            Some((peers, direct)) => tracing::info!(target: "mvs::join", peers, direct, "{step}"),
            None => tracing::info!(target: "mvs::join", "{step}"),
        }
    }

    /// Stops retrying a join that found nobody online (`retry_joins`).
    pub fn cancel_join(&self, link: &str) -> CoreResult<()> {
        self.pending_joins.lock().expect("not poisoned").remove(link.trim());
        Ok(())
    }

    /// Rust addition (`grantRole`).
    pub fn grant_role(&self, server_id: &str, user_id: &str, role: Role) -> CoreResult<()> {
        let target = parse_user(user_id)?;
        let action = Action::Grant { target, role: role.to_authority() };
        self.control_action(server_id, action)
    }

    /// Rust addition (`revokeRole`): back to plain member.
    pub fn revoke_role(&self, server_id: &str, user_id: &str) -> CoreResult<()> {
        self.control_action(server_id, Action::revoke(parse_user(user_id)?))
    }

    /// Allowed for moderators and up, against anyone ranked lower
    /// (`authority`'s rule; the mock only lets the owner kick).
    pub fn kick_member(&self, server_id: &str, user_id: &str) -> CoreResult<()> {
        self.control_action(server_id, Action::kick(parse_user(user_id)?))
    }

    // ---- server lifecycle (#229, #251) -----------------------------------
    //
    // Every command checks the rollout gate (`update-needed`) before it
    // signs: an older member would refuse the record and stall on every
    // control record after it. Each syncs first, so the gate (and a
    // close's causal past) is as current as the network allows.

    /// `renameServer`: the owner or an admin. The name is trimmed, then must
    /// pass the strict server-name rule (`bad-request`).
    pub fn rename_server(&self, server_id: &str, name: &str) -> CoreResult<ServerSummary> {
        let name = name.trim();
        if !authority::server_name_ok(name) {
            return Err(ErrorCode::BadRequest.into());
        }
        let server = parse_server(server_id)?;
        let _ = self.sync_now();
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Admin)?;
            inner.cap_gate(server, model::SERVER_LIFECYCLE_CAP)?;
            inner.publish_control(ports, server, &Action::ServerEdit { name: name.to_owned() })?;
            let summary = inner.counted_summary(&*ports.cipher, server)?;
            events.push(Event::ServerUpdated(summary.clone()));
            Ok(summary)
        })
    }

    /// G-51 `setServerIcon(serverId, dataUrl | null)`: a still PNG or WebP
    /// of at most 8 KiB and 128 px a side (`avatar::icon_from_data_url`),
    /// or `null` to clear. The owner or an admin; behind `server-meta-v1`;
    /// at most one change per [`ICON_EVERY_MS`] per server from this device
    /// (`rate-limited`), since every icon stays in the control log. The
    /// same icon again signs nothing.
    pub fn set_server_icon(&self, server_id: &str, data_url: Option<&str>) -> CoreResult<ServerSummary> {
        let icon = match data_url {
            None => None,
            Some(url) => Some(crate::avatar::icon_from_data_url(url).ok_or(ErrorCode::BadRequest)?),
        };
        let server = parse_server(server_id)?;
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Admin)?;
            if inner.view(server)?.state.server_icon == icon {
                return inner.counted_summary(&*ports.cipher, server);
            }
            // #700 §3.2: server-meta-v1 no longer blocks (0.7.0 is required;
            // an older core stalls on kinds 23/24 until it updates, and says
            // so). `getUpdateNeeded` keeps it for owners' information.
            let now = ports.clock.now_ms();
            let key = format!("{KV_ICON_SET_PREFIX}{}", model::hex_id(server.as_bytes()));
            // Only setting an image is limited: an admin must be able to
            // remove an offensive or mistaken icon at once, and a clear is
            // 2 bytes (Tech Lead on #555).
            let setting = icon.is_some();
            let last = inner.db.get(&key)?.and_then(|v| v.try_into().ok()).map(u64::from_le_bytes);
            if setting && last.is_some_and(|last| now.saturating_sub(last) < ICON_EVERY_MS) {
                return Err(ErrorCode::RateLimited.into());
            }
            inner.publish_control(ports, server, &Action::ServerIcon { icon })?;
            if setting {
                inner.db.set(&key, &now.to_le_bytes())?;
            }
            let summary = inner.counted_summary(&*ports.cipher, server)?;
            events.push(Event::ServerUpdated(summary.clone()));
            Ok(summary)
        })
    }

    /// G-51 `setServerDescription(serverId, text)`: trimmed; empty clears
    /// it; otherwise `authority::server_description_ok` (`\n` only, at most
    /// 5 lines, 500 code points) or `bad-request`. The owner or an admin;
    /// behind `server-meta-v1`. The same text again signs nothing. Shown as
    /// plain text, never Markdown or links.
    pub fn set_server_description(&self, server_id: &str, text: &str) -> CoreResult<ServerSummary> {
        let text = text.trim();
        if !text.is_empty() && !authority::server_description_ok(text) {
            return Err(ErrorCode::BadRequest.into());
        }
        let server = parse_server(server_id)?;
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Admin)?;
            if inner.view(server)?.state.server_description.as_deref().unwrap_or("") == text {
                return inner.counted_summary(&*ports.cipher, server);
            }
            // #700 §3.2: no server-meta-v1 gate (see `set_server_icon`).
            inner.publish_control(ports, server, &Action::ServerDescription { text: text.to_owned() })?;
            let summary = inner.counted_summary(&*ports.cipher, server)?;
            events.push(Event::ServerUpdated(summary.clone()));
            Ok(summary)
        })
    }

    /// G-52 `setAgeRestriction(serverId, 'none' | '16+' | '18+')`
    /// (`docs/design/server-age-limit.md`): the owner only (`not-allowed`);
    /// `18+` only while my effective age is 18 or more (`too-young`, PO on
    /// #512); behind `lv:1` (`update-needed`: an older core would ignore the
    /// limit and keep keying minors). The current value signs nothing. A
    /// raise to 18+ re-keys every channel for the adult members at once
    /// (Security Lead Q2 on #590); a lowering re-keys forward only, so
    /// nothing written while it was 18+ opens to 16- and 17-year-olds.
    pub fn set_age_restriction(&self, server_id: &str, limit: AgeRestriction) -> CoreResult<ServerSummary> {
        let server = parse_server(server_id)?;
        let _ = self.sync_now();
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Owner)?;
            if inner.view(server)?.age_limit() == limit {
                return inner.counted_summary(&*ports.cipher, server);
            }
            let now = ports.clock.now_ms();
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            if limit == AgeRestriction::Eighteen && me.profile.effective_age(now).is_none_or(|age| age < 18) {
                return Err(ErrorCode::TooYoung.into());
            }
            inner.cap_gate(server, model::LEVEL_CAP)?;
            inner.publish_control(ports, server, &Action::ServerAgeLimit { min: limit.min_age() as u8 })?;
            // The readers changed: re-key now rather than at the next send.
            if inner.rekey(ports, server, events).is_err() {
                events.push(Event::Notice { kind: NoticeKind::RekeyWaiting, server_id: server_id.to_owned() });
            }
            let summary = inner.counted_summary(&*ports.cipher, server)?;
            events.push(Event::ServerUpdated(summary.clone()));
            Ok(summary)
        })
    }

    /// `relayHealth(serverId)` (#663): the last tick's snapshot for the
    /// owner and admins, never a fresh computation (SL: reopening a server
    /// mustn't bypass the fixed tick). `null` for anyone below admin (the
    /// default of SL condition 1), and when no relay data exists (no R1, an
    /// older sync) or no tick has run yet.
    pub fn relay_health(&self, server_id: &str) -> CoreResult<Option<crate::relay_health::RelayHealth>> {
        let server = parse_server(server_id)?;
        let mut inner = self.lock();
        inner.load_mine(server)?;
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        if inner.view(server)?.state.role(me) < authority::Role::Admin {
            return Ok(None);
        }
        Ok(inner.relay_health.get(&server).copied())
    }

    /// G-52 `countAgeAffected(serverId, ageRestriction)`: how many members
    /// other than me a change to `ageRestriction` would lock out: for `18+`,
    /// those without an accepted 18+ claim; 0 otherwise (the app's minimum
    /// is 16). No names. The owner or an admin (`not-allowed`).
    pub fn count_age_affected(&self, server_id: &str, limit: AgeRestriction) -> CoreResult<AgeAffected> {
        let server = parse_server(server_id)?;
        let mut inner = self.lock();
        inner.load_mine(server)?;
        inner.lifecycle_role(server, authority::Role::Admin)?;
        if limit != AgeRestriction::Eighteen {
            return Ok(AgeAffected { count: 0 });
        }
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let view = inner.view(server)?;
        let state = view.state;
        let count = state.members.iter().filter(|m| **m != me && !state.adults.contains(*m)).count();
        Ok(AgeAffected { count: u32::try_from(count).unwrap_or(u32::MAX) })
    }

    /// `leaveServer`: any member but the owner (`not-allowed`; the owner
    /// deletes instead). The `Leave` goes out, so the others re-key; then
    /// the server leaves this device (`server.removed`, `left`). A leaver
    /// isn't banned: a new invite lets them back, as a plain member.
    pub fn leave_server(&self, server_id: &str) -> CoreResult<()> {
        let server = parse_server(server_id)?;
        let _ = self.sync_now();
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
            if inner.view(server)?.state.role(me) == authority::Role::Owner {
                return Err(ErrorCode::NotAllowed.into());
            }
            // Never blocked by the rollout gate (both leads, #261): the
            // signed `Leave` waits in a durable outbox and goes out once the
            // gate opens (`flush_leaves`), retried until a member has it.
            let leave =
                inner.publish_control(ports, server, &Action::Leave { cut: Cut::default() })?;
            inner.db.set_leave(server, &leave)?;
            if inner.cap_gate(server, model::SERVER_LIFECYCLE_CAP).is_ok() {
                ports.network.publish(&leave);
            }
            // Gone from the UI at once; only the sync secret and the control
            // subscription stay, to deliver the `Leave`.
            inner.purge_server(ports, server, RemovedReason::Left, &[], true, events)
        })?;
        self.flush_leaves();
        Ok(())
    }

    /// The leave outbox, once per sync round: each `Leave` not yet
    /// delivered is checked against what reachable peers hold (without the
    /// lock), then dropped, kept, or (re)published (`Inner::flush_leave`).
    fn flush_leaves(&self) {
        let pending = {
            let inner = self.lock();
            let Ok(leaves) = inner.db.leaves() else { return };
            leaves
                .into_iter()
                .filter_map(|(server, leave)| {
                    let secret = inner.secret(server).ok()??;
                    Some((server, leave, secret))
                })
                .collect::<Vec<_>>()
        };
        for (server, leave, secret) in pending {
            self.ports.network.open_server(server, &secret, &BTreeSet::new());
            let fetched: Vec<Record> = self
                .ports
                .network
                .fetch(server)
                .into_iter()
                .filter(|r| r.server() == server && r.scope() == Scope::Control)
                .collect();
            let _ = self.run(|inner, ports, _| inner.flush_leave(ports, server, &leave, fetched));
        }
    }

    /// `getUpdateNeeded`: the members whose latest profile post lacks `cap`
    /// (or who have none), so the UI can say who blocks it
    /// (`update-needed`). No cap: `server-lifecycle-v1` (a rename or a
    /// delete); `"reactions-v1"`: reactions (G-26). Any other name is
    /// `bad-request`. Empty: the gate is open.
    pub fn get_update_needed(&self, server_id: &str, cap: Option<&str>) -> CoreResult<Vec<Id>> {
        let cap = match cap {
            None => model::SERVER_LIFECYCLE_CAP,
            Some(cap) => *model::CAPS.iter().find(|c| **c == cap).ok_or(ErrorCode::BadRequest)?,
        };
        let server = parse_server(server_id)?;
        self.run(|inner, _, _| {
            inner.load_mine(server)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
            let view = inner.view(server)?;
            Ok(view.lacking(cap, me).iter().map(|m| model::hex_id(m.as_bytes())).collect())
        })
    }

    /// `closeServer`: the owner deletes the server for good. Syncs first,
    /// so recent records are in the close's past (only those stay); then
    /// the close goes out and the server is closed here (`server.closed`,
    /// see `close_locally`), as it is for every member when they read it.
    pub fn close_server(&self, server_id: &str) -> CoreResult<()> {
        let server = parse_server(server_id)?;
        let _ = self.sync_now();
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Owner)?;
            inner.cap_gate(server, model::SERVER_LIFECYCLE_CAP)?;
            inner.publish_control(ports, server, &Action::ServerClose)?;
            inner.close_locally(ports, server, events)
        })
    }

    /// B11: the owner creates a channel. `name-taken` if another channel of
    /// the server has the name; `bad-request` for a name authority refuses.
    pub fn create_channel(&self, server_id: &str, name: &str, adult: bool) -> CoreResult<Channel> {
        let name = model::channel_name(name).ok_or(ErrorCode::BadRequest)?;
        let server = parse_server(server_id)?;
        self.check_name_free(server, &name, None)?;
        self.check_may_mark_adult(server, adult)?;
        let mut id = [0u8; 32];
        OsRng.fill_bytes(&mut id);
        let channel = ChannelId::from_bytes(id);
        self.control_action(server_id, Action::ChannelCreate { channel, adult, name })?;
        let json = self.channel_json(server, channel)?;
        self.ports.events.emit(&Event::ChannelAdded(json.clone()));
        Ok(json)
    }

    /// B11: the owner renames a channel or changes its 18+ flag.
    pub fn update_channel(
        &self,
        channel_id: &str,
        name: Option<&str>,
        adult: Option<bool>,
    ) -> CoreResult<Channel> {
        let (server, channel, current) = self.live_channel(channel_id)?;
        let name = match name {
            Some(raw) => model::channel_name(raw).ok_or(ErrorCode::BadRequest)?,
            None => current.name.clone(),
        };
        self.check_name_free(server, &name, Some(channel))?;
        let adult = adult.unwrap_or(current.adult);
        self.check_may_mark_adult(server, adult)?;
        let server_id = model::hex_id(server.as_bytes());
        self.control_action(&server_id, Action::ChannelEdit { channel, adult, name })?;
        let json = self.channel_json(server, channel)?;
        self.ports.events.emit(&Event::ChannelUpdated(json.clone()));
        Ok(json)
    }

    /// G-14 `setChannelTopic(channelId, topic)`: the owner or an admin sets
    /// a channel's topic; an empty one (after trimming) clears it.
    /// `bad-request` unless it is one line of at most 256 code points that
    /// passes the strict name rule; `not-found` for an unknown or deleted
    /// channel; `not-allowed` below admin. Never `update-needed` (#700 §3.2:
    /// `getUpdateNeeded(serverId, "channel-topic-v1")` is information only). The same topic again signs nothing. Never unread, a
    /// mention or a notification: only `channel.updated`.
    pub fn set_channel_topic(&self, channel_id: &str, topic: &str) -> CoreResult<Channel> {
        let topic = authority::channel_topic(topic).ok_or(ErrorCode::BadRequest)?;
        let topic = topic.as_str();
        let (server, channel, _) = self.live_channel(channel_id)?;
        let unchanged = {
            let mut inner = self.lock();
            inner.load_mine(server)?;
            inner.lifecycle_role(server, authority::Role::Admin)?;
            // #700 §3.2: channel-topic-v1 no longer blocks (as server-meta-v1).
            let current = inner.view(server)?.state.topics.get(&channel).cloned();
            current.as_deref().unwrap_or("") == topic
        };
        if !unchanged {
            let server_id = model::hex_id(server.as_bytes());
            let action = Action::ChannelTopic { channel, topic: topic.to_owned() };
            self.control_action(&server_id, action)?;
        }
        let json = self.channel_json(server, channel)?;
        if !unchanged {
            self.ports.events.emit(&Event::ChannelUpdated(json.clone()));
        }
        Ok(json)
    }

    /// G-11 `moveChannel(serverId, channelId, before?, after?)`: owner and
    /// admin only (`not-allowed`). Puts the channel right before `before`,
    /// or right after `after`, or last with neither; both must agree (the
    /// two neighbours of one gap), else `bad-request`, as for a neighbour
    /// that isn't a live channel of the server. One signed channel-order
    /// post: a key between the new neighbours', or, when a neighbour has no
    /// key yet or the key would pass 32 characters, keys for every channel
    /// in the new order (a rebalance). Returns the channels in order, and
    /// emits `channel.updated` for each one whose position changed.
    pub fn move_channel(
        &self,
        server_id: &str,
        channel_id: &str,
        before: Option<&str>,
        after: Option<&str>,
    ) -> CoreResult<Vec<Channel>> {
        let server = parse_server(server_id)?;
        let parse = |id: &str| model::parse_hex32(id).map(ChannelId::from_bytes);
        let channel = parse(channel_id).ok_or(ErrorCode::NotFound)?;
        let (moved, positions) = {
            let mut inner = self.lock();
            inner.load_mine(server)?;
            let me = inner.me.as_ref().map(Me::key).ok_or(ErrorCode::NotFound)?;
            let view = inner.view(server)?;
            if view.state.role(me) < authority::Role::Admin {
                return Err(ErrorCode::NotAllowed.into());
            }
            if !view.state.channels.contains_key(&channel) {
                return Err(ErrorCode::NotFound.into());
            }
            let positions = view.channel_positions();
            let mut order: Vec<ChannelId> = view.ordered_channels();
            order.retain(|c| *c != channel);
            let neighbour = |id: Option<&str>| -> CoreResult<Option<ChannelId>> {
                id.map(|id| {
                    parse(id)
                        .filter(|c| order.contains(c))
                        .ok_or_else(|| CoreError::from(ErrorCode::BadRequest))
                })
                .transpose()
            };
            let (before, after) = (neighbour(before)?, neighbour(after)?);
            let at = match (before, after) {
                (Some(b), Some(a)) => {
                    let b_at = order.iter().position(|c| *c == b).expect("checked");
                    if b_at == 0 || order[b_at - 1] != a {
                        return Err(ErrorCode::BadRequest.into());
                    }
                    b_at
                }
                (Some(b), None) => order.iter().position(|c| *c == b).expect("checked"),
                (None, Some(a)) => order.iter().position(|c| *c == a).expect("checked") + 1,
                (None, None) => order.len(),
            };
            order.insert(at, channel);
            let prev = at.checked_sub(1).map(|i| order[i]);
            let next = order.get(at + 1).copied();
            let key_of = |c: Option<ChannelId>| -> Option<Option<&String>> {
                match c {
                    None => Some(None),
                    Some(c) => positions.get(&c).map(Some),
                }
            };
            let single = match (key_of(prev), key_of(next)) {
                (Some(lo), Some(hi)) if lo.is_none_or(|lo| hi.is_none_or(|hi| lo < hi)) => {
                    let key = model::key_between(lo.map(String::as_str), hi.map(String::as_str));
                    (key.len() <= model::POSITION_MAX).then_some(key)
                }
                _ => None,
            };
            let moved: BTreeMap<ChannelId, String> = match single {
                Some(key) => BTreeMap::from([(channel, key)]),
                None => order.iter().copied().zip(model::spread_keys(order.len())).collect(),
            };
            (moved, positions)
        };
        self.control_action(server_id, model::channel_order_action(&moved))?;
        let list = self.list_channels(server_id)?;
        for json in &list {
            let id = parse(&json.id).expect("own hex");
            if moved.get(&id).is_some_and(|key| positions.get(&id) != Some(key)) {
                self.ports.events.emit(&Event::ChannelUpdated(json.clone()));
            }
        }
        Ok(list)
    }

    /// B11: the owner deletes a channel; never #general (`not-allowed`).
    /// TODO(sync): close its log in sync; until then it is only no longer
    /// opened (the next `open_server` leaves it out).
    pub fn delete_channel(&self, channel_id: &str) -> CoreResult<()> {
        let (server, channel, current) = self.live_channel(channel_id)?;
        if current.general {
            return Err(ErrorCode::NotAllowed.into());
        }
        let server_id = model::hex_id(server.as_bytes());
        self.control_action(&server_id, Action::ChannelDelete { channel })?;
        self.ports.events.emit(&Event::ChannelRemoved {
            server_id,
            channel_id: model::hex_id(channel.as_bytes()),
            name: current.name,
            reason: Some(ChannelRemovedReason::Deleted),
        });
        Ok(())
    }

    fn live_channel(
        &self,
        channel_id: &str,
    ) -> CoreResult<(ServerId, ChannelId, authority::Channel)> {
        let mut inner = self.lock();
        let (server, channel) = inner.find_channel(channel_id)?;
        let view = inner.view(server)?;
        let current = view.state.channels.get(&channel).cloned().ok_or(ErrorCode::NotFound)?;
        Ok((server, channel, current))
    }

    /// An 18+ channel only from someone whose own age claim says 18+: else
    /// they couldn't see the channel they made (B7). `not-allowed` before
    /// anything is signed or sent.
    fn check_may_mark_adult(&self, server: ServerId, adult: bool) -> CoreResult<()> {
        if !adult {
            return Ok(());
        }
        let mut inner = self.lock();
        let server = inner.load_mine(server)?;
        let me = inner.me.as_ref().map(Me::key).ok_or(ErrorCode::NotFound)?;
        if !inner.view(server)?.state.adults.contains(&me) {
            return Err(ErrorCode::NotAllowed.into());
        }
        Ok(())
    }

    fn check_name_free(
        &self,
        server: ServerId,
        name: &str,
        except: Option<ChannelId>,
    ) -> CoreResult<()> {
        let mut inner = self.lock();
        let server = inner.load_mine(server)?;
        let view = inner.view(server)?;
        let taken = view.state.channels.iter().any(|(id, c)| Some(*id) != except && c.name == name);
        if taken {
            return Err(ErrorCode::NameTaken.into());
        }
        Ok(())
    }

    fn channel_json(&self, server: ServerId, channel: ChannelId) -> CoreResult<Channel> {
        let mut inner = self.lock();
        inner.open_sync(&self.ports, server)?;
        let me = inner.me.as_ref().map(Me::key);
        let id = model::hex_id(channel.as_bytes());
        let found = inner.view(server)?.channels(me).into_iter().find(|c| c.id == id);
        let mut json = [found.ok_or(ErrorCode::Internal)?];
        inner.fill_unread(&*self.ports.cipher, server, &mut json)?;
        let [json] = json;
        Ok(json)
    }

    /// G-21 `markRead(channelId)`: everything in the channel now counts as
    /// read (the marker moves to its last message), and `channel.updated`
    /// carries the reset `unreadCount` and no `firstUnreadIndex`, then
    /// `server.updated` with the server's recounted dot and badge. Local only.
    pub fn mark_read(&self, channel_id: &str) -> CoreResult<()> {
        let (server, channel) = {
            let mut inner = self.lock();
            let (server, channel) = inner.find_channel(channel_id)?;
            let shown = inner.shown(&*self.ports.cipher, server, channel)?;
            let last = shown.iter().map(|s| (s.record.ts(), *s.record.id().as_bytes())).max();
            let marker = last.unwrap_or((self.ports.clock.now_ms(), [0; 32]));
            let key = format!("{KV_READ_PREFIX}{}", model::hex_id(channel.as_bytes()));
            let value = serde_json::to_vec(&(marker.0, hex::encode(marker.1))).expect("plain tuple");
            inner.db.set(&key, &value)?;
            (server, channel)
        };
        let json = self.channel_json(server, channel)?;
        self.ports.events.emit(&Event::ChannelUpdated(json));
        // The server rail too: its dot and badge come from all its channels.
        let summary = self.lock().counted_summary(&*self.ports.cipher, server)?;
        self.ports.events.emit(&Event::ServerUpdated(summary));
        Ok(())
    }

    /// Rust addition (`undoKick`, B4 kick-undo): the owner lets a kicked
    /// account back. It isn't made a member: it may join again through an
    /// invite. `not-allowed` for anyone but the owner, or someone not kicked.
    pub fn undo_kick(&self, server_id: &str, user_id: &str) -> CoreResult<()> {
        self.control_action(server_id, Action::Unban { target: parse_user(user_id)? })
    }

    /// Rust addition (`listRemovedMembers`): the owner's list of removed
    /// accounts, with when each was kicked. `not-allowed` for anyone else.
    pub fn list_removed_members(&self, server_id: &str) -> CoreResult<Vec<RemovedMember>> {
        let mut inner = self.lock();
        let server = inner.load_mine(parse_server(server_id)?)?;
        let me = inner.me.as_ref().map(Me::key);
        let view = inner.view(server)?;
        if me != Some(view.owner) {
            return Err(ErrorCode::NotAllowed.into());
        }
        let names = view.display_names();
        let kicked_at: HashMap<RecordId, u64> =
            view.records.iter().map(|r| (r.id(), r.ts())).collect();
        Ok(view
            .state
            .removed
            .iter()
            .filter(|(key, _)| view.state.kicked.contains(key))
            .map(|(key, kick)| RemovedMember {
                id: model::hex_id(key.as_bytes()),
                short_code: model::short_code(key),
                display_name: names.get(key).cloned().unwrap_or_default(),
                removed_at: kicked_at.get(kick).copied().unwrap_or_default(),
            })
            .collect())
    }

    // TODO(records B4):
    // - Kick, Leave and Revoke go out with an empty cut today (`Action::kick`,
    //   `Action::revoke`). B4-4: fill it with up to 64 channel heads, syncing
    //   them first, starting with the channels where the target has records.
    // - When an invite expires, send `RevokeInvite` automatically if we are
    //   its inviter or a moderator and up.
    fn control_action(&self, server_id: &str, action: Action) -> CoreResult<()> {
        self.control_record(server_id, action).map(|_| ())
    }

    /// `control_action`, returning the accepted record's ID.
    fn control_record(&self, server_id: &str, action: Action) -> CoreResult<RecordId> {
        let server = parse_server(server_id)?;
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            if matches!(&action, Action::Kick { target, .. } if *target == me.key()) {
                return Err(ErrorCode::NotAllowed.into());
            }
            let record = inner.publish_control(ports, server, &action)?;
            if matches!(action, Action::Invite { .. } | Action::RevokeInvite { .. }) {
                // The server's link may name another invite now.
                events.push(Event::ServerUpdated(inner.counted_summary(&*ports.cipher, server)?));
                return Ok(record.id());
            }
            let after = inner.view(server)?;
            events.push(Event::MembersChanged {
                server_id: server_id.to_owned(),
                members: inner.members_json(&after)?,
            });
            // M2: removed members must not read what comes next.
            if matches!(action, Action::Kick { .. } | Action::Revoke { .. }) {
                // The kick is stored and sent: a failed re-key must not undo that.
                if inner.rekey(ports, server, events).is_err() {
                    events.push(Event::Notice {
                        kind: NoticeKind::RekeyWaiting,
                        server_id: server_id.to_owned(),
                    });
                }
            }
            // T17 (PO on #557): a kick rotates the server secret at once.
            // The kick stands even if the rotation fails; the sync round
            // retries it.
            if matches!(action, Action::Kick { .. }) {
                if let Err(e) = inner.apply_secret_rotation(ports, server, events) {
                    eprintln!("mvs-core: the server secret wasn't rotated after a kick: {:?}", e.code);
                }
            }
            Ok(record.id())
        })
    }

    // ---- voice ------------------------------------------------------------

    /// Voice: sync's voice transport (piece A). Without one, `joinCall`
    /// answers `not-implemented`.
    /// G-81: the sidecar reader's handle for `voiceFrame` (`voice_media`):
    /// never takes the core's lock.
    pub fn voice_frames(&self) -> crate::VoiceFrames {
        crate::VoiceFrames(self.media.clone())
    }

    /// G-81 `--voice-p2p` (the shell's flag, off by default): calls run over
    /// libp2p, so relay-only no longer refuses or ends them.
    pub fn set_voice_p2p(&self, on: bool) {
        self.lock().calls.set_voice_p2p(on);
    }

    pub fn set_voice(&self, net: Arc<dyn VoiceNet>) {
        self.media.set_net(net.clone());
        self.lock().calls.set_net(net);
    }

    /// In a call: `applyUpdate` refuses.
    pub fn in_call(&self) -> bool {
        self.lock().calls.in_call()
    }

    /// `joinCall(roomId)`: a live voice room of one of my servers; leaves
    /// any other call first. A text channel answers `not-allowed`, an
    /// unknown or gone room `not-found`.
    pub fn join_call(&self, room_id: &str) -> CoreResult<CallState> {
        let room =
            model::parse_hex32(room_id).map(ChannelId::from_bytes).ok_or(ErrorCode::NotFound)?;
        self.voice(|calls, ctx, inner| {
            let server = match calls.room_server(room) {
                Some(server) if inner.db.has_server(server)? => server,
                _ => {
                    inner.channel_server(room)?;
                    return Err(ErrorCode::NotAllowed.into());
                }
            };
            calls.join(ctx, inner, server, room)
        })
    }

    /// `createVoiceRoom(serverId)`: a new room with me as its master, and
    /// me in it (leaving any other call first). `room-cap` at 10 live rooms.
    pub fn create_voice_room(&self, server_id: &str) -> CoreResult<CallState> {
        let server = parse_server(server_id)?;
        self.voice(|calls, ctx, inner| {
            if !inner.db.has_server(server)? {
                return Err(ErrorCode::NotFound.into());
            }
            calls.create(ctx, inner, server)
        })
    }

    /// `listVoiceRooms(serverId)`: the server's live rooms, oldest first.
    /// `not-found` for a server I don't have, `not-allowed` if I'm not a
    /// member (or kicked).
    pub fn list_voice_rooms(&self, server_id: &str) -> CoreResult<Vec<VoiceRoom>> {
        let server = parse_server(server_id)?;
        self.voice(|calls, ctx, inner| {
            if !inner.db.has_server(server)? {
                return Err(ErrorCode::NotFound.into());
            }
            let me = PublicKey::from_bytes(ctx.key.verifying_key().to_bytes());
            if !voice::Members::may_call(inner, me, server) {
                return Err(ErrorCode::NotAllowed.into());
            }
            Ok(calls.list(ctx, inner, server))
        })
    }

    /// `editVoiceRoom(roomId, name?, limit?)`: by the room's master (applied
    /// now) or the server owner (sent to the master). `name: ""` restores
    /// the default.
    pub fn edit_voice_room(&self, room_id: &str, name: Option<String>, limit: Option<u8>) -> CoreResult<()> {
        let room =
            model::parse_hex32(room_id).map(ChannelId::from_bytes).ok_or(ErrorCode::NotFound)?;
        self.voice(|calls, ctx, inner| calls.edit(ctx, inner, room, name, limit))
    }

    /// `leaveCall`: idempotent.
    /// G-81: a voice frame the node passed (gate, caps, sequence): out as
    /// `voice.frame`, only while it is still my call (a frame overtaking
    /// `leaveCall` is a no-op). Never takes the core's lock.
    pub fn voice_media_frame(&self, from: PublicKey, frame: sync::VoiceFrame) {
        if self.media.current() != Some(frame.call_id) {
            return;
        }
        use base64::Engine as _;
        self.ports.events.emit(&Event::VoiceFrame {
            call_id: hex::encode(frame.call_id),
            from: model::hex_id(from.as_bytes()),
            seq: frame.seq,
            ts: frame.ts,
            data: base64::engine::general_purpose::STANDARD.encode(&frame.opus),
        });
    }

    /// G-81: how my frames reach `peer` changed (`CallParticipant.path`).
    pub fn voice_media_path(&self, peer: PublicKey, path: sync::VoicePath) {
        let kind = match path {
            sync::VoicePath::Lan => VoicePathKind::Lan,
            sync::VoicePath::Direct => VoicePathKind::Direct,
            sync::VoicePath::Circuit => VoicePathKind::Circuit,
            sync::VoicePath::MemberCircuit => VoicePathKind::MemberCircuit,
            sync::VoicePath::None => VoicePathKind::None,
        };
        let _ = self.voice(|calls, ctx, _| {
            calls.set_path(ctx, peer, kind);
            Ok(())
        });
    }

    /// G-81 `setCallWebrtcPeers({ identities })`: the call peers the UI has a
    /// live LAN WebRTC connection to. The core sends voice frames over
    /// libp2p to every other participant; the UI can only exclude, never
    /// add targets. At most [`MAX_PARTICIPANTS`]; reset on every new call.
    pub fn set_call_webrtc_peers(&self, identities: &[String]) -> CoreResult<()> {
        if identities.len() > crate::voice::MAX_PARTICIPANTS {
            return Err(ErrorCode::BadRequest.into());
        }
        let peers: HashSet<PublicKey> = identities.iter().map(|id| parse_user(id)).collect::<CoreResult<_>>()?;
        self.voice(|calls, ctx, _| {
            calls.set_webrtc_peers(ctx, peers);
            Ok(())
        })
    }

    pub fn leave_call(&self) -> CoreResult<()> {
        if !self.in_call() {
            return Ok(());
        }
        self.voice(|calls, ctx, inner| {
            calls.leave(ctx, inner);
            Ok(())
        })
    }

    /// `setMuted`: `not-allowed` outside a call.
    pub fn set_muted(&self, muted: bool) -> CoreResult<()> {
        self.voice(|calls, ctx, inner| calls.set_muted(ctx, inner, muted))
    }

    /// G-84b `setDeafened`: shown to the others in my call (with mute).
    pub fn set_deafened(&self, deafened: bool) -> CoreResult<()> {
        self.voice(|calls, ctx, inner| calls.set_deafened(ctx, inner, deafened))
    }

    /// `sendSignal`: to a participant of my call.
    pub fn send_signal(&self, to: &str, kind: SignalKind, payload: String) -> CoreResult<()> {
        let to = parse_user(to)?;
        self.voice(|calls, ctx, _| calls.send_signal(ctx, to, kind, payload))
    }

    // ---- typing (G-29) ----------------------------------------------------

    /// G-29: sync's typing transport. Without one, nothing is sent.
    pub fn set_typing_net(&self, net: Arc<dyn TypingNet>) {
        self.lock().typing.set_net(net);
    }

    /// `setTyping(channelId, on)`: `true` while typing (sent at once, then
    /// at most every 3 s), `false` on send or clear (`off` once; `off` also
    /// goes 4 s after the last `true`). Nothing is sent with the setting
    /// off. `not-found`: no channel I can see; `not-allowed`: I can't post
    /// there now.
    pub fn set_typing(&self, channel_id: &str, on: bool) -> CoreResult<()> {
        self.run(|inner, ports, _| {
            let (server, channel) = inner.find_channel(channel_id)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
            if !inner.may_type(me, server, channel) {
                return Err(ErrorCode::NotAllowed.into());
            }
            if !inner.typing_indicator() {
                return Ok(());
            }
            let now = ports.clock.now_ms();
            let send =
                if on { inner.typing.typing(server, channel, now) } else { inner.typing.stopped(channel) };
            inner.send_typing(now, send.into_iter().collect());
            Ok(())
        })
    }

    /// A blob from sync's typing transport; `from` is the identity sync
    /// bound the sending peer to. Anything that doesn't check out (see
    /// `typing`) is dropped quietly.
    pub fn typing_received(&self, from: Option<PublicKey>, blob: &[u8]) {
        let _ = self.run(|inner, ports, events| {
            let now = ports.clock.now_ms();
            let Some(opened) = typing::open(blob, now) else { return Ok(()) };
            let me = inner.me.as_ref().map(Me::key);
            // My own other computers aren't shown as typing.
            if from != Some(opened.from) || me == Some(opened.from) {
                return Ok(());
            }
            if !inner.may_type(opened.from, opened.server, opened.channel)
                || !inner.visible(opened.server)?.contains(&opened.channel)
                || !inner.typing.fresh(opened.nonce, now)
            {
                return Ok(());
            }
            inner.typing.heard(opened.from, opened.channel, opened.on, now);
            inner.typing_events(events);
            Ok(())
        });
    }

    /// G-29 timers: `off` for my idle channels, and typers past 6 s
    /// dropped. Called about every second.
    pub fn typing_tick(&self) {
        let _ = self.run(|inner, ports, events| {
            let now = ports.clock.now_ms();
            let sends = inner.typing.tick(now);
            inner.send_typing(now, sends);
            inner.typing_events(events);
            Ok(())
        });
    }

    /// `getSettings`: what the core keeps on this device.
    pub fn get_settings(&self) -> CoreResult<CoreSettings> {
        Ok(CoreSettings { typing_indicator: self.lock().typing_indicator() })
    }

    /// `setTypingIndicator(on)`: "Show others when I'm typing" (local).
    /// Turning it off sends `off` wherever I was typing.
    pub fn set_typing_indicator(&self, on: bool) -> CoreResult<()> {
        self.run(|inner, ports, _| {
            inner.db.set(KV_TYPING_INDICATOR, if on { b"1" } else { b"0" })?;
            if !on {
                let sends = inner.typing.stop_all();
                inner.send_typing(ports.clock.now_ms(), sends);
            }
            Ok(())
        })
    }

    /// A blob from sync's voice transport; `from` is the identity sync bound
    /// the sending peer to. Anything that doesn't check out is dropped.
    pub fn voice_received(&self, from: Option<PublicKey>, blob: &[u8]) {
        let _ = self.voice(|calls, ctx, inner| {
            calls.received(ctx, inner, from, blob);
            Ok(())
        });
    }

    /// Hellos and timeouts; the sync loop calls it every round.
    pub fn voice_tick(&self) {
        let _ = self.voice(|calls, ctx, inner| {
            calls.tick(ctx, inner);
            Ok(())
        });
    }

    fn voice<T>(
        &self,
        f: impl FnOnce(&mut voice::Calls, &mut voice::Ctx, &mut Inner) -> CoreResult<T>,
    ) -> CoreResult<T> {
        self.run(|inner, ports, events| {
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let key = me.identity.signing_key().clone();
            // Out of `inner` while it answers who may call.
            let mut calls = std::mem::take(&mut inner.calls);
            let mut ctx = voice::Ctx { key: &key, now: ports.clock.now_ms(), events };
            let result = f(&mut calls, &mut ctx, inner);
            inner.calls = calls;
            result
        })
    }

    // ---- invites ------------------------------------------------------------

    /// Rust addition (`createInvite`, #208): a new invite, moderator and up.
    /// `expires_ms`: the last time a join through it is accepted, in the
    /// future; none for never. `max_uses`: none or 0 for unlimited.
    pub fn create_invite(
        &self,
        server_id: &str,
        expires_ms: Option<u64>,
        max_uses: Option<u32>,
    ) -> CoreResult<CreatedInvite> {
        if expires_ms.is_some_and(|at| at <= self.ports.clock.now_ms()) {
            return Err(ErrorCode::BadRequest.into());
        }
        let action = Action::Invite {
            expires_ms: expires_ms.unwrap_or(0),
            max_uses: max_uses.unwrap_or(0),
            for_key: None,
        };
        self.issue_invite(server_id, action)
    }

    /// GAP-29 RA-5 (re-admission, #748): a personal invite that only the
    /// key `user_id` can join through, single-use. `expires_ms`: the last
    /// time a join through it is accepted, in the future and at most 72 h
    /// away; none for 24 h. Moderator and up, like any invite.
    pub fn create_personal_invite(
        &self,
        server_id: &str,
        user_id: &str,
        expires_ms: Option<u64>,
    ) -> CoreResult<CreatedInvite> {
        let for_key = parse_user(user_id)?;
        let now = self.ports.clock.now_ms();
        let expires_ms = expires_ms.unwrap_or(now.saturating_add(PERSONAL_INVITE_DEFAULT_MS));
        if expires_ms <= now || expires_ms - now > authority::PERSONAL_INVITE_MAX_MS {
            return Err(ErrorCode::BadRequest.into());
        }
        self.issue_invite(server_id, Action::Invite { expires_ms, max_uses: 1, for_key: Some(for_key) })
    }

    /// Signs and publishes an invite; its link carries the current secret.
    fn issue_invite(&self, server_id: &str, action: Action) -> CoreResult<CreatedInvite> {
        let Action::Invite { expires_ms, max_uses, .. } = action else {
            return Err(ErrorCode::Internal.into());
        };
        let invite = self.control_record(server_id, action)?;
        let server = parse_server(server_id)?;
        let mut inner = self.lock();
        let secret = inner.secret(server)?.ok_or(ErrorCode::Internal)?;
        let short_link = inner.publish_invite(&self.ports, server, invite, &secret)?;
        Ok(CreatedInvite {
            id: model::hex_id(invite.as_bytes()),
            link: model::invite_link(server, invite, &secret),
            short_link: short_link.as_str().to_owned(),
            expires_at: (expires_ms > 0).then_some(expires_ms),
            max_uses: (max_uses > 0).then_some(max_uses),
        })
    }

    /// Rust addition (`listInvites`, #208): every invite of the server,
    /// oldest first, revoked ones included. Moderator and up.
    pub fn list_invites(&self, server_id: &str) -> CoreResult<Vec<InviteInfo>> {
        let mut inner = self.lock();
        let server = inner.load_mine(parse_server(server_id)?)?;
        let me = inner.me.as_ref().map(Me::key).ok_or(ErrorCode::NotFound)?;
        let view = inner.view(server)?;
        if view.state.role(me) < authority::Role::Moderator {
            return Err(ErrorCode::NotAllowed.into());
        }
        let storage = inner.me.as_ref().map(|me| *me.identity.storage_key().expose_secret());
        let now = self.ports.clock.now_ms();
        let mut out = Vec::new();
        for r in view.records.iter().filter(|r| r.kind() == Kind::Invite) {
            let Some(invite) = view.state.invites.get(&r.id()) else { continue };
            // A short link only while live (S1), and only where its key is.
            let short_link = match (storage, view.live_invite_author(r.id(), now)) {
                (Some(storage), Some(_)) => inner
                    .db
                    .load_invite_key(&storage, server, r.id())?
                    .map(|k| crate::invite_link::encode_v1(&k, &server).as_str().to_owned())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            out.push(InviteInfo {
                id: model::hex_id(r.id().as_bytes()),
                created_by: model::hex_id(invite.author.as_bytes()),
                expires_at: (invite.expires_ms > 0).then_some(invite.expires_ms),
                max_uses: invite.max_uses,
                uses: invite.uses,
                revoked: invite.revoked,
                short_link,
            });
        }
        Ok(out)
    }

    /// Rust addition (`revokeInvite`, #208): its author, or someone ranked
    /// above its author. `not-found` for an unknown or already revoked
    /// invite.
    pub fn revoke_invite(&self, server_id: &str, invite_id: &str) -> CoreResult<()> {
        let invite =
            model::parse_hex32(invite_id).map(RecordId::from_bytes).ok_or(ErrorCode::NotFound)?;
        {
            let mut inner = self.lock();
            let server = inner.load_mine(parse_server(server_id)?)?;
            let view = inner.view(server)?;
            if view.state.invites.get(&invite).is_none_or(|i| i.revoked) {
                return Err(ErrorCode::NotFound.into());
            }
        }
        self.control_action(server_id, Action::RevokeInvite { invite })?;
        // S1: its short link stops being served at once.
        let mut inner = self.lock();
        inner.refresh_invites(&self.ports, parse_server(server_id)?)
    }

    // ---- messages ---------------------------------------------------------
    //
    // TODO(chat): replies, edit, delete, retry; channels other than the
    // default one; auth_deps that always include our latest control heads
    // (today: up to MAX_AUTH_DEPS of the current heads).

    /// Seals `body` for the channel's members and sends it. The first
    /// message of a channel, or the first after a removal, needs a key
    /// rotation: a moderator or above makes one on the way. A plain member
    /// without the key yet (just joined: the moderator's re-key is on its
    /// way) gets the message back at once as `sendState: pending`, with a
    /// provisional `pending-…` ID. The sync loop sends it when the key comes
    /// (`message.updated` carrying `replaces`), or after
    /// [`KEY_PENDING_FOR`] marks it `failed` (`message.updated`, and
    /// `notice: rekey-waiting`). Never a wait on the request thread.
    pub fn send_message(
        &self,
        channel_id: &str,
        body: &str,
        reply_to: Option<&str>,
    ) -> CoreResult<Message> {
        if reply_to.is_some() {
            return Err(ErrorCode::NotImplemented.into());
        }
        if body.trim().is_empty() || !authority::message_text_ok(body) {
            return Err(ErrorCode::BadRequest.into());
        }
        let message = self.run(|inner, ports, events| {
            // RU1: refused before anything else, nothing sealed or signed.
            inner.may_sign()?;
            let (server, channel) = inner.find_channel(channel_id)?;
            // G-29: a send ends my typing there (`off` once, if `on` went out).
            let stop = inner.typing.stopped(channel);
            inner.send_typing(ports.clock.now_ms(), stop.into_iter().collect());
            if inner.waits_for_join_key(ports, server, channel)? {
                let message = inner.hold_for_key(ports, server, channel, body)?;
                events.push(Event::MessageAdded(message.clone()));
                return Ok(message);
            }
            let sealed = match inner.seal_with(ports, server, channel, body.as_bytes(), false) {
                Ok(sealed) => sealed,
                Err(e) if e.code == ErrorCode::NotAllowed && inner.awaiting_key(server)? => {
                    let message = inner.hold_for_key(ports, server, channel, body)?;
                    events.push(Event::MessageAdded(message.clone()));
                    return Ok(message);
                }
                Err(e) => return Err(e),
            };
            let record =
                inner.sign_in_channel(ports, server, channel, None, Kind::Message, sealed)?;
            inner.store(server, record.clone())?;
            ports.network.publish(&record);
            let message = inner.message(&*ports.cipher, server, channel, record.id())?;
            events.push(Event::MessageAdded(message.clone()));
            Ok(message)
        })?;
        if message.send_state == Some(SendState::Pending) && message.id.starts_with(KEY_PENDING_PREFIX) {
            // A round of the background sync now: it brings the re-key in.
            self.ports.network.wake();
        }
        Ok(message)
    }

    /// The author only (authority's rule). The new text is sealed like a
    /// message; the edit names its target in its body and deps.
    pub fn edit_message(&self, message_id: &str, body: &str) -> CoreResult<()> {
        if body.trim().is_empty() || !authority::message_text_ok(body) {
            return Err(ErrorCode::BadRequest.into());
        }
        self.run(|inner, ports, events| {
            let (server, channel, target, _) = inner.find_message(message_id)?;
            inner.refuse_unreadable(&*ports.cipher, server, channel, target)?;
            let sealed = inner.seal(ports, server, channel, body.as_bytes())?;
            let body = [target.as_bytes().as_slice(), &sealed].concat();
            inner.tombstone_or_edit(ports, events, server, channel, target, Kind::MessageEdit, body)
        })
    }

    /// Drops a message held for its key (`pending-…`, pending or failed)
    /// before it was sent: its text is wiped from memory now, and nothing
    /// was ever sent. For "send again" (discard, then a new `sendMessage`)
    /// or dismissing a failed one. `not-found` for any other ID, or one
    /// already sent or discarded.
    pub fn discard_message(&self, message_id: &str) -> CoreResult<()> {
        let mut inner = self.lock();
        let at = inner.key_pending.iter().position(|p| p.id == message_id).ok_or(ErrorCode::NotFound)?;
        inner.key_pending.remove(at);
        Ok(())
    }

    /// The author, or a moderator or above who outranks them. The message
    /// keeps its place as a tombstone (`deleted: true`, no text).
    pub fn delete_message(&self, message_id: &str) -> CoreResult<()> {
        self.run(|inner, ports, events| {
            let (server, channel, target, _) = inner.find_message(message_id)?;
            inner.refuse_unreadable(&*ports.cipher, server, channel, target)?;
            let body = target.as_bytes().to_vec();
            inner.tombstone_or_edit(
                ports,
                events,
                server,
                channel,
                target,
                Kind::MessageDelete,
                body,
            )
        })
    }

    /// G-26: turns my `emoji` on or off under a message, as a sealed
    /// `Reaction` record (`crate::reaction` has the rules every core folds
    /// by). Nothing is signed when it is already so.
    /// - `bad-request`: not an emoji `reaction::normalize` accepts, or an
    ///   11th emoji of mine on this message;
    /// - `not-found`: no such message I can see, or it is deleted;
    /// - `not-allowed`: I may not write in that channel now;
    /// - `rate-limited`: 30 reactions of mine in this channel within a
    ///   minute.
    pub fn react(&self, message_id: &str, emoji: &str, on: bool) -> CoreResult<()> {
        let emoji = reaction::normalize(emoji).ok_or(ErrorCode::BadRequest)?;
        self.run(|inner, ports, events| {
            let (server, channel, target, _) = inner.find_message(message_id)?;
            inner.refuse_unreadable(&*ports.cipher, server, channel, target)?;
            // 18+ channels only with an accepted 18+ claim (B7).
            if !inner.visible(server)?.contains(&channel) {
                return Err(ErrorCode::NotFound.into());
            }
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
            let view = inner.view(server)?;
            if !view.state.is_member(me) || view.is_kicked(&me) || view.state.closed.is_some() {
                return Err(ErrorCode::NotAllowed.into());
            }
            // #700 §3.2: reactions-v1 no longer blocks (an older core stalls
            // the channel on kind 21 until it updates, and says so).
            let cipher = &*ports.cipher;
            let shown = inner.shown(cipher, server, channel)?;
            let live: HashSet<RecordId> =
                shown.iter().filter(|s| !s.deleted).map(|s| s.record.id()).collect();
            if !live.contains(&target) {
                return Err(ErrorCode::NotFound.into());
            }
            let log = inner.logs.get(&server).ok_or(ErrorCode::Internal)?;
            let now = ports.clock.now_ms();
            let folded = chat::reactions(cipher, server, channel, log, &live, now);
            let mine = folded.on.get(&target);
            if mine.is_some_and(|m| m.is_on(&emoji, me)) == on {
                return Ok(());
            }
            if on && mine.is_some_and(|m| m.count_of(me) >= reaction::PER_AUTHOR) {
                return Err(ErrorCode::BadRequest.into());
            }
            // Counted the way every core will count the record I'd sign.
            if folded.gate.near(me) >= reaction::RATE_LIMIT {
                return Err(ErrorCode::RateLimited.into());
            }
            let plaintext =
                reaction::Reaction::encode(target, &emoji, on).ok_or(ErrorCode::BadRequest)?;
            let sealed = inner.seal(ports, server, channel, &plaintext)?;
            // Signed at its effective time, never before its deps: a clock
            // that runs behind the others' must not make every core ignore
            // it as backdated. (Sealing may have added a key rotation.)
            let log = inner.logs.get(&server).ok_or(ErrorCode::Internal)?;
            let deps = chat::channel_deps(log, channel);
            let ts = folded.gate.sign_at(&deps);
            let seq = chat::channel_seq(log, channel, &me);
            let auth = auth_deps(&inner.view(server)?);
            let record =
                inner.sign_channel(server, channel, seq, deps, auth, ts, Kind::Reaction, sealed)?;
            let log = inner.logs.get(&server).ok_or(ErrorCode::Internal)?;
            if !chat::would_accept(log, &record) {
                return Err(ErrorCode::NotAllowed.into());
            }
            inner.store(server, record.clone())?;
            ports.network.publish(&record);
            let message = inner.message(cipher, server, channel, target)?;
            events.push(Event::MessageUpdated(message));
            Ok(())
        })
    }

    /// Sends one of my messages again: the same stored record, never
    /// re-signed (another record would be another message).
    pub fn retry_message(&self, message_id: &str) -> CoreResult<()> {
        let mut inner = self.lock();
        // A pruned message (B6-p) has no record left to send.
        let (_, _, _, record) = inner.find_message(message_id)?;
        let record = record.ok_or(ErrorCode::NotAllowed)?;
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        if record.author() != me {
            return Err(ErrorCode::NotAllowed.into());
        }
        drop(inner);
        self.ports.network.publish(&record);
        Ok(())
    }
    pub fn get_message_count(&self, channel_id: &str) -> CoreResult<usize> {
        let mut inner = self.lock();
        let (server, channel) = inner.find_channel(channel_id)?;
        // Messages held for their key are listed after the stored ones.
        let held = inner.key_pending.iter().filter(|p| p.channel == channel).count();
        Ok(inner.message_count(&*self.ports.cipher, server, channel)? + held)
    }

    /// G-30 `locateMessage(serverId, channelId, messageId)`: the message's
    /// index in `getMessages` order, as of now (a snapshot: a message synced
    /// later can shift it). Local and read-only: no peers, no sync.
    ///
    /// One answer, `not-found`, for everything I can't see, so a link never
    /// confirms that something hidden exists (Security Lead, R1): not a
    /// member, a server or channel I don't have or may not see (an 18+
    /// channel hidden by B7 §4), IDs that don't agree, a message that isn't
    /// here or doesn't open, a message still waiting to send (`pending-…`).
    /// `bad-request` only for an ID that isn't 64 hex. A closed server
    /// answers as its `getMessages` does (its keys go at the close).
    pub fn locate_message(&self, server_id: &str, channel_id: &str, message_id: &str) -> CoreResult<MessageLocation> {
        let not_found = || CoreError::from(ErrorCode::NotFound);
        // Held messages aren't records: not-found, like any other unknown.
        if message_id.starts_with(KEY_PENDING_PREFIX) {
            return Err(not_found());
        }
        let hex = |id: &str| model::parse_hex32(id).ok_or_else(|| CoreError::from(ErrorCode::BadRequest));
        let server = ServerId::from_bytes(hex(server_id)?);
        let channel = ChannelId::from_bytes(hex(channel_id)?);
        let message = RecordId::from_bytes(hex(message_id)?);
        let mut inner = self.lock();
        let me = inner.me.as_ref().map(Me::key).ok_or_else(not_found)?;
        if !inner.db.has_server(server)? {
            return Err(not_found());
        }
        inner.load(server)?;
        if !inner.view(server)?.state.is_member(me) || !inner.visible(server)?.contains(&channel) {
            return Err(not_found());
        }
        let shown = inner.shown(&*self.ports.cipher, server, channel)?;
        let index = shown.iter().position(|s| s.record.id() == message).ok_or_else(not_found)?;
        Ok(MessageLocation { index })
    }

    /// Messages `start..end` (0-based, end exclusive) of the channel.
    pub fn get_messages(
        &self,
        channel_id: &str,
        start: usize,
        end: usize,
    ) -> CoreResult<MessageRange> {
        let mut inner = self.lock();
        let (server, channel) = inner.find_channel(channel_id)?;
        let me = inner.me.as_ref().map(Me::key);
        let shown = inner.shown(&*self.ports.cipher, server, channel)?;
        let members = inner.view(server)?.state.members.clone();
        // Messages held for their key come after the stored ones.
        let held: Vec<&KeyPending> = inner.key_pending.iter().filter(|p| p.channel == channel).collect();
        let end = end.min(shown.len() + held.len());
        let start = start.min(end);
        let messages = (start..end)
            .map(|index| match shown.get(index) {
                Some(s) => message_json(s, index, channel, me, &Status { net: &*inner.net, db: &inner.db }, &members),
                None => held[index - shown.len()].message(index),
            })
            .collect();
        Ok(MessageRange { channel_id: channel_id.to_owned(), start, messages })
    }

    /// The background sync the app runs (`mvs-core` starts it when a
    /// network is configured): what `syncNow` does, every [`SYNC_EVERY`]
    /// and at once on each hint (sync stored something), until `stop` is
    /// set. A failed round is logged and retried on the next one. Holds the
    /// core lock only to store, never while fetching.
    pub fn run_sync_loop(&self, hints: &Receiver<()>, stop: &AtomicBool) {
        while !stop.load(Ordering::SeqCst) {
            if let Err(e) = self.sync_now() {
                eprintln!("mvs-core: sync round failed: {:?}", e.code);
            }
            self.voice_tick();
            // A waiting join re-key fires exactly when its token is due.
            let wait = self.next_rekey_in().map_or(SYNC_EVERY, |due| due.min(SYNC_EVERY));
            match hints.recv_timeout(wait) {
                // Several hints at once are one round.
                Ok(()) => while hints.try_recv().is_ok() {},
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(SYNC_EVERY),
            }
        }
    }

    /// How long until the next join re-key token is due on a server whose
    /// joiners wait for one (GAP-8); `None` when nobody waits. The sync loop
    /// wakes then, so the shared re-key fires on time. Never below
    /// [`REKEY_WAKE_FLOOR`], so a re-key that keeps not happening can't spin
    /// the loop into back-to-back syncs.
    pub fn next_rekey_in(&self) -> Option<Duration> {
        let now = self.ports.clock.now_ms();
        let inner = self.lock();
        inner
            .join_waiting
            .iter()
            .filter_map(|server| inner.join_buckets.get(server))
            .map(|bucket| Duration::from_millis(bucket.due().saturating_sub(now)))
            .min()
            .map(|due| due.max(REKEY_WAKE_FLOOR))
    }

    /// T17, tests only (feature `test-hooks`, never in a release build):
    /// write secret rotations before [`WRITE_SECRET_ROTATION`] turns them on
    /// for everyone.
    #[cfg(feature = "test-hooks")]
    pub fn enable_secret_rotation_writes(&self) {
        self.lock().write_secret_rotation = true;
    }

    /// Rust addition (`syncNow`): pulls every server's records from the
    /// network and reports what changed. TODO(sync): driven by the sync
    /// crate's push and pull instead of a command.
    pub fn sync_now(&self) -> CoreResult<()> {
        // RU1: no sync at all while a required update is pending (or the
        // launch gate holds): nothing fetched, nothing published, no re-key,
        // rotation or re-join.
        if self.lock().sync_held() {
            return Ok(());
        }
        self.announce_device_notices();
        // Device link, the new device: its link moves on even before sign-in.
        self.poll_device_link();
        let result = self.sync_round();
        // R1b: the router mapping's state and R1's verdict, read here once a
        // round (the network may be asked; never under a command).
        let map_state = self.ports.network.port_map_state();
        let reachable = self.ports.network.relay_reachable();
        // Member relays: a role read from the log, a leave, a birth date
        // whose 30 days ended; R1b's state and the one-time ask.
        let mut events = Vec::new();
        {
            let mut inner = self.lock();
            inner.port_map_state = map_state;
            let now = self.ports.clock.now_ms();
            let relaying = inner.member_relay.as_ref().is_some_and(|r| r.effective);
            inner.unreachable_since = if relaying && !reachable { inner.unreachable_since.or(Some(now)) } else { None };
            inner.reachable = reachable;
            inner.check_member_relay(&self.ports, &mut events);
        }
        self.emit(events);
        result
    }

    fn sync_round(&self) -> CoreResult<()> {
        self.retry_joins();
        self.flush_leaves();
        // A restore still waiting on its backup or on servers nobody could
        // be reached for: retried with backoff.
        self.retry_backup_restore();
        // Restore servers (#291 phase A): my server list, backed up when it
        // changed, at login, or every 24 h; the network calls run outside
        // the core lock.
        self.backup_round();
        let servers = {
            let mut inner = self.lock();
            let held = std::time::Instant::now();
            if inner.me.is_none() {
                return Ok(());
            }
            let _hold = LockHold { phase: "open", since: held };
            // A closed server is no longer synced.
            let mut servers = inner.db.servers()?;
            servers.retain(|s| inner.db.closed_at(*s).ok().flatten().is_none());
            // GAP-4: (re)open each server with its secret and channels first.
            for server in &servers {
                inner.load(*server)?;
                inner.open_sync(&self.ports, *server)?;
            }
            // T8-02: publications members pushed (C1), then serve only what
            // is still live (S1).
            for (server, bytes) in self.ports.network.take_invite_publications() {
                inner.accept_pushed_invite(&self.ports, server, &bytes)?;
            }
            for server in &servers {
                inner.refresh_invites(&self.ports, *server)?;
            }
            servers
        };
        // Fetch without the lock, so UI commands don't wait on the network.
        let fetched: Vec<(ServerId, Vec<Record>)> =
            servers.into_iter().map(|s| (s, self.ports.network.fetch(s))).collect();
        self.run(|inner, ports, events| {
            let _hold = LockHold { phase: "store", since: std::time::Instant::now() };
            let Some(me) = inner.me.as_ref() else { return Ok(()) };
            let me = me.key();
            // Closed servers past their 30 days: purged but for their
            // genesis and close.
            inner.expire_closed(ports, events)?;
            // Decision 18: a raise whose 30 days are up takes effect.
            inner.apply_due_birth_date(ports, events)?;
            // #354: a coalesced profile change, once its 10 minutes are up.
            inner.flush_profile(ports)?;
            for (server, records) in fetched {
                if !inner.db.has_server(server)? {
                    continue;
                }
                inner.load(server)?;
                inner.seed_announced(&*ports.cipher, server)?;
                let name_before = inner.view(server)?.state.server_name.clone();
                // G-51: the icon and description change the summary too.
                let meta_before = {
                    let view = inner.view(server)?;
                    (view.state.server_icon.clone(), view.state.server_description.clone())
                };
                let topics_before = inner.view(server)?.state.topics.clone();
                let mut changed = false;
                let mut joins = 0usize;
                // One transaction per server and round (TL on the WAL PR):
                // one WAL append, not one per record. `NORMAL`: fetched.
                inner.db.begin(false)?;
                let ingested = (|| -> CoreResult<()> {
                    for record in records {
                        if record.server() == server {
                            let join = record.kind() == Kind::Join && record.author() != me;
                            let stored = inner.store(server, record)?;
                            joins += usize::from(join && stored);
                            changed |= stored;
                        }
                    }
                    Ok(())
                })();
                let ended = inner.db.end(ingested.is_ok());
                if ingested.is_err() || ended.is_err() {
                    // The loaded log may hold records that never reached the
                    // disk (a rollback, or a failed commit): reload it.
                    inner.logs.remove(&server);
                }
                ingested?;
                ended?;
                if joins > 0 {
                    // Latency (TL plan): when another member's join is stored here.
                    tracing::debug!(target: "mvs::keys", joins, "a member's join stored");
                }
                // Server lifecycle: the owner deleted it; it leaves this device.
                if inner.view(server)?.state.closed.is_some() {
                    inner.close_locally(ports, server, events)?;
                    continue;
                }
                // G-52: raised above my age; I leave (never aborts the round).
                match inner.leave_if_under_limit(ports, server, events) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => eprintln!("mvs-core: an age-limit leave wasn't sent: {:?}", e.code),
                }
                let meta_changed = {
                    let view = inner.view(server)?;
                    view.state.server_name != name_before
                        || (view.state.server_icon.clone(), view.state.server_description.clone()) != meta_before
                };
                if meta_changed {
                    events.push(Event::ServerUpdated(inner.counted_summary(&*ports.cipher, server)?));
                }
                // G-14: a topic set or cleared elsewhere. Only
                // `channel.updated`: never unread, a mention or a notice.
                inner.topic_events(&*ports.cipher, server, &topics_before, Some(me), events)?;
                // Release N: say this version reads lifecycle records. Never
                // aborts the other servers; the next round retries.
                let _ = inner.post_caps(ports, server);
                // B7-k K2: owners and admins learn when older members would
                // key an 18+ channel for minors too.
                let _ = inner.adult_keys_notice(server, me, events);
                // T17: move to a newer sync secret sealed for me, and rotate
                // as a rotator when a removal calls for it. Never aborts the
                // round; the next one retries.
                if let Err(e) = inner.apply_secret_rotation(ports, server, events) {
                    eprintln!("mvs-core: the server secret rotation wasn't applied: {:?}", e.code);
                }
                let after = inner.view(server)?;
                if after.is_kicked(&me) {
                    inner.join_waiting.remove(&server);
                    // Purges its invite publications and keys too.
                    inner.db.remove_server(server)?;
                    ports.network.drop_server_invites(server);
                    events.push(Event::ServerRemoved {
                        server_id: model::hex_id(server.as_bytes()),
                        reason: None,
                        required: None,
                    });
                } else if changed {
                    events.push(Event::MembersChanged {
                        server_id: model::hex_id(server.as_bytes()),
                        members: inner.members_json(&after)?,
                    });
                    // M2: a kick or revoke we read, that nobody re-keyed for.
                    // Never aborts the other servers; the next sync retries.
                    if inner.rekey(ports, server, events).is_err() {
                        events.push(Event::Notice {
                            kind: NoticeKind::RekeyWaiting,
                            server_id: model::hex_id(server.as_bytes()),
                        });
                    }
                    inner.announce(&*ports.cipher, server, events)?;
                    inner.prune(ports, server)?;
                } else if inner.may_rotate(server)? {
                    // A join re-key the token bucket deferred: retried each round.
                    let _ = inner.rekey(ports, server, events);
                } else {
                    // No longer a rotator (demoted): nothing of ours waits.
                    inner.join_waiting.remove(&server);
                }
                // M2: someone came online or went offline (members only).
                if inner.db.has_server(server)? && inner.presence_changed(server, ports.clock.now_ms())? && !changed {
                    let view = inner.view(server)?;
                    events.push(Event::MembersChanged {
                        server_id: model::hex_id(server.as_bytes()),
                        members: inner.members_json(&view)?,
                    });
                }
            }
            // The detector: records sync rejected for a kind it doesn't know,
            // judged against this round's membership. One that fails is
            // logged and skipped: it never aborts the round or the others.
            for unknown in ports.network.take_unknown_records() {
                if let Err(e) = inner.note_unknown_record(&*ports.cipher, unknown, events) {
                    eprintln!("mvs-core: a newer-version record wasn't checked: {:?}", e.code);
                }
            }
            // G-48 (A3, the Tech Lead's #515 review): a leave, kick or
            // demotion read this round drops the reports I held as staff and
            // my outbox rows there, with or without a network. Never fails
            // the round; the next one retries.
            let _ = inner.prune_reports(ports.clock.now_ms());
            // Relay health (#663): the fixed 10-minute tick. Never aborts
            // the round.
            if let Err(e) = inner.relay_health_round(ports, events) {
                eprintln!("mvs-core: relay health wasn't updated: {:?}", e.code);
            }
            // Messages held for their key: sent now if it came.
            inner.send_key_pending(ports, events)?;
            // LM-2: my recent messages a new member's Join didn't reach,
            // re-sealed for them. Never fails the round.
            inner.reseal_for_joins(ports);
            Ok(())
        })
    }

    /// `blockUser`: a toggle, kept as it was for older shells. G-47's
    /// [`Core::set_blocked`] is the idempotent form.
    pub fn block_user(&self, user_id: &str) -> CoreResult<()> {
        let user = parse_user(user_id)?;
        self.run(|inner, _, events| {
            let blocked = !inner.db.is_blocked(&user)?;
            inner.set_blocked(user, blocked, events)
        })
    }

    // ---- birth date (G-77, B7 §2) -------------------------------------------

    /// `previewBirthDateCorrection(date)`: what [`Core::correct_birth_date`]
    /// would do. Changes nothing. `bad-request` for a date that isn't a real
    /// `YYYY-MM-DD` from 1900 to today.
    pub fn preview_birth_date_correction(&self, date: &str) -> CoreResult<AgeCorrectionPreview> {
        let now = self.ports.clock.now_ms();
        self.lock().age_correction(date, now)
    }

    /// `correctBirthDate(date)`, by date against my current birth date:
    /// - **same** (the identical date): a waiting correction is dropped;
    /// - **lower** (a later date): at once. The new claim goes to every
    ///   server I'm in; an 18+ server I'm no longer old enough for is left
    ///   (`server.removed`, `reason: 'age'`, `required`); elsewhere its 18+
    ///   channels go (`channel.removed`, `reason: 'age'`). A waiting restore
    ///   cap stays. Refused (`owns-restricted-server`, `servers`) while I
    ///   own a server whose restriction is above the new age (PO);
    /// - **raise** (an earlier date): pending for 30 days
    ///   (`Identity.pendingBirthDate`); a new correction replaces it;
    /// - **under 16:** `too-young`, nothing changed.
    ///
    /// `identity.changed` follows any change. Same and lower never make the
    /// date "the one my claims come from" (a restored date stays untrusted,
    /// so a date a day short of 18 still waits 30 days after turning 18); a
    /// raise does once it settles, having waited its own 30 days.
    pub fn correct_birth_date(&self, date: &str) -> CoreResult<AgeCorrectionPreview> {
        let preview = self.run(|inner, ports, events| {
            // RU1 / the launch gate (TL and SL): refused before anything is
            // written, for every kind. A lower date saved here could never
            // post its claim or its Leaves, and nothing re-applies it later:
            // the minors' protection would wait on the shell's gate alone.
            inner.may_sign()?;
            let now = ports.clock.now_ms();
            let preview = inner.age_correction(date, now)?;
            match preview.kind {
                AgeCorrectionKind::TooYoung => return Err(ErrorCode::TooYoung.into()),
                AgeCorrectionKind::OwnsRestrictedServer => {
                    return Err(CoreError {
                        code: ErrorCode::OwnsRestrictedServer,
                        positions: None,
                        servers: Some(preview.blocked_by.iter().map(|s| s.name.clone()).collect()),
                    });
                }
                kind => {
                    let effective_at = preview.effective_at.unwrap_or(0);
                    inner.update_profile_with(|p| p.correct(kind, date, effective_at, now))?;
                    if kind == AgeCorrectionKind::Lower {
                        inner.apply_lowered_age(ports, now, events)?;
                    }
                }
            }
            let identity = inner.identity_json(inner.me.as_ref().ok_or(ErrorCode::NotFound)?)?;
            events.push(Event::IdentityChanged(identity));
            Ok(preview)
        })?;
        self.flush_leaves();
        Ok(preview)
    }

    /// `cancelBirthDateCorrection()`: drops a waiting correction. A raise
    /// found after a restore (not a correction) can't be cancelled: there's
    /// no earlier date to go back to (`not-allowed`). Nothing waiting: `ok`.
    pub fn cancel_birth_date_correction(&self) -> CoreResult<()> {
        self.run(|inner, _, events| {
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let pending = me.profile.pending_birth_date.as_ref().map(|p| (p.correction, p.capped, p.effective_at));
            match pending {
                None => return Ok(()),
                Some((false, _, _)) => return Err(ErrorCode::NotAllowed.into()),
                Some((true, true, effective_at)) => {
                    // The restore-form wait goes on, for the date it had.
                    inner.update_profile_with(|p| {
                        let date = p.birth_date.clone();
                        p.pending_birth_date =
                            Some(PendingBirth { date, effective_at, correction: false, capped: false });
                    })?;
                }
                Some(_) => inner.update_profile_with(|p| p.pending_birth_date = None)?,
            }
            let identity = inner.identity_json(inner.me.as_ref().ok_or(ErrorCode::NotFound)?)?;
            events.push(Event::IdentityChanged(identity));
            Ok(())
        })
    }

    /// G-47 `setBlocked(userId, blocked)`: idempotent; setting what's
    /// already set changes nothing and sends no event. Blocking myself is
    /// `bad-request`.
    pub fn set_blocked(&self, user_id: &str, blocked: bool) -> CoreResult<()> {
        let user = parse_user(user_id)?;
        self.run(|inner, _, events| inner.set_blocked(user, blocked, events))
    }

    /// G-47 `listBlocked()`: everyone I blocked, also those I share no
    /// server with now, ordered by key.
    pub fn list_blocked(&self) -> CoreResult<Vec<BlockedUser>> {
        self.lock().blocked_list()
    }

    // ---- app --------------------------------------------------------------

    pub fn get_storage_usage(&self) -> CoreResult<StorageUsage> {
        let inner = self.lock();
        let used = inner.db.size_bytes()?;
        let limit = inner
            .db
            .get(KV_STORAGE_LIMIT)?
            .and_then(|v| v.try_into().ok())
            .map(u64::from_le_bytes)
            .unwrap_or(DEFAULT_STORAGE_LIMIT);
        Ok(StorageUsage {
            used_bytes: used,
            limit_bytes: limit,
            messages_bytes: used,
            files_bytes: 0,
        })
    }

    pub fn set_storage_limit(&self, bytes: u64) -> CoreResult<()> {
        self.lock().db.set(KV_STORAGE_LIMIT, &bytes.to_le_bytes())
    }

    pub fn clear_cache(&self) -> CoreResult<()> {
        Ok(())
    }

    /// For bug reports: counts and versions only, never words, keys, names
    /// or the birth date.
    pub fn export_diagnostics(&self) -> CoreResult<String> {
        let info = self.get_app_info()?;
        let inner = self.lock();
        // NC-1 (QA's conditions): testers attach this file to public issues.
        // Counts and a fixed vocabulary only; times to the minute, storage
        // to the MiB.
        let report = serde_json::json!({
            "app": info,
            "exportedAtMs": crate::netdiag::rounded_time(self.ports.clock.now_ms()),
            "hasIdentity": inner.me.is_some(),
            "network": crate::netdiag::network_json(&self.ports.network.net_counters()),
            "secretRotationsIgnored": inner.rotations_ignored.len(),
            "servers": inner.db.servers()?.len(),
            "storageBytes": crate::netdiag::rounded_storage(inner.db.size_bytes()?),
        });
        Ok(serde_json::to_string_pretty(&report).expect("json value"))
    }

    pub fn get_app_info(&self) -> CoreResult<AppInfo> {
        let channel = match self.lock().db.get(KV_UPDATE_CHANNEL)?.as_deref() {
            Some(b"beta") => UpdateChannel::Beta,
            _ => UpdateChannel::Stable,
        };
        let relay_only = relay_only_in(&self.lock().db)?;
        let (update_required, update_hold) = {
            let inner = self.lock();
            (inner.update_required.clone().map(|version| UpdateRequired { version }), inner.update_hold)
        };
        let update_last_verified_at = if update_hold == Some(UpdateHold::Unverified) {
            self.updates.as_ref().and_then(|u| u.last_verified_at_ms(channel))
        } else {
            None
        };
        Ok(AppInfo {
            version: self.app_version.clone(),
            update_channel: channel,
            relay_only,
            update_required,
            update_hold,
            update_last_verified_at,
        })
    }

    /// `setRelayOnly(on)` (GAP-6r): stored, then applied to the network. On
    /// ends my call first (its media would go direct) and refuses calls
    /// until it's off. Each of my servers gets a `voice.rooms` with the new
    /// `relayOnly` at the next tick. Needs no identity.
    pub fn set_relay_only(&self, on: bool) -> CoreResult<()> {
        if on {
            let mut inner = self.lock();
            inner.calls.set_relay_only(true);
            // G-81: with `--voice-p2p` the call goes on, over our relays'
            // circuits only (the node switches its path).
            let voice_p2p = inner.calls.voice_p2p();
            drop(inner);
            if !voice_p2p {
                self.leave_call()?;
            }
        }
        self.run(|inner, ports, _| {
            inner.db.set(KV_RELAY_ONLY, &[u8::from(on)])?;
            inner.calls.set_relay_only(on);
            for server in inner.db.servers()? {
                inner.calls.mark_dirty(server);
            }
            ports.network.set_relay_only(on);
            Ok(())
        })
    }

    /// Member relays (#368, slice 1): the setting and what it comes to now.
    pub fn get_member_relay(&self) -> CoreResult<MemberRelay> {
        let now = self.ports.clock.now_ms();
        self.lock().member_relay_now(now)
    }

    /// `auto`, `on` or `off`; a forced-off reason still wins.
    pub fn set_member_relay(&self, setting: MemberRelaySetting) -> CoreResult<MemberRelay> {
        self.run(|inner, ports, _| {
            let value: &[u8] = match setting {
                MemberRelaySetting::Auto => b"auto",
                MemberRelaySetting::On => b"on",
                MemberRelaySetting::Off => b"off",
            };
            inner.db.set(KV_MEMBER_RELAY, value)?;
            inner.member_relay_now(ports.clock.now_ms())
        })
    }

    /// R1b: the person's port-mapping choice (the settings switch, or the
    /// answer to the one-time ask). Shown with its consent line (PM1); the
    /// router is asked only while relaying is effective too.
    /// R1b: quitting or after sign-out: the router mapping is removed and
    /// waited for (bounded, PM4; SL on #647). `mvs-core` calls it when it
    /// stops serving.
    pub fn close_port_map(&self) {
        self.ports.network.close_port_map();
    }

    /// B6-p (SL on #712): asks sync to prune every record the core holds a
    /// stub for. Only after more prunes came while the network was held
    /// than it keeps ([`crate::heldnet::MAX_HELD_PRUNES`]); sync skips one
    /// it pruned already.
    pub fn reprune_stubs(&self) {
        let result = self.run(|inner, ports, _| {
            for server in inner.db.servers()? {
                for stub in inner.db.stubs(server)? {
                    ports.network.prune(stub.id());
                }
            }
            Ok(())
        });
        if let Err(e) = result {
            eprintln!("mvs-core: re-pruning after the launch hold failed: {:?}", e.code);
        }
    }

    pub fn set_port_map(&self, on: bool) -> CoreResult<MemberRelay> {
        self.run(|inner, ports, _| {
            inner.db.set(KV_PORT_MAP, if on { b"on" } else { b"off" })?;
            inner.member_relay_now(ports.clock.now_ms())
        })
    }

    /// The daily cap in MB, [`MEMBER_RELAY_CAP_MB`], else `bad-request`.
    pub fn set_member_relay_cap(&self, mb: u32) -> CoreResult<MemberRelay> {
        if !MEMBER_RELAY_CAP_MB.contains(&mb) {
            return Err(ErrorCode::BadRequest.into());
        }
        self.run(|inner, ports, _| {
            inner.db.set(KV_MEMBER_RELAY_CAP, &mb.to_le_bytes())?;
            inner.member_relay_now(ports.clock.now_ms())
        })
    }

    /// Slice 3a: the desktop shell's metered-connection flag (shell only,
    /// never the page). Kept in memory; forces member relaying off with
    /// reason `metered` while set.
    pub fn set_metered(&self, metered: bool) -> CoreResult<()> {
        self.run(|inner, _, _| {
            inner.metered = metered;
            Ok(())
        })
    }

    /// RR2 (relay in the app, SL): the desktop shell's on-battery flag
    /// (shell only, never the page). Kept in memory, and on until the shell
    /// first says otherwise, at every start: forces member relaying off
    /// with reason `on-battery` while set.
    pub fn set_on_battery(&self, on_battery: bool) -> CoreResult<()> {
        self.run(|inner, _, _| {
            inner.on_battery = on_battery;
            Ok(())
        })
    }

    /// The one-time disclosure was shown and acknowledged.
    pub fn mark_member_relay_disclosure_seen(&self) -> CoreResult<()> {
        self.run(|inner, _, _| inner.db.set(KV_MEMBER_RELAY_SEEN, &[1]))
    }

    // ---- device link (`device-link-slice.md`) ----------------------------

    /// New device: a one-time key, a code and a QR, served for 5 minutes.
    /// Replaces any earlier link. `not-allowed` once signed in; `offline`
    /// without a relay reservation yet.
    pub fn start_device_link(&self) -> CoreResult<DeviceLinkStart> {
        self.run(|inner, ports, events| {
            if inner.me.is_some() {
                return Err(ErrorCode::NotAllowed.into());
            }
            ports.network.device_link_close();
            inner.device_link = None;
            let key = OneTimeKey::generate();
            let code = devicelink::new_code();
            let rv = devicelink::rendezvous(&code).expect("a fresh code is valid");
            let addr = ports.network.device_link_open(rv, key.public).ok_or(ErrorCode::Offline)?;
            let qr = devicelink::qr(&key.public, &addr);
            if qr.len() > devicelink::MAX_QR {
                ports.network.device_link_close();
                return Err(ErrorCode::Internal.into());
            }
            let expires_at = ports.clock.now_ms() + devicelink::LINK_TTL_MS;
            inner.device_link = Some(NewLink { key, expires_at, old_pub: None, confirmed: false, held: None });
            events.push(link_state(DeviceLinkPhase::Waiting, None, None));
            Ok(DeviceLinkStart { qr, code, expires_at })
        })
    }

    /// New device: ends the link (`failed`, `cancelled`). Nothing to cancel
    /// is fine.
    pub fn cancel_device_link(&self) -> CoreResult<()> {
        self.run(|inner, ports, events| {
            if inner.device_link.take().is_some() {
                ports.network.device_link_close();
                events.push(link_state(DeviceLinkPhase::Failed, None, Some(DeviceLinkReason::Cancelled)));
            }
            Ok(())
        })
    }

    /// New device, each sync round (and on the network's wake-up): the
    /// approving device's Hello shows the digits (`confirm`); its sealed
    /// account is opened and held until my user confirms the digits
    /// (`confirmDeviceLink`), then restored (`done`, then
    /// `identity.changed`); a link past its 5 minutes ends (`expired`).
    pub fn poll_device_link(&self) {
        let mut events = Vec::new();
        let payload = {
            let mut inner = self.lock();
            let Some(link) = inner.device_link.as_mut() else { return };
            let mut end = None;
            for inbound in self.ports.network.device_link_take() {
                match inbound {
                    DeviceLinkInbound::Hello { e_old_pub } if link.old_pub.is_none() => {
                        link.old_pub = Some(e_old_pub);
                        let sas = devicelink::sas(&link.key.public, &e_old_pub);
                        events.push(link_state(DeviceLinkPhase::Confirm, Some(sas), None));
                    }
                    DeviceLinkInbound::Sealed { ciphertext } => {
                        let opened = link.old_pub.and_then(|old| {
                            let key = link.key.transfer_key(&old, &link.key.public, &old)?;
                            devicelink::open(&key, &ciphertext)
                        });
                        match opened {
                            Some(p) => link.held = Some(p),
                            None => end = Some((DeviceLinkPhase::Failed, DeviceLinkReason::Refused)),
                        }
                        // The network takes one transfer per link.
                        self.ports.network.device_link_close();
                        break;
                    }
                    DeviceLinkInbound::Hello { .. } => {}
                }
            }
            let ready = link.confirmed && link.held.is_some();
            if !ready && end.is_none() && self.ports.clock.now_ms() >= link.expires_at {
                end = Some((DeviceLinkPhase::Expired, DeviceLinkReason::Timeout));
            }
            if let Some((phase, reason)) = end {
                // One use: the keys and anything held are wiped.
                inner.device_link = None;
                self.ports.network.device_link_close();
                events.push(link_state(phase, None, Some(reason)));
                None
            } else if ready {
                inner.device_link.take().and_then(|mut link| link.held.take())
            } else {
                None
            }
        };
        self.emit(events);
        if let Some(payload) = payload {
            self.apply_link(payload);
        }
    }

    /// New device: my user compared the digits with the approving device's.
    /// `true` lets the account be applied (now, if it has arrived, else when
    /// it does); `false` ends the link (`failed`, `refused`) and wipes
    /// anything held. Nothing is applied before `true`: whoever got to the
    /// link first may not be my device (Security Lead on #394).
    /// `not-found` with no link; `bad-request` before the digits are shown.
    pub fn confirm_device_link(&self, matches: bool) -> CoreResult<()> {
        let payload = {
            let mut inner = self.lock();
            let link = inner.device_link.as_mut().ok_or(ErrorCode::NotFound)?;
            if link.old_pub.is_none() {
                return Err(ErrorCode::BadRequest.into());
            }
            if !matches {
                inner.device_link = None;
                self.ports.network.device_link_close();
                drop(inner);
                self.emit(vec![link_state(DeviceLinkPhase::Failed, None, Some(DeviceLinkReason::Refused))]);
                return Ok(());
            }
            link.confirmed = true;
            match link.held.is_some() {
                true => inner.device_link.take().and_then(|mut link| link.held.take()),
                false => None,
            }
        };
        if let Some(payload) = payload {
            self.apply_link(payload);
        }
        Ok(())
    }

    /// New device: the account, through `restoreIdentity`'s path. The same
    /// identity and person: the age isn't asked again, and the birth date
    /// stays as trusted as it was (#306).
    fn apply_link(&self, payload: devicelink::Payload) {
        let profile = Profile {
            display_name: payload.profile.display_name.clone(),
            avatar_small: payload.profile.avatar_small.clone().filter(|a| avatar::valid_avatar(a)),
            color: payload.profile.color.clone().filter(|c| avatar::valid_color(c)),
            birth_date: payload.birth_date.clone(),
            birth_date_trusted: payload.birth_date_trusted,
            country: payload.country.clone(),
            ..Profile::default()
        };
        let done = match self.restore_with_profile(&payload.seed, profile) {
            Ok(identity) => vec![link_state(DeviceLinkPhase::Done, None, None), Event::IdentityChanged(identity)],
            Err(e) => {
                eprintln!("mvs-core: a device link's account wasn't restored: {:?}", e.code);
                let reason = match e.code {
                    ErrorCode::KeyringUnavailable => DeviceLinkReason::Keyring,
                    _ => DeviceLinkReason::Restore,
                };
                vec![link_state(DeviceLinkPhase::Failed, None, Some(reason))]
            }
        };
        self.emit(done);
    }

    /// Signed-in device: reaches the link in `qr_or_code` and returns the
    /// digits to compare. `bad-request` for neither a QR nor a code;
    /// `not-found` for no such link (or expired, or another device's
    /// session); `locked-out` when another device's Hello holds the link;
    /// `rate-limited` after 3 attempts at one link; `offline`.
    pub fn begin_device_approval(&self, qr_or_code: &str) -> CoreResult<DeviceApproval> {
        let target = Target::parse(qr_or_code).ok_or(ErrorCode::BadRequest)?;
        let id = target.link_id();
        let now = self.ports.clock.now_ms();
        let old_pub = {
            let mut inner = self.lock();
            if inner.me.is_none() {
                return Err(ErrorCode::NotAllowed.into());
            }
            inner.approving = None;
            // Expired approvals go (Tech Lead on #393).
            inner.approvals.retain(|_, a| now < a.expires_at);
            let approval = inner.approvals.entry(id).or_insert_with(|| Approval {
                key: OneTimeKey::generate(),
                attempts: 0,
                link: None,
                expires_at: now + devicelink::LINK_TTL_MS,
            });
            if approval.attempts >= devicelink::MAX_ATTEMPTS {
                return Err(ErrorCode::RateLimited.into());
            }
            approval.attempts += 1;
            approval.key.public
        };
        // The network, outside the lock (a lookup can take seconds).
        let net = &self.ports.network;
        let addr = match &target {
            Target::Qr { addr, .. } => addr.clone(),
            Target::Code { rendezvous } => net.device_link_find(*rendezvous).map_err(link_error)?,
        };
        let new_pub = net.device_link_hello(&addr, old_pub).map_err(link_error)?;
        if matches!(&target, Target::Qr { new_pub: qr_pub, .. } if *qr_pub != new_pub) {
            return Err(ErrorCode::NotFound.into());
        }
        let mut inner = self.lock();
        let approval = inner.approvals.get_mut(&id).ok_or(ErrorCode::NotFound)?;
        approval.link = Some((addr, new_pub));
        approval.expires_at = now + devicelink::LINK_TTL_MS;
        let expires_at = approval.expires_at;
        inner.approving = Some(id);
        Ok(DeviceApproval { sas: devicelink::sas(&new_pub, &old_pub), expires_at })
    }

    /// Signed-in device: the user compared the digits. `true` sends my
    /// account, sealed, and shows "a new device was added"; `false` ends
    /// this attempt. `bad-request` with no approval in progress; `not-found`
    /// once it expired.
    pub fn confirm_device_approval(&self, approve: bool) -> CoreResult<()> {
        let now = self.ports.clock.now_ms();
        let (addr, sealed) = {
            let mut inner = self.lock();
            let id = inner.approving.take().ok_or(ErrorCode::BadRequest)?;
            let approval = inner.approvals.get(&id).ok_or(ErrorCode::BadRequest)?;
            let Some((addr, new_pub)) = approval.link.clone() else {
                return Err(ErrorCode::BadRequest.into());
            };
            if now >= approval.expires_at {
                inner.approvals.remove(&id);
                return Err(ErrorCode::NotFound.into());
            }
            if !approve {
                return Ok(());
            }
            let old_pub = approval.key.public;
            let key = approval.key.transfer_key(&new_pub, &new_pub, &old_pub).ok_or(ErrorCode::NotFound)?;
            let payload = inner.link_payload()?;
            let sealed = devicelink::seal(&key, &payload);
            // One use: this link's key is wiped.
            inner.approvals.remove(&id);
            (addr, sealed)
        };
        self.ports.network.device_link_send(&addr, &sealed).map_err(link_error)?;
        // TODO(device link): the notice to my other devices goes on the
        // backup-store notice path once holders keep one (dev-sync).
        // Kept until acknowledged, and announced now.
        {
            let inner = self.lock();
            let mut notices = device_notices(&inner.db)?;
            notices.push(now);
            // The newest MAX_DEVICE_NOTICES only (Tech Lead on #415).
            let extra = notices.len().saturating_sub(MAX_DEVICE_NOTICES);
            notices.drain(..extra);
            inner.db.set(KV_DEVICE_NOTICES, &serde_json::to_vec(&notices).expect("plain list"))?;
        }
        self.emit(vec![Event::DeviceAdded { at: now, label: notice_label(None) }]);
        Ok(())
    }

    /// Device link: the user saw the "a new device was added" notice with
    /// this `at`; it isn't announced again. An unknown `at` is fine.
    pub fn ack_device_notice(&self, at: u64) -> CoreResult<()> {
        let inner = self.lock();
        let mut notices = device_notices(&inner.db)?;
        notices.retain(|n| *n != at);
        inner.db.set(KV_DEVICE_NOTICES, &serde_json::to_vec(&notices).expect("plain list"))
    }

    /// Device link: once per start (the first sync round, when the UI is
    /// up), every notice not yet acknowledged.
    fn announce_device_notices(&self) {
        if self.notices_announced.swap(true, Ordering::SeqCst) {
            return;
        }
        let notices = device_notices(&self.lock().db).unwrap_or_default();
        self.emit(notices.into_iter().map(|at| Event::DeviceAdded { at, label: notice_label(None) }).collect());
    }

    pub fn set_update_channel(&self, channel: UpdateChannel) -> CoreResult<()> {
        let value: &[u8] = match channel {
            UpdateChannel::Stable => b"stable",
            UpdateChannel::Beta => b"beta",
        };
        self.lock().db.set(KV_UPDATE_CHANNEL, value)?;
        // A new channel is checked now, not in 6 hours.
        if let Some(updates) = &self.updates {
            updates.wake();
        }
        Ok(())
    }

    /// Turns in-app update on (B8-5): `mvs-core --update-root`. Without
    /// it the update commands answer `not-implemented` and no check runs.
    pub fn with_updates(mut self, updates: Updates) -> Core {
        self.updates = Some(Arc::new(updates));
        // A required update survives a restart (`policy.json`): RU1 holds
        // from the first moment, before any sync round.
        self.refresh_required();
        self
    }

    fn updates(&self) -> CoreResult<&Updates> {
        self.updates.as_deref().ok_or_else(|| ErrorCode::NotImplemented.into())
    }

    fn ui_channel(&self) -> CoreResult<UpdateChannel> {
        Ok(self.get_app_info()?.update_channel)
    }

    fn now_secs(&self) -> u64 {
        self.ports.clock.now_ms() / 1000
    }

    fn emit_update(&self, events: Vec<UpdateEvent>) {
        self.emit(events.into_iter().map(update_event).collect());
    }

    /// `checkForUpdate` (main/core only, A2).
    pub fn check_for_update(&self) -> CoreResult<serde_json::Value> {
        let updates = self.updates()?;
        let checked = updates.check(self.ui_channel()?, self.now_secs());
        self.refresh_required();
        // "Can't check for updates", then Try again: settled here, before the
        // reply, so `update.hold` reaches the page first (dev-ui on #707). A
        // check that verified releases sync; the update loop moves on too.
        if self.lock().update_hold == Some(UpdateHold::Unverified) {
            let channel = self.ui_channel()?;
            if self.lock().update_required.is_some() {
                self.set_hold(None, false);
            } else if updates.launch_grace(channel, self.now_secs()) == Some(updater::launch::Grace::Within) {
                self.set_hold(None, true);
            }
            updates.wake();
        }
        checked
    }

    /// The language of the update notes: the profile's, else Hebrew.
    fn notes_lang(&self) -> &'static str {
        match self.lock().me.as_ref().and_then(|me| me.profile.locale) {
            Some(Locale::En) => "en",
            _ => "he",
        }
    }

    /// `update.progress` while a payload downloads (main builds the
    /// banner's `downloadPercent` from it).
    fn emit_progress(&self, p: updater::client::Progress) {
        self.emit(vec![Event::UpdateProgress { version: p.version.to_string(), percent: p.percent }]);
    }

    /// `downloadUpdate` (main/core only): `update.progress` while the payload
    /// downloads, then `update.ready` once staged.
    pub fn download_update(&self) -> CoreResult<serde_json::Value> {
        let (channel, lang) = (self.ui_channel()?, self.notes_lang());
        let outcome = self.updates()?.download(channel, self.now_secs(), lang, &mut |p| self.emit_progress(p));
        self.refresh_required();
        let outcome = outcome?;
        self.emit_update(outcome.events);
        Ok(outcome.ok)
    }

    /// `applyUpdate` (main/core only): `not-allowed` during a call.
    pub fn apply_update(&self) -> CoreResult<serde_json::Value> {
        self.updates()?.apply(self.ui_channel()?, self.in_call())
    }

    /// `markHealthy` (main only): commits a trial version; `update.installed`
    /// carries the notes in the profile's language.
    pub fn mark_healthy(&self) -> CoreResult<serde_json::Value> {
        let updates = self.updates()?;
        let lang = self.notes_lang();
        let outcome = updates.mark_healthy(self.ui_channel()?, lang)?;
        self.emit_update(outcome.events);
        Ok(outcome.ok)
    }

    /// The background check: once the UI is up (or after a fallback wait),
    /// then every hour ± 5 min, and at once after a channel switch. Downloads
    /// whatever is available; the apply waits for the user (or next start).
    /// Returns when `Updates::stop` is called; without updates, at once.
    pub fn run_update_loop(&self) {
        let Some(updates) = &self.updates else { return };
        // The launch gate first (always-required-update.md §2.1), at once.
        if self.lock().update_hold.is_some() && !self.run_launch_check(updates) {
            return;
        }
        if !updates.wait(crate::update::FIRST_CHECK_AFTER) {
            return;
        }
        loop {
            if let Ok(channel) = self.ui_channel() {
                let lang = self.notes_lang();
                let events = updates.background_round(channel, self.now_secs(), lang, &mut |p| self.emit_progress(p));
                self.emit_update(events);
                self.refresh_required();
                // Slice 3b: the owner's signed global switch, fetched with the
                // check. Kept in kv; only this path writes it.
                let off = updates.member_relay_off(channel);
                let mut events = Vec::new();
                {
                    let mut inner = self.lock();
                    let value: &[u8] = if off { b"1" } else { b"0" };
                    if inner.db.get(KV_MEMBER_RELAY_GLOBAL_OFF).ok().flatten().as_deref() != Some(value) {
                        if let Err(e) = inner.db.set(KV_MEMBER_RELAY_GLOBAL_OFF, value) {
                            eprintln!("mvs-core: the global member relay flag wasn't stored: {:?}", e.code);
                        }
                    }
                    inner.check_member_relay(&self.ports, &mut events);
                }
                self.emit(events);
            }
            // While required, or after a failed check (§2.2): again in 15
            // minutes, not hourly.
            let required = self.lock().update_required.is_some();
            let wait = if required || updates.last_round_failed() {
                REQUIRED_RECHECK
            } else {
                crate::update::next_interval()
            };
            if !updates.wait(wait) {
                return;
            }
        }
    }

    /// Ends `run_update_loop` (stdin closed).
    pub fn stop_updates(&self) {
        if let Some(updates) = &self.updates {
            updates.stop();
        }
        let (lock, cvar) = &self.net_gate;
        lock.lock().unwrap_or_else(|p| p.into_inner()).stopped = true;
        cvar.notify_all();
    }
}

fn update_event(e: UpdateEvent) -> Event {
    match e {
        UpdateEvent::Ready { version, waiting_for_call, notes } => {
            Event::UpdateReady(UpdateInfo { version: version.to_string(), waiting_for_call, notes })
        }
        UpdateEvent::Installed { version, notes } => {
            Event::UpdateInstalled { version: version.to_string(), notes }
        }
        UpdateEvent::RolledBack { failed, running } => {
            Event::UpdateRolledBack { failed: failed.to_string(), running: running.to_string() }
        }
    }
}

impl voice::Members for Inner {
    /// A server of mine whose genesis is accepted (its ID checked against
    /// it), a member, not kicked. No 18+ gate: rooms aren't channel records.
    /// (The room's ID derives from the server: `voice` checks that.)
    fn may_call(&mut self, who: PublicKey, server: ServerId) -> bool {
        let mine = self.db.servers().is_ok_and(|servers| servers.contains(&server));
        if !mine || self.load(server).is_err() || self.view(server).is_err() {
            return false;
        }
        let state = self.logs[&server].resolver.state();
        state.members.contains(&who) && !state.kicked.contains(&who)
    }

    fn is_owner(&mut self, who: PublicKey, server: ServerId) -> bool {
        self.load(server).is_ok() && self.view(server).is_ok_and(|view| view.owner == who)
    }

    fn audience(&mut self, server: ServerId) -> Vec<PublicKey> {
        if self.load(server).is_err() {
            return Vec::new();
        }
        let me = self.me.as_ref().map(Me::key);
        let online = self.net.online(server);
        let state = self.logs[&server].resolver.state();
        state
            .members
            .iter()
            .filter(|key| Some(**key) != me && !state.kicked.contains(key))
            .filter(|key| online.as_ref().is_none_or(|online| online.contains(key)))
            .copied()
            .collect()
    }
}

impl Inner {
    /// Whether the online members of `server` changed since last reported
    /// (and remembers the new set). Members only: authority's, not kicked.
    fn presence_changed(&mut self, server: ServerId, now: u64) -> CoreResult<bool> {
        let view = self.view(server)?;
        let mut reach = self.net.presence(server).unwrap_or_default();
        let member = |key: &PublicKey| view.state.members.contains(key) && !view.is_kicked(key);
        reach.online.retain(member);
        reach.direct.retain(|key| reach.online.contains(key));
        for key in &reach.online {
            self.member_seen.insert(*key, now);
        }
        Ok(self.presence_seen.insert(server, reach.clone()) != Some(reach))
    }

    /// Whether we are a moderator or above in a loaded server.
    fn may_rotate(&self, server: ServerId) -> CoreResult<bool> {
        let Some(me) = self.me.as_ref().map(Me::key) else { return Ok(false) };
        Ok(self.view(server)?.state.role(me) >= authority::Role::Moderator)
    }

    /// The known channels this identity may read and write: 18+ channels
    /// only with an accepted 18+ claim (B7).
    fn visible(&self, server: ServerId) -> CoreResult<BTreeSet<ChannelId>> {
        let me = self.me.as_ref().map(Me::key);
        let state = self.logs.get(&server).ok_or(ErrorCode::Internal)?.resolver.state();
        let adult = me.is_some_and(|me| state.adults.contains(&me));
        let mut visible = self.known(server)?;
        visible.retain(|c| adult || !state.channels.get(c).is_some_and(|c| c.adult));
        Ok(visible)
    }

    /// Our age claim for `server` (B7): 18+ or not, from the sealed birth
    /// date, which never leaves this device. A restored identity has no
    /// birth date yet and claims "not 18+".
    /// The age claim to post in `server` now, if any (decision 18, B13 §3,
    /// B7 §9), from my latest accepted claim there:
    /// - a raise ("not adult" there, adult by my birth date) that hasn't
    ///   taken effect yet posts nothing and starts its 30 days
    ///   (`pendingBirthDate`); until then I count as under 18;
    /// - a lowering, or a first claim, is posted at once;
    /// - the same as my current claim: nothing.
    ///
    /// So a restore (a birth date entered again) can't skip the 30 days, while
    /// turning 18 with the date my claims came from (`birth_date_trusted`:
    /// set at sign-up here) is just a birthday, with no wait.
    fn age_claim(&mut self, ports: &Ports, server: ServerId) -> CoreResult<Option<Record>> {
        // RU1: nothing signed while a required update is pending.
        self.may_sign()?;
        let now = ports.clock.now_ms();
        self.settle_birth_date(now)?;
        let mut trust = false;
        let (prior, adult, raise, pending) = {
            let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let key = me.key();
            let view = self.view(server)?;
            let claimed =
                view.records.iter().any(|r| r.kind() == Kind::AgeClaim && r.author() == key);
            let prior = claimed.then(|| view.state.adults.contains(&key));
            let profile = &me.profile;
            let by_date = model::age_on(&profile.birth_date, now).is_some_and(|age| age >= 18);
            let pending = profile.raise_pending(now);
            // A raise is a *changed* date (a restore entered it again): with
            // the date my claims came from, turning 18 is just a birthday.
            let raise = prior == Some(false) && by_date && !pending && !profile.birth_date_trusted;
            // Only an *adult* agreement (a server already holds "adult" and
            // the date says adult) makes a restored date the one my claims
            // come from. A "not adult" agreement proves nothing: a date a day
            // short of 18 would agree, then skip the wait the next day
            // (Security Lead). Nor does a server with no claim.
            let agrees =
                !profile.birth_date_trusted && !pending && prior == Some(true) && by_date;
            if agrees {
                trust = true;
            }
            (prior, profile.effective_age(now).is_some_and(|age| age >= 18), raise, pending)
        };
        if trust {
            self.update_profile_with(|p| p.birth_date_trusted = true)?;
        }
        if raise {
            let date = self.me.as_ref().expect("checked above").profile.birth_date.clone();
            self.update_profile_with(|p| {
                p.pending_birth_date =
                    Some(PendingBirth { date, effective_at: now + AGE_RAISE_DELAY_MS, correction: false, capped: false });
            })?;
            return Ok(None);
        }
        // Nothing new to say; and while a raise waits, a server that already
        // holds "adult" keeps it (no lowering from the wait itself).
        if prior == Some(adult) || (prior == Some(true) && pending) {
            return Ok(None);
        }
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let key = me.key();
        let view = self.view(server)?;
        let record = authority::sign_control(
            me.identity.signing_key(),
            server,
            view.next_seq(&key),
            view.deps(None),
            now,
            &Action::AgeClaim { adult },
        )
        .map_err(|_| CoreError::from(ErrorCode::BadRequest))?;
        Ok(Some(record))
    }

    /// Changes my stored profile and saves it (sealed).
    fn update_profile_with(&mut self, change: impl FnOnce(&mut Profile)) -> CoreResult<()> {
        let me = self.me.as_mut().ok_or(ErrorCode::NotFound)?;
        change(&mut me.profile);
        let key = *me.identity.storage_key().expose_secret();
        let json = serde_json::to_vec(&me.profile).expect("plain struct");
        self.db.save_profile(&key, &json)
    }

    /// A pending raise whose 30 days are up takes effect (and is saved).
    /// True if it did.
    fn settle_birth_date(&mut self, now: u64) -> CoreResult<bool> {
        let due = self.me.as_ref().is_some_and(|me| {
            me.profile.pending_birth_date.as_ref().is_some_and(|p| now >= p.effective_at)
        });
        if due {
            self.update_profile_with(|p| {
                p.settle(now);
            })?;
        }
        Ok(due)
    }

    /// My servers for the backup: server ID (hex) to sync secret (hex), not
    /// closed.
    fn backup_set(&self) -> CoreResult<BTreeMap<String, String>> {
        let mut current = BTreeMap::new();
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            if let Some(secret) = self.secret(server)? {
                current.insert(model::hex_id(server.as_bytes()), hex::encode(*secret));
            }
        }
        Ok(current)
    }

    fn backup_fingerprint(current: &BTreeMap<String, String>) -> Vec<u8> {
        let json = serde_json::to_vec(current).expect("plain map");
        blake3::derive_key("mvs/backup-written/v1", &json).to_vec()
    }

    /// Restore servers (#291 phase A, Tech Lead on #317): a write is due
    /// only when my server set changed since the last one, on the first
    /// round after start (`login`), or [`BACKUP_REPUBLISH_MS`] after the
    /// last. Otherwise a round fetches and puts nothing.
    fn backup_due(&self, now: u64, login: bool) -> CoreResult<bool> {
        if self.me.is_none() {
            return Ok(false);
        }
        let changed = self.db.get(KV_BACKUP_WRITTEN)?.as_deref()
            != Some(Self::backup_fingerprint(&self.backup_set()?).as_slice());
        let last = self
            .db
            .get(KV_BACKUP_PUT_AT)?
            .and_then(|v| v.try_into().ok())
            .map(u64::from_le_bytes)
            .unwrap_or(0);
        Ok(login || changed || now.saturating_sub(last) >= BACKUP_REPUBLISH_MS)
    }

    /// My server list merged into the newest of `answers` (fetched outside
    /// the lock): servers I'm in are live; servers this device listed
    /// before and no longer has (left, kicked, closed, purged) get a
    /// tombstone; what my other devices wrote is kept. Sealed as the next
    /// version, to be put outside the lock. `None`: nothing to back up.
    fn backup_merge(&mut self, now: u64, answers: &[Vec<u8>]) -> CoreResult<Option<Vec<u8>>> {
        let Some(keys) = self.me.as_ref().map(|me| me.identity.backup_keys()) else {
            return Ok(None);
        };
        let mut known: BTreeMap<String, u64> = self
            .db
            .get(KV_BACKUP_KNOWN)?
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default();
        let current = self.backup_set()?;
        let remote = backup::newest(&keys, answers);
        if remote.is_none() && current.is_empty() && known.is_empty() {
            // Nothing to back up, and that's settled until my server set
            // changes or the republish is due. Without this, a new account
            // (or a restore whose backup isn't found yet) fetched on every
            // round: a real mailbox allows 60 fetches an hour (G-91).
            self.db.set(KV_BACKUP_WRITTEN, &Self::backup_fingerprint(&current))?;
            self.db.set(KV_BACKUP_PUT_AT, &now.to_le_bytes())?;
            return Ok(None);
        }
        let remote = remote.unwrap_or_default();
        let mut plain = remote.clone();
        for (id, secret) in &current {
            let joined_at = *known.entry(id.clone()).or_insert(now);
            let mut ours = backup::Plain::default();
            ours.servers.insert(id.clone(), backup::Entry { secret: secret.clone(), joined_at, gone_at: None });
            plain.merge(&ours);
        }
        for id in known.keys().filter(|id| !current.contains_key(*id)) {
            if let Some(entry) = plain.servers.get_mut(id) {
                if entry.live() {
                    entry.gone_at = Some(now.max(entry.joined_at + 1));
                }
            }
        }
        known.retain(|id, _| current.contains_key(id));
        plain.version = remote.version + 1;
        let blob = backup::seal(&keys, &plain).map_err(|_| ErrorCode::Internal)?;
        self.db.set(KV_BACKUP_KNOWN, &serde_json::to_vec(&known).expect("plain map"))?;
        self.db.set(KV_BACKUP_WRITTEN, &Self::backup_fingerprint(&current))?;
        self.db.set(KV_BACKUP_PUT_AT, &now.to_le_bytes())?;
        Ok(Some(blob))
    }

    /// G-91 phase B: my current backup buddies (identity keys).
    fn buddies(&self) -> CoreResult<Buddies> {
        Ok(self.db.get(KV_BACKUP_BUDDIES)?.and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default())
    }

    /// G-91 phase B: every co-member as a buddy candidate, through each
    /// server I'm in (closed ones left out), with the last-seen times
    /// merged into the stored ones (and stored).
    fn buddy_candidates(&mut self, now: u64) -> CoreResult<Vec<recovery::Candidate>> {
        let me = self.me.as_ref().map(Me::key).ok_or(ErrorCode::NotFound)?;
        let mut seen: BTreeMap<String, u64> =
            self.db.get(KV_MEMBER_SEEN)?.and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default();
        for (key, at) in self.member_seen.drain() {
            let entry = seen.entry(hex::encode(key.as_bytes())).or_insert(at);
            *entry = (*entry).max(at);
        }
        let mut out = Vec::new();
        let mut members = BTreeSet::new();
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            self.load(server)?;
            let view = self.view(server)?;
            if !view.state.is_member(me) {
                continue;
            }
            let since = view.member_since();
            let my_join = since.get(&me).copied().unwrap_or(0);
            let others = view.state.members.len().saturating_sub(1) as u32;
            for key in view.state.members.iter().filter(|k| **k != me && !view.is_kicked(k)) {
                members.insert(hex::encode(key.as_bytes()));
                out.push(recovery::Candidate {
                    member: *key.as_bytes(),
                    owner: *view.owner.as_bytes(),
                    adult: view.state.adults.contains(key),
                    current: true,
                    blocked: self.db.is_blocked(key)?,
                    mine: false,
                    last_seen: seen.get(&hex::encode(key.as_bytes())).copied().unwrap_or(0),
                    others_in_server: others,
                    shared_since: since.get(key).copied().unwrap_or(now).max(my_join),
                    my_join,
                });
            }
        }
        // Only co-members are kept; someone in no shared server is forgotten.
        seen.retain(|key, _| members.contains(key));
        self.db.set(KV_MEMBER_SEEN, &serde_json::to_vec(&seen).expect("plain map"))?;
        Ok(out)
    }

    /// G-91 phase B: checks my buddies and picks again when one is gone,
    /// two share an owner (at once), or (routine, at most daily) 2 or more
    /// are stale or there's room for more. A new set makes the next backup
    /// round write, so the new buddies get the current version. Returns
    /// whether the set changed.
    fn buddy_check(&mut self, now: u64) -> CoreResult<bool> {
        let candidates = self.buddy_candidates(now)?;
        let stored = self.buddies()?;
        let status: Vec<recovery::HolderStatus> = stored
            .list
            .iter()
            .filter_map(|b| {
                let member = model::parse_hex32(&b.member)?;
                let picked_through = model::parse_hex32(&b.owner)?;
                let rows: Vec<&recovery::Candidate> = candidates.iter().filter(|c| c.member == member).collect();
                let owner = if rows.iter().any(|c| c.owner == picked_through) {
                    picked_through
                } else {
                    rows.first().map_or(picked_through, |c| c.owner)
                };
                let last_seen = rows.first().map_or(0, |c| c.last_seen);
                Some(recovery::HolderStatus { member, owner, gone: rows.is_empty(), last_seen })
            })
            .collect();
        let fresh = recovery::pick_owner_groups(&candidates, now, BACKUP_BUDDIES, false);
        let routine = now.saturating_sub(stored.picked_at) >= recovery::RESHARE_GAP_MS;
        let repick = match recovery::reshare_reason(&status, fresh.len(), stored.picked_at, now) {
            Some(_) => true,
            // The first pick, or room for more buddies than I have.
            None => (status.is_empty() || routine) && fresh.len() > status.len(),
        };
        if !repick || fresh.iter().map(|p| p.member).eq(status.iter().map(|s| s.member)) {
            return Ok(false);
        }
        let list = fresh
            .iter()
            .map(|p| Buddy { member: hex::encode(p.member), owner: hex::encode(p.owner) })
            .collect();
        self.db.set(KV_BACKUP_BUDDIES, &serde_json::to_vec(&Buddies { picked_at: now, list }).expect("plain struct"))?;
        // The next backup round writes, to the new buddies too.
        self.db.delete(KV_BACKUP_WRITTEN)?;
        Ok(true)
    }

    /// Each sync round: a raise whose 30 days are up takes effect, and its
    /// "adult" claim goes to every server I'm still in.
    fn apply_due_birth_date(&mut self, ports: &Ports, events: &mut Events) -> CoreResult<()> {
        if !self.settle_birth_date(ports.clock.now_ms())? {
            return Ok(());
        }
        let key = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            self.load(server)?;
            if !self.view(server)?.state.is_member(key) {
                continue;
            }
            if let Some(claim) = self.age_claim(ports, server)? {
                self.store(server, claim.clone())?;
                ports.network.publish(&claim);
            }
        }
        let identity = self.identity_json(self.me.as_ref().expect("checked above"))?;
        events.push(Event::IdentityChanged(identity));
        Ok(())
    }

    /// G-77: what correcting my birth date to `date` would do at `now`, by
    /// date against my current birth date (a waiting raise counts as not
    /// yet).
    fn age_correction(&mut self, date: &str, now: u64) -> CoreResult<AgeCorrectionPreview> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        if !model::valid_birth_date(date, now) {
            return Err(ErrorCode::BadRequest.into());
        }
        let new = model::age_on(date, now).ok_or(ErrorCode::BadRequest)?;
        let preview = |kind, effective_at| AgeCorrectionPreview {
            kind,
            effective_at,
            loses: Vec::new(),
            blocked_by: Vec::new(),
        };
        if new < 16 {
            return Ok(preview(AgeCorrectionKind::TooYoung, None));
        }
        // By date, not by whole years: an earlier date that leaves my age the
        // same today still makes me older sooner, so it's a raise and waits
        // (Tech Lead and Security Lead on #512). Valid dates compare as
        // strings.
        let key = me.key();
        let waiting = me.profile.pending_birth_date.as_ref().filter(|p| p.correction && now < p.effective_at);
        Ok(match date.cmp(me.profile.birth_date.as_str()) {
            std::cmp::Ordering::Equal => preview(AgeCorrectionKind::Same, None),
            // The same raise again keeps its clock.
            std::cmp::Ordering::Less if waiting.is_some_and(|p| p.date == date) => {
                preview(AgeCorrectionKind::Raise, waiting.map(|p| p.effective_at))
            }
            std::cmp::Ordering::Less => preview(AgeCorrectionKind::Raise, Some(now + AGE_RAISE_DELAY_MS)),
            std::cmp::Ordering::Greater => {
                let (loses, blocked_by) = self.age_losses(key, new)?;
                // PO: never below the restriction of a server I own.
                if blocked_by.is_empty() {
                    AgeCorrectionPreview { loses, ..preview(AgeCorrectionKind::Lower, None) }
                } else {
                    AgeCorrectionPreview { blocked_by, ..preview(AgeCorrectionKind::OwnsRestrictedServer, None) }
                }
            }
        })
    }

    /// G-77: what an age of `age` takes away: 18+ servers I'm a member of
    /// but don't own (whole), else the 18+ channels I see now. Second: the
    /// servers I own whose restriction is above `age` (they refuse it).
    fn age_losses(&mut self, key: PublicKey, age: u32) -> CoreResult<(Vec<AgeLoss>, Vec<AgeLoss>)> {
        let (mut out, mut owned) = (Vec::new(), Vec::new());
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            self.load(server)?;
            let view = self.view(server)?;
            if !view.state.is_member(key) {
                continue;
            }
            let server_id = model::hex_id(server.as_bytes());
            let name = view.state.server_name.clone().unwrap_or_else(|| view.genesis.name.clone());
            let owner = view.state.role(key) == authority::Role::Owner;
            if view.age_limit().min_age() > age {
                let loss = AgeLoss { server_id, name, channel: None };
                if owner { owned.push(loss) } else { out.push(loss) }
            } else if age < 18 && view.state.adults.contains(&key) {
                let mut channels: Vec<String> =
                    view.state.channels.values().filter(|c| c.adult).map(|c| c.name.clone()).collect();
                channels.sort();
                for channel in channels {
                    out.push(AgeLoss { server_id: server_id.clone(), name: name.clone(), channel: Some(channel) });
                }
            }
        }
        Ok((out, owned))
    }

    /// G-77: after a lowering. The new claim goes to every server I'm in.
    /// An 18+ server I'm no longer old enough for, and don't own, is left:
    /// its `Leave` goes through the leave outbox, and it leaves this device
    /// (`server.removed`, `age`). Elsewhere, the 18+ channels I saw go
    /// (`channel.removed`, `age`).
    fn apply_lowered_age(&mut self, ports: &Ports, now: u64, events: &mut Events) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let (key, age) = (me.key(), me.profile.effective_age(now).unwrap_or(0));
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            self.load(server)?;
            let view = self.view(server)?;
            if !view.state.is_member(key) {
                continue;
            }
            let was_adult = view.state.adults.contains(&key);
            let leave = view.age_limit().min_age() > age && view.state.role(key) != authority::Role::Owner;
            let adult_channels: Vec<(String, String)> = view
                .state
                .channels
                .iter()
                .filter(|(_, c)| c.adult)
                .map(|(id, c)| (model::hex_id(id.as_bytes()), c.name.clone()))
                .collect();
            if let Some(claim) = self.age_claim(ports, server)? {
                self.store(server, claim.clone())?;
                ports.network.publish(&claim);
            }
            if leave {
                self.leave_for_age(ports, server, events)?;
            } else if was_adult && age < 18 {
                let server_id = model::hex_id(server.as_bytes());
                for (channel_id, name) in adult_channels {
                    events.push(Event::ChannelRemoved {
                        server_id: server_id.clone(),
                        channel_id,
                        name,
                        reason: Some(ChannelRemovedReason::Age),
                    });
                }
            }
        }
        Ok(())
    }

    /// Relay health (SL on #667): the members of each open server where I'm
    /// staff, but me and the kicked.
    fn relay_scope(&mut self, me: PublicKey) -> CoreResult<BTreeMap<ServerId, BTreeSet<PublicKey>>> {
        let mut scope: BTreeMap<ServerId, BTreeSet<PublicKey>> = BTreeMap::new();
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                continue;
            }
            self.load(server)?;
            let view = self.view(server)?;
            if view.state.role(me) >= authority::Role::Admin {
                let members = view.state.members.iter().filter(|m| **m != me && !view.is_kicked(m)).copied().collect();
                scope.insert(server, members);
            }
        }
        Ok(scope)
    }

    /// GAP-27 (TL on #719): a server left, closed or purged leaves sync's
    /// relay presence scope at once, not at the next 10-minute tick. Only
    /// once the scope was set this run ("never set" isn't "empty", #684).
    fn refresh_relay_scope(&mut self, ports: &Ports) {
        let Some(me) = self.me.as_ref().map(Me::key) else { return };
        if self.relay_tick.is_none() {
            return;
        }
        if let Ok(scope) = self.relay_scope(me) {
            ports.network.set_relay_presence_scope(&scope);
        }
    }

    /// Relay health (#663, SL): on each new 10-minute tick (wall clock), one
    /// read of sync's relay presence, one snapshot per server, and
    /// `relayHealth.changed` to staff. Between ticks, only a visibility
    /// change sends anything: the last snapshot (or `null`), never fresher
    /// data. The first round after start takes the first snapshot.
    fn relay_health_round(&mut self, ports: &Ports, events: &mut Events) -> CoreResult<()> {
        let Some(me) = self.me.as_ref().map(Me::key) else { return Ok(()) };
        let tick = crate::relay_health::tick_of(ports.clock.now_ms());
        let due = self.relay_tick != Some(tick);
        // SL on #667: sync keeps presence data only on the members of the
        // servers where I'm staff; empty means nothing at all. Set before the
        // read, in the same tick (TL on #684): sync answers nothing until its
        // scope is first set, so the first tick after a start isn't blank.
        let presence = if due {
            let scope = self.relay_scope(me)?;
            ports.network.set_relay_presence_scope(&scope);
            ports.network.relay_presence()
        } else {
            None
        };
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() {
                // A closed server shows no chip: one `null`, at once, if a
                // chip may be showing (TL on #667).
                let had = self.relay_health.remove(&server).is_some();
                if self.relay_staff.remove(&server) == Some(true) && had {
                    events.push(Event::RelayHealthChanged { server_id: model::hex_id(server.as_bytes()), health: None });
                }
                continue;
            }
            self.load(server)?;
            let view = self.view(server)?;
            let staff = view.state.role(me) >= authority::Role::Admin;
            let before = self.relay_health.get(&server).copied();
            // Sync keeps data only on staff servers (#686), so a server where
            // I'm not staff has no snapshot: if I become staff, its chip
            // comes on my next tick, never from a fresh computation (SL).
            if due {
                // Only a server sync has data for (a staff server in this
                // tick's scope): one I just lost staff on isn't read (SL).
                match presence.as_ref().and_then(|p| p.get(&server)) {
                    Some(p) => {
                        // Current members only, kicked ones out (as may_type and relay_role).
                        let members: BTreeSet<PublicKey> =
                            view.state.members.iter().filter(|m| !view.is_kicked(m)).copied().collect();
                        self.relay_health.insert(server, crate::relay_health::compute(p, &members, me));
                    }
                    None => {
                        self.relay_health.remove(&server);
                    }
                }
            }
            let now = self.relay_health.get(&server).copied();
            let was_staff = self.relay_staff.insert(server, staff);
            let server_id = model::hex_id(server.as_bytes());
            let seen = was_staff == Some(true);
            if staff && (due && (now.is_some() || before.is_some()) || !seen && now.is_some()) {
                events.push(Event::RelayHealthChanged { server_id, health: now });
            } else if !staff && seen {
                // Lost the role: the chip goes at once.
                events.push(Event::RelayHealthChanged { server_id, health: None });
            }
        }
        if due {
            self.relay_tick = Some(tick);
        }
        Ok(())
    }

    /// G-77: I'm under `server`'s age limit and not its owner: the `Leave`
    /// goes through the leave outbox, and the server leaves this device
    /// (`server.removed`, reason `age`, with the limit as `required`).
    fn leave_for_age(&mut self, ports: &Ports, server: ServerId, events: &mut Events) -> CoreResult<()> {
        let record = self.publish_control(ports, server, &Action::Leave { cut: Cut::default() })?;
        self.db.set_leave(server, &record)?;
        if self.cap_gate(server, model::SERVER_LIFECYCLE_CAP).is_ok() {
            ports.network.publish(&record);
        }
        self.purge_server(ports, server, RemovedReason::Age, &[], true, events)
    }

    /// G-52: a raise read by sync left me under the server's limit (spec
    /// §4, B7): I leave it as for a lowered birth date. Only with a known
    /// age (a restored device without its birth date keeps the claim the
    /// server holds), and never as the owner.
    fn leave_if_under_limit(&mut self, ports: &Ports, server: ServerId, events: &mut Events) -> CoreResult<bool> {
        let Some(me) = self.me.as_ref() else { return Ok(false) };
        let (key, age) = (me.key(), me.profile.effective_age(ports.clock.now_ms()));
        let view = self.view(server)?;
        let under = age.is_some_and(|age| age < view.age_limit().min_age());
        if !under || !view.state.is_member(key) || view.state.role(key) == authority::Role::Owner {
            return Ok(false);
        }
        self.leave_for_age(ports, server, events)?;
        Ok(true)
    }

    /// B6-p: every full record an accepted delete or edit replaced is pruned
    /// to its stub, in memory, in the store and in sync's store. Nothing of
    /// its body (the ciphertext) is kept; nothing of its text was ever
    /// stored.
    fn prune(&mut self, ports: &Ports, server: ServerId) -> CoreResult<()> {
        for channel in self.known(server)? {
            let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
            for id in chat::prunable(log, channel) {
                let log = self.logs.get_mut(&server).ok_or(ErrorCode::Internal)?;
                if let Some(stub) = log.prune(id) {
                    self.db.prune_record(&stub)?;
                    ports.network.prune(id);
                }
            }
        }
        Ok(())
    }

    /// This server's sync secret, from the sealed store.
    fn secret(&self, server: ServerId) -> CoreResult<Option<Zeroizing<[u8; 32]>>> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let key = *me.identity.storage_key().expose_secret();
        self.db.load_server_secret(&key, server)
    }

    fn save_secret(&self, server: ServerId, secret: &[u8; 32]) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let key = *me.identity.storage_key().expose_secret();
        self.db.save_server_secret(&key, server, secret)
    }

    // ---- T17: server secret rotation (docs/design/server-secret-rotation.md)

    /// The latest complete secret rotation authority accepts, assembled,
    /// with the record ID of its last part in linear order. Accepted parts
    /// are grouped by (author, rotation): a part another rotator signs under
    /// someone else's rotation ID never joins, so it can't spoil that
    /// rotation (Security Lead and Tech Lead on #609). A group must be
    /// complete, with every part and no gaps (#592). The group whose last
    /// part comes latest in linear order and that assembles wins. `None`
    /// before the first rotation.
    fn current_secret_rotation(
        &self,
        cipher: &dyn GroupCipher,
        server: ServerId,
    ) -> CoreResult<Option<(crate::ports::OpenedSecret, RecordId)>> {
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        let accepted = &log.resolver.state().secret_rotations;
        if accepted.is_empty() {
            return Ok(None);
        }
        let by_id: HashMap<RecordId, &Record> = log.records.iter().map(|r| (r.id(), r)).collect();
        // (author, rotation) -> its parts, ordered by where each group's
        // latest part sits in linear order.
        let mut groups: Vec<((PublicKey, RecordId), Vec<Record>)> = Vec::new();
        for id in accepted {
            let Some(record) = by_id.get(id) else { continue };
            let Some(Action::SecretRotation { rotation, .. }) = Action::from_record(record) else { continue };
            let key = (record.author(), rotation);
            match groups.iter().position(|(k, _)| *k == key) {
                Some(at) => {
                    let mut group = groups.remove(at);
                    group.1.push((*record).clone());
                    groups.push(group);
                }
                None => groups.push((key, vec![(*record).clone()])),
            }
        }
        // G-53r-2 (SL and TL on #742): the latest one I'd move to. A rotation
        // sealed for me whose `replaces` names no secret I held is skipped,
        // here and so everywhere this is read (the move, the rotate-again
        // decision, the next rotation's `prev`): a forged one never stands
        // in for the real one. Recomputed from the log every round.
        for (_, parts) in groups.iter().rev() {
            let Some(last) = parts.last().map(Record::id) else { continue };
            let Ok(opened) = cipher.open_secret(server, parts) else { continue };
            if self.replaces_a_secret_i_held(cipher, server, &opened, last)? {
                return Ok(Some((opened, last)));
            }
        }
        Ok(None)
    }

    /// G-53r-2: the complete rotations sealed for me, newer than the one I'd
    /// move to, that I skip for their `replaces` (for `exportDiagnostics`).
    fn ignored_secret_rotations(&self, cipher: &dyn GroupCipher, server: ServerId) -> CoreResult<Vec<RecordId>> {
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        let current = self.current_secret_rotation(cipher, server)?.map(|(opened, _)| opened.rotation);
        let by_id: HashMap<RecordId, &Record> = log.records.iter().map(|r| (r.id(), r)).collect();
        let mut groups: BTreeMap<(PublicKey, RecordId), Vec<Record>> = BTreeMap::new();
        let mut order: Vec<(PublicKey, RecordId)> = Vec::new();
        for id in &log.resolver.state().secret_rotations {
            let Some(record) = by_id.get(id) else { continue };
            let Some(Action::SecretRotation { rotation, .. }) = Action::from_record(record) else { continue };
            let key = (record.author(), rotation);
            order.retain(|k| *k != key);
            order.push(key);
            groups.entry(key).or_default().push((*record).clone());
        }
        let mut ignored = Vec::new();
        for key in order.iter().rev() {
            let parts = &groups[key];
            let Ok(opened) = cipher.open_secret(server, parts) else { continue };
            if Some(opened.rotation) == current {
                break;
            }
            if opened.secret.is_some() {
                ignored.push(opened.rotation);
            }
        }
        Ok(ignored)
    }

    /// T17: moves this device to `server`'s new sync secret: the one it
    /// replaces stays, sealed, for [`PREVIOUS_SECRET_FOR_MS`] (Security Lead
    /// T17-W1: sync reads the old secret's frozen prefix read-only, S3/S4),
    /// sync reopens on the new one, and `server.updated` (the invite link
    /// changes). Never logs either secret.
    fn move_to_secret(
        &mut self,
        ports: &Ports,
        server: ServerId,
        (opened, replaced_by): (&crate::ports::OpenedSecret, RecordId),
        events: &mut Events,
    ) -> CoreResult<()> {
        let Some(secret) = &opened.secret else { return Ok(()) };
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let key = *me.identity.storage_key().expose_secret();
        if let Some(old) = self.secret(server)?.filter(|old| **old != **secret) {
            let until = ports.clock.now_ms().saturating_add(PREVIOUS_SECRET_FOR_MS);
            self.db.save_previous_server_secret(&key, server, &old, replaced_by, until, ports.clock.now_ms())?;
        }
        self.save_secret(server, secret)?;
        self.db.set(&secret_rotation_key(server), opened.rotation.as_bytes())?;
        // S3/S4 and the beacon (S5): sync moves to the new secret and keeps
        // reading the old ones' frozen prefixes (`set_previous_secrets`).
        self.open_sync(ports, server)?;
        // S5: the backup follows by itself (its fingerprint covers the
        // secret, so the next round writes it). Invites: see below.
        self.reissue_invites(ports, server, secret)?;
        // A leaver this rotation left out needs no timer any more.
        let recipients = opened.recipients.clone();
        self.forget_leaves_seen(server, |leaver| !recipients.contains(leaver))?;
        events.push(Event::ServerUpdated(self.counted_summary(&*ports.cipher, server)?));
        let me = self.me.as_ref().map(Me::key);
        if me.is_some_and(|me| self.view(server).is_ok_and(|v| v.state.role(me) >= authority::Role::Admin)) {
            events.push(Event::Notice { kind: NoticeKind::InvitesReissued, server_id: model::hex_id(server.as_bytes()) });
        }
        Ok(())
    }

    /// T17: drops the leave-seen time of each accepted Leave in `server`
    /// whose author `forget` picks (no longer a recipient, or everyone on a
    /// purge), so the rows don't outlive their use.
    fn forget_leaves_seen(&self, server: ServerId, forget: impl Fn(&PublicKey) -> bool) -> CoreResult<()> {
        let Some(log) = self.logs.get(&server) else { return Ok(()) };
        for leave in log.records.iter().filter(|r| r.kind() == records::Kind::Leave && forget(&r.author())) {
            self.db.delete(&leave_seen_key(server, leave.id()))?;
        }
        Ok(())
    }

    /// T17 S5 (Q3): every short link sealed the old secret, so they all stop:
    /// the publications I hold or serve for `server` are dropped, and each
    /// live invite of mine gets a new one under the new secret (a new short
    /// link; the full link already carries the new secret). Other members'
    /// invites are re-published by their authors when they move.
    fn reissue_invites(&mut self, ports: &Ports, server: ServerId, secret: &[u8; 32]) -> CoreResult<()> {
        ports.network.drop_server_invites(server);
        let held = self.db.invite_publications(server)?;
        for (invite, _) in &held {
            self.db.delete_invite(server, *invite)?;
        }
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let now = ports.clock.now_ms();
        let mine: Vec<RecordId> = {
            let view = self.view(server)?;
            view.state.invites.keys().copied().filter(|id| view.live_invite_author(*id, now) == Some(me)).collect()
        };
        for invite in mine {
            self.publish_invite(ports, server, invite, secret)?;
        }
        Ok(())
    }

    /// T17: moves to the server's newest sync secret when a rotation sealed
    /// one for me: stored sealed, sync reopened on it, `server.updated` (the
    /// invite link changes). Never logs the secret. Then, as a rotator, makes
    /// a new rotation when the current secret is held by someone no longer a
    /// member (S2 `Required`) or misses a member (S2 `Add`): see
    /// [`Self::secret_rotation_due`].
    fn apply_secret_rotation(&mut self, ports: &Ports, server: ServerId, events: &mut Events) -> CoreResult<()> {
        // The latest rotation I'd move to: one whose `replaces` names no
        // secret I held never counts (`current_secret_rotation`).
        let current = self.current_secret_rotation(&*ports.cipher, server)?;
        if let Some((opened, last_part)) = &current {
            let seen = self.db.get(&secret_rotation_key(server))?.is_some_and(|v| v == opened.rotation.as_bytes());
            if !seen {
                self.move_to_secret(ports, server, (opened, *last_part), events)?;
            }
        }
        for rotation in self.ignored_secret_rotations(&*ports.cipher, server)? {
            if self.rotations_ignored.insert(rotation) {
                // Counts only: no secret, handle or rotation in the log.
                tracing::warn!(target: "mvs::rotation", "a rotation named a secret this device didn't hold: not moving");
            }
        }
        if self.secret_rotation_due(server, current.as_ref())? {
            self.rotate_secret(ports, server, current.as_ref().map(|(opened, _)| opened), events)?;
        }
        Ok(())
    }

    /// G-53r-2 (TL and SL): a member moves to a rotation only when its
    /// `replaces` is the control handle of a secret held before it: the one
    /// this device syncs on, one it kept from an earlier move, or the secret
    /// of the rotation it names as `prev` (opened here: a member offline
    /// through several rotations). Authority can't check this (it holds no
    /// secrets); a part naming anything else, its own new secret included,
    /// moves nobody.
    fn replaces_a_secret_i_held(
        &self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        opened: &crate::ports::OpenedSecret,
        last_part: RecordId,
    ) -> CoreResult<bool> {
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        // Not sealed for me: there's nothing to move to (`move_to_secret`
        // does nothing), so nothing to judge either.
        let Some(new) = &opened.secret else { return Ok(true) };
        let Some(Action::SecretRotation { replaces, .. }) =
            log.records.iter().find(|r| r.id() == last_part).and_then(Action::from_record)
        else {
            return Ok(false);
        };
        let held = self.secret(server)?;
        // Already on it (joined or restored with the current link).
        if held.as_ref().is_some_and(|held| **held == **new) {
            return Ok(true);
        }
        if held.is_some_and(|held| control_handle(&held) == replaces) {
            return Ok(true);
        }
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let key = *me.identity.storage_key().expose_secret();
        let kept = self.db.load_previous_server_secrets(&key, server)?;
        if kept.iter().any(|kept| control_handle(&kept.secret) == replaces) {
            return Ok(true);
        }
        let Some(prev) = opened.prev else { return Ok(false) };
        let accepted = &log.resolver.state().secret_rotations;
        let mut by_author: BTreeMap<PublicKey, Vec<Record>> = BTreeMap::new();
        for id in accepted {
            let Some(part) = log.records.iter().find(|r| r.id() == *id) else { continue };
            if matches!(Action::from_record(part), Some(Action::SecretRotation { rotation, .. }) if rotation == prev) {
                by_author.entry(part.author()).or_default().push(part.clone());
            }
        }
        Ok(by_author.values().any(|parts| {
            cipher
                .open_secret(server, parts)
                .is_ok_and(|p| p.rotation == prev && p.secret.as_ref().is_some_and(|s| control_handle(s) == replaces))
        }))
    }

    /// Whether I should rotate `server`'s secret now. Writing is behind
    /// [`Inner::write_secret_rotation`] (the required-update gate, Tech Lead
    /// on #592). Only a rotator (moderator or above) does, and to keep
    /// moderators from all rotating at once: the owner always; anyone else
    /// only for a removal they signed themselves (their kick).
    /// - No rotation yet: due once anyone was kicked or left, since everyone
    ///   who ever had an invite link holds the server's first secret.
    /// - Otherwise: due when a recipient is no longer a member (S2
    ///   `Required`), or, for the owner, when a member is missing who joined
    ///   through an invite from before the rotation (S2 `Add`, Tech Lead and
    ///   Security Lead on #609): a later invite's link already carries the
    ///   new secret, so ordinary joins rotate nothing. A join whose invite
    ///   can't be placed counts as missing.
    ///
    /// - An admin (SL Q1 on #609) rotates for a leave once it is
    ///   [`ADMIN_LEAVE_ROTATE_MS`] old plus a jitter of its own up to
    ///   [`ADMIN_LEAVE_JITTER_MS`], with no newer rotation: the owner may be away.
    fn secret_rotation_due(
        &self,
        server: ServerId,
        current: Option<&(crate::ports::OpenedSecret, RecordId)>,
    ) -> CoreResult<bool> {
        if !self.write_secret_rotation {
            return Ok(false);
        }
        let Some(me) = self.me.as_ref().map(Me::key) else { return Ok(false) };
        let view = self.view(server)?;
        let state = &view.state;
        if state.closed.is_some() || !state.is_member(me) || state.role(me) < authority::Role::Moderator {
            return Ok(false);
        }
        let owner = state.role(me) == authority::Role::Owner;
        let gone: BTreeSet<PublicKey> = match current {
            Some((opened, _)) => opened.recipients.iter().filter(|k| !state.members.contains(*k)).copied().collect(),
            None => {
                let joined = view.records.iter().filter(|r| r.kind() == records::Kind::Join).map(|r| r.author());
                joined.chain(state.removed.keys().copied()).filter(|k| !state.members.contains(k)).collect()
            }
        };
        let mine = |target: &PublicKey| {
            state.removed.get(target).and_then(|kick| view.records.iter().find(|r| r.id() == *kick)).is_some_and(|r| r.author() == me)
        };
        if !gone.is_empty() && (owner || gone.iter().any(mine)) {
            return Ok(true);
        }
        // SL Q1 on #609: with the owner away, an admin rotates for a leave
        // once it is ADMIN_LEAVE_ROTATE_MS old, plus a jitter of up to
        // ADMIN_LEAVE_JITTER_MS of its own, so admins don't all rotate at once.
        // Checked against this round's view, under the lock that signs.
        if state.role(me) >= authority::Role::Admin {
            let now = self.clock.now_ms();
            let jitter = {
                let seed = blake3::derive_key("mvs/t17-admin-jitter/v1", &[me.as_bytes().as_slice(), server.as_bytes()].concat());
                u64::from_le_bytes(seed[..8].try_into().expect("8 bytes")) % ADMIN_LEAVE_JITTER_MS
            };
            // When this core first saw each accepted Leave, kept in kv: the
            // record's own `ts` is the leaver's to set, and a future one
            // would keep every admin waiting for good (Tech Lead on #630).
            // It is first written on a round with writing on, so after the
            // write flip the day counts from then: later, never sooner.
            let first_seen = |leave: RecordId| -> CoreResult<u64> {
                let key = leave_seen_key(server, leave);
                if let Some(at) = self.db.get(&key)?.and_then(|v| v.try_into().ok()).map(u64::from_le_bytes) {
                    return Ok(at);
                }
                self.db.set(&key, &now.to_le_bytes())?;
                Ok(now)
            };
            for member in &gone {
                let leaves = view
                    .records
                    .iter()
                    .filter(|r| r.author() == *member && r.kind() == records::Kind::Leave && state.accepted.contains(&r.id()));
                for leave in leaves {
                    if now.saturating_sub(first_seen(leave.id())?) >= ADMIN_LEAVE_ROTATE_MS + jitter {
                        return Ok(true);
                    }
                }
            }
        }
        if !owner {
            return Ok(false);
        }
        let Some((opened, last_part)) = current else { return Ok(false) };
        let resolver = &self.logs.get(&server).ok_or(ErrorCode::Internal)?.resolver;
        // The invite each member last joined through.
        let invite_of = |member: &PublicKey| {
            view.records.iter().rev().filter(|r| r.author() == *member).find_map(|r| match Action::from_record(r) {
                Some(Action::Join { invite }) => Some(invite),
                _ => None,
            })
        };
        let stale = |member: &PublicKey| match invite_of(member) {
            // An invite signed after the rotation reaches it.
            Some(invite) => !resolver.reaches(*last_part, &[invite]),
            None => true,
        };
        Ok(state.members.iter().filter(|m| !opened.recipients.contains(*m)).any(stale))
    }

    /// T17: seals a fresh secret for the members now (S2) and signs every
    /// part as its own `SecretRotation`, all or none; then moves to it.
    fn rotate_secret(
        &mut self,
        ports: &Ports,
        server: ServerId,
        current: Option<&crate::ports::OpenedSecret>,
        events: &mut Events,
    ) -> CoreResult<()> {
        let members = self.view(server)?.state.members.clone();
        // G-53r-2: every part names the control handle of the secret the
        // rotation replaces: `current`'s when it was sealed for me (TL nit on
        // #742: the one `prev` names), else the one this device syncs on.
        let replaces = match current.and_then(|opened| opened.secret.as_ref()) {
            Some(secret) => control_handle(secret),
            None => control_handle(&*self.secret(server)?.ok_or(ErrorCode::Internal)?),
        };
        let (epoch, prev) = match current {
            Some(opened) => (opened.epoch.checked_add(1).ok_or(ErrorCode::Internal)?, Some(opened.rotation)),
            None => (0, None),
        };
        let (bodies, _secret) =
            ports.cipher.seal_secret(server, epoch, prev, &members).map_err(|_| ErrorCode::Internal)?;
        let mut actions = Vec::with_capacity(bodies.len());
        for body in &bodies {
            let (rotation, rest) = body.split_at_checked(32).ok_or(ErrorCode::Internal)?;
            let [part, parts, sealed @ ..] = rest else { return Err(ErrorCode::Internal.into()) };
            let rotation = RecordId::from_bytes(rotation.try_into().map_err(|_| ErrorCode::Internal)?);
            actions.push(Action::SecretRotation {
                rotation,
                part: *part,
                parts: *parts,
                sealed: sealed.to_vec(),
                replaces,
            });
        }
        for action in &actions {
            self.publish_control(ports, server, action)?;
        }
        // My own box opens like anyone's: one path for the switch.
        if let Some((opened, last_part)) = self.current_secret_rotation(&*ports.cipher, server)? {
            self.move_to_secret(ports, server, (&opened, last_part), events)?;
        }
        Ok(())
    }

    /// T8-02: a short link for my new invite. A fresh k (kept sealed, S4),
    /// the envelope sealed under it, the publication signed by me (the
    /// invite's author, C1), stored and served and pushed to members.
    fn publish_invite(
        &mut self,
        ports: &Ports,
        server: ServerId,
        invite: RecordId,
        secret: &[u8; 32],
    ) -> CoreResult<Zeroizing<String>> {
        use crate::crypto::invite::{handle, seal, InvitePublication};
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let mut k = Zeroizing::new([0u8; crate::invite_link::KEY_LEN]);
        OsRng.fill_bytes(k.as_mut());
        let h = handle(&k);
        let envelope = seal(&k, &server, &invite, secret);
        let publication = InvitePublication::sign(me.identity.signing_key(), invite, h, envelope)
            .ok_or(ErrorCode::Internal)?;
        let storage = *me.identity.storage_key().expose_secret();
        self.db.save_invite_key(&storage, server, invite, &k)?;
        let bytes = publication.encode();
        self.db.put_invite_publication(server, invite, &bytes)?;
        ports.network.serve_invite(server, h, &bytes, true);
        Ok(crate::invite_link::encode_v1(&k, &server))
    }

    /// T8-02 (S1): serve the publications of `server`'s live invites, and
    /// drop and forget those whose invite died (revoked, expired, used up,
    /// author kicked). Run on every authority change: each sync round, and
    /// right after a revoke. Serving again is harmless (first wins).
    fn refresh_invites(&mut self, ports: &Ports, server: ServerId) -> CoreResult<()> {
        use crate::crypto::invite::InvitePublication;
        let now = ports.clock.now_ms();
        let held = self.db.invite_publications(server)?;
        // A closed server stays listed for 30 days, but none of its invites
        // is live: nobody can join it.
        let closed = self.db.closed_at(server)?.is_some();
        let view = self.view(server)?;
        let mut dead = Vec::new();
        for (invite, bytes) in held {
            let Some(publication) = InvitePublication::decode(&bytes) else {
                dead.push((invite, None));
                continue;
            };
            if !closed && view.live_invite_author(invite, now).is_some() {
                ports.network.serve_invite(server, *publication.handle(), &bytes, false);
            } else {
                dead.push((invite, Some(*publication.handle())));
            }
        }
        for (invite, handle) in dead {
            if let Some(handle) = handle {
                ports.network.drop_invite(handle);
            }
            self.db.delete_invite(server, invite)?;
        }
        Ok(())
    }

    /// T8-02 (C1): a publication a member pushed, kept and served only if
    /// it is for a live invite of a server I'm in and signed by that
    /// invite's author. Served without pushing it on (no loops); members
    /// that bind later get it from sync.
    fn accept_pushed_invite(&mut self, ports: &Ports, server: ServerId, bytes: &[u8]) -> CoreResult<()> {
        use crate::crypto::invite::InvitePublication;
        if !self.db.has_server(server)? || self.db.closed_at(server)?.is_some() {
            return Ok(());
        }
        let Some(publication) = InvitePublication::decode(bytes) else { return Ok(()) };
        let view = self.view(server)?;
        let Some(author) = view.live_invite_author(publication.invite(), ports.clock.now_ms()) else {
            return Ok(());
        };
        if !publication.verify(&author) {
            return Ok(());
        }
        if self.db.put_invite_publication(server, publication.invite(), bytes)? {
            ports.network.serve_invite(server, *publication.handle(), bytes, false);
        }
        Ok(())
    }

    fn summary(&self, server: ServerId) -> CoreResult<ServerSummary> {
        let me = self.me.as_ref().map(Me::key);
        let secret = self.secret(server)?;
        let mut summary = self.view(server)?.summary(me, secret.as_deref());
        summary.update_needed = self.update_needed.contains(&server);
        Ok(summary)
    }

    /// The detector: a validly signed record of a kind this version doesn't
    /// know, which sync rejected. Flags the server (`updateNeeded`, one
    /// `server.updated`) only when it is mine and the author is a current
    /// member: anyone else's could be a forgery meant to nag. Set once per
    /// run; never cleared but by a restart.
    fn note_unknown_record(
        &mut self,
        cipher: &dyn GroupCipher,
        unknown: records::UnknownRecord,
        events: &mut Events,
    ) -> CoreResult<()> {
        let server = unknown.server;
        if self.update_needed.contains(&server) || !self.db.has_server(server)? {
            return Ok(());
        }
        self.load(server)?;
        let view = self.view(server)?;
        if !view.state.members.contains(&unknown.author) || view.is_kicked(&unknown.author) {
            return Ok(());
        }
        self.update_needed.insert(server);
        events.push(Event::ServerUpdated(self.counted_summary(cipher, server)?));
        Ok(())
    }

    /// The stored identity, opened, and every server opened for sync before
    /// any command can publish to it (GAP-4; the sync loop also reopens them
    /// each round).
    fn open_stored(&mut self, ports: &Ports) -> CoreResult<()> {
        let phrase = self.vault.open().map_err(vault_error)?;
        self.me = Some(self.load_me(phrase)?);
        unlock_cipher(ports, self.me.as_ref());
        for server in self.db.servers()? {
            self.load(server)?;
            self.open_sync(ports, server)?;
        }
        self.reconcile_sync(ports)
    }

    /// GAP-27 (part 2): sync's store.db keeps only the servers this device
    /// still syncs. Runs only here: the identity is open and the server
    /// list loaded (any error above returns before it), so never while
    /// locked, on a fresh profile, or after a failed read; and never while
    /// a restore is still bringing servers back (an account replaced by
    /// restore or a device link is wiped whole, never reconciled). `keep`:
    /// my servers whose sync secret row exists (one that won't decrypt is
    /// kept: never judged by what decrypts), and every server whose `Leave`
    /// is still in the outbox. A closed server's row is gone, so it goes.
    /// A join in progress is open in sync, which never purges what's open.
    /// Sync refuses a keep set from another identity.
    fn reconcile_sync(&self, ports: &Ports) -> CoreResult<()> {
        if self.db.get(KV_BACKUP_PENDING)?.is_some() {
            return Ok(());
        }
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let mut keep = BTreeSet::new();
        for server in self.db.servers()? {
            if self.db.has_server_secret(server)? {
                keep.insert(server);
            }
        }
        keep.extend(self.db.leaves()?.into_iter().map(|(server, _)| server));
        ports.network.retain_servers(&crate::ports::store_identity_tag(&me), &keep);
        Ok(())
    }

    /// QA on 0.4.5: the keychain was unavailable at startup (a Secret
    /// Service that started after the core). Asks it again: still failing,
    /// `keyring-unavailable`; working now, the flag clears and a stored
    /// identity is opened as at startup.
    fn recheck_keyring(&mut self, ports: &Ports) -> CoreResult<()> {
        if !self.keyring_unavailable {
            return Ok(());
        }
        let state = self.vault.state().map_err(vault_error)?;
        self.keyring_unavailable = false;
        if state == VaultState::Ready {
            self.open_stored(ports)?;
        }
        Ok(())
    }

    /// Member relays (#368, slice 1): the setting, and what it comes to now.
    /// Forced off, whatever the setting, by the first reason that applies:
    /// the global flag (the signed `flags.json`, slice 3b), then a minor, then
    /// relay-only, then a metered network (the shell's `setMetered`), then
    /// on battery (the shell's `setOnBattery`; on until it first says).
    fn member_relay_now(&mut self, now: u64) -> CoreResult<MemberRelay> {
        let setting = match self.db.get(KV_MEMBER_RELAY)?.as_deref() {
            Some(b"on") => MemberRelaySetting::On,
            Some(b"off") => MemberRelaySetting::Off,
            _ => MemberRelaySetting::Auto,
        };
        let disclosure_seen = self.db.get(KV_MEMBER_RELAY_SEEN)?.is_some();
        let daily_cap_mb = self
            .db
            .get(KV_MEMBER_RELAY_CAP)?
            .and_then(|v| v.try_into().ok())
            .map(u32::from_le_bytes)
            .filter(|mb| MEMBER_RELAY_CAP_MB.contains(mb))
            .unwrap_or(MEMBER_RELAY_CAP_DEFAULT_MB);
        let role = self.relay_role()?;
        // The age claim's rule: an adult only by a trusted birth date (a
        // restored date isn't, until it agrees or its 30 days are up).
        let adult = self.me.as_ref().is_some_and(|me| {
            me.profile.birth_date_trusted && me.profile.effective_age(now).is_some_and(|age| age >= 18)
        });
        let global_off = self.db.get(KV_MEMBER_RELAY_GLOBAL_OFF)?.as_deref() == Some(b"1");
        let reason = if global_off {
            Some(MemberRelayReason::GlobalOff)
        } else if self.me.is_some() && !adult {
            Some(MemberRelayReason::Minor)
        } else if relay_only_in(&self.db)? {
            Some(MemberRelayReason::RelayOnly)
        } else if self.metered {
            Some(MemberRelayReason::Metered)
        } else if self.on_battery {
            Some(MemberRelayReason::OnBattery)
        } else {
            None
        };
        let wanted = match setting {
            MemberRelaySetting::On => true,
            MemberRelaySetting::Off => false,
            MemberRelaySetting::Auto => role,
        };
        // PO on #387: never relaying before the one-time disclosure was
        // acknowledged, whatever the setting (fails closed: slice 2's relay
        // reads only `effective`).
        let effective = self.me.is_some() && reason.is_none() && wanted && disclosure_seen;
        // R1b (PM1, SL on #639 and #646): mapping only by the person's own
        // choice, and only while relaying is effective (so never a minor,
        // relay-only, metered, on battery or under the global off switch).
        let choice = self.db.get(KV_PORT_MAP)?;
        let port_on = choice.as_deref() == Some(b"on");
        let unreachable_long = self.unreachable_since.is_some_and(|since| now.saturating_sub(since) >= PORT_MAP_ASK_AFTER_MS);
        let ask = choice.is_none()
            && effective
            && match setting {
                MemberRelaySetting::On => true,
                MemberRelaySetting::Auto => unreachable_long,
                MemberRelaySetting::Off => false,
            };
        let state = if effective && port_on { self.port_map_state } else { crate::types::PortMapStatus::Off };
        Ok(MemberRelay {
            setting,
            effective,
            reason,
            role,
            disclosure_seen,
            daily_cap_mb,
            // R1: proven reachable (PM5); only meaningful while relaying.
            reachable: effective && self.reachable,
            port_map: crate::types::PortMap { on: port_on, state, ask },
        })
    }

    /// Owner or admin in at least one server I'm still a member of (not
    /// closed, kicked or left), by the log as read so far.
    fn relay_role(&mut self) -> CoreResult<bool> {
        let Some(key) = self.me.as_ref().map(Me::key) else { return Ok(false) };
        for server in self.db.servers()? {
            if self.db.closed_at(server)?.is_some() || self.load(server).is_err() {
                continue;
            }
            let Ok(view) = self.view(server) else { continue };
            let state = &view.state;
            // Kicked is checked on its own too (Security Lead on #389), not
            // only through membership.
            let current = state.is_member(key) && !state.kicked.contains(&key);
            if state.closed.is_none() && current && state.role(key) >= authority::Role::Admin {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `memberRelay.changed` when the value differs from the last one
    /// announced (a role read from the log, a join or leave, relay-only, the
    /// birth date, the setting). Called after every command and sync round.
    fn check_member_relay(&mut self, ports: &Ports, events: &mut Events) {
        match self.member_relay_now(ports.clock.now_ms()) {
            Ok(now) if self.member_relay.as_ref() != Some(&now) => {
                if self.member_relay.is_some() {
                    events.push(Event::MemberRelayChanged(now.clone()));
                }
                // Slice 2: the network relays for members only while this
                // says so (the first check, at start, sets it too). Only
                // when what it reads changes: a reason swapped for another
                // (on battery at start, then metered) tells it nothing new.
                let told = |r: &MemberRelay| (r.effective, r.daily_cap_mb, r.role);
                if self.member_relay.as_ref().map(told) != Some(told(&now)) {
                    ports.network.set_member_relay(now.effective, now.daily_cap_mb, now.role);
                }
                // R1b: the router mapping follows the same gate, and goes the
                // moment relaying stops or pauses (PM1, PM4).
                let map = now.effective && now.port_map.on;
                if self.port_map_told != Some(map) {
                    ports.network.set_port_map(map);
                    self.port_map_told = Some(map);
                }
                self.member_relay = Some(now);
            }
            Ok(_) => {}
            Err(e) => eprintln!("mvs-core: the member relay state wasn't read: {:?}", e.code),
        }
    }

    /// Syncs a loaded server members-only (GAP-4) with its secret and the
    /// channels authority knows. Harmless to repeat; a server without a
    /// stored secret (from before GAP-4) isn't synced.
    fn open_sync(&self, ports: &Ports, server: ServerId) -> CoreResult<()> {
        if let Some(secret) = self.secret(server)? {
            ports.network.open_server(server, &secret, &self.known(server)?);
            // T17 S3/S4: the secrets rotations replaced, still in their keep.
            let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let key = *me.identity.storage_key().expose_secret();
            let now = ports.clock.now_ms();
            let mut previous = self.db.load_previous_server_secrets(&key, server)?;
            previous.retain(|p| p.until_ms > now);
            ports.network.set_previous_secrets(server, &previous);
        }
        Ok(())
    }

    /// The channels authority knows for a loaded server.
    fn known(&self, server: ServerId) -> CoreResult<BTreeSet<ChannelId>> {
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        Ok(chat::known_channels(server, log.resolver.state()))
    }

    /// G-29: `who` may read and post in `channel` of `server` now: one of
    /// my servers, not closed; a member, not kicked; a channel authority
    /// knows; 18+ only with an accepted 18+ claim.
    fn may_type(&mut self, who: PublicKey, server: ServerId, channel: ChannelId) -> bool {
        if !self.db.has_server(server).unwrap_or(false) || self.load(server).is_err() {
            return false;
        }
        let Ok(known) = self.known(server) else { return false };
        let state = self.logs[&server].resolver.state();
        state.closed.is_none()
            && state.members.contains(&who)
            && !state.kicked.contains(&who)
            && known.contains(&channel)
            && (!state.channels.get(&channel).is_some_and(|c| c.adult) || state.adults.contains(&who))
    }

    /// G-29: sends each of `sends` to the online members who may read its
    /// channel (me excluded). Best effort; nothing without a transport or
    /// an identity.
    fn send_typing(&mut self, now: u64, sends: Vec<typing::Outgoing>) {
        use voice::Members as _;
        let Some(net) = self.typing.net() else { return };
        let Some(key) = self.me.as_ref().map(|me| me.identity.signing_key().clone()) else { return };
        for send in sends {
            let blob = typing::seal(&key, send.server, send.channel, send.on, now);
            for to in self.audience(send.server) {
                if self.may_type(to, send.server, send.channel) {
                    net.send(to, blob.clone());
                }
            }
        }
    }

    /// G-29: a `typing` event for each channel whose typers changed.
    fn typing_events(&mut self, events: &mut Events) {
        for (channel, who) in self.typing.changed() {
            events.push(Event::Typing {
                channel_id: model::hex_id(channel.as_bytes()),
                user_ids: who.iter().map(|k| model::hex_id(k.as_bytes())).collect(),
            });
        }
    }

    /// G-29: "Show others when I'm typing" (local, default on).
    fn typing_indicator(&self) -> bool {
        self.db.get(KV_TYPING_INDICATOR).ok().flatten().as_deref() != Some(b"0".as_slice())
    }

    /// The first time a server is synced: what is already there counts as
    /// announced (the UI reads history with `getMessages`).
    fn seed_announced(&mut self, cipher: &dyn GroupCipher, server: ServerId) -> CoreResult<()> {
        if self.announced.contains_key(&server) {
            return Ok(());
        }
        let me = self.me.as_ref().map(Me::key);
        let mut seen = HashMap::new();
        for channel in self.known(server)? {
            for s in self.shown(cipher, server, channel)? {
                seen.insert(
                    s.record.id(),
                    announced(&s, me, &Status { net: &*self.net, db: &self.db }),
                );
            }
        }
        self.announced.insert(server, seen);
        Ok(())
    }

    /// `message.added` for messages not announced yet, `message.updated` for
    /// those whose edit or deletion changed since.
    fn announce(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        events: &mut Events,
    ) -> CoreResult<()> {
        let me = self.me.as_ref().map(Me::key);
        let members = self.view(server)?.state.members.clone();
        // Channels with a new message from someone else: their unread
        // counts changed (owner bug, v0.4.1: without these events the UI's
        // dots drifted from the read marker and stuck).
        let mut fresh = Vec::new();
        for channel in self.known(server)? {
            let shown = self.shown(cipher, server, channel)?;
            let seen = self.announced.entry(server).or_default();
            for (index, s) in shown.iter().enumerate() {
                let state = announced(s, me, &Status { net: &*self.net, db: &self.db });
                let new = !seen.contains_key(&s.record.id());
                if new && Some(s.record.author()) != me {
                    // G-29: their message arrived; they're done typing.
                    self.typing.gone(s.record.author(), channel);
                }
                let event = match seen.insert(s.record.id(), state.clone()) {
                    None if Some(s.record.author()) != me && !fresh.contains(&channel) => {
                        fresh.push(channel);
                        Event::MessageAdded(message_json(
                            s,
                            index,
                            channel,
                            me,
                            &Status { net: &*self.net, db: &self.db },
                            &members,
                        ))
                    }
                    None => Event::MessageAdded(message_json(
                        s,
                        index,
                        channel,
                        me,
                        &Status { net: &*self.net, db: &self.db },
                        &members,
                    )),
                    Some(old) if old != state => Event::MessageUpdated(message_json(
                        s,
                        index,
                        channel,
                        me,
                        &Status { net: &*self.net, db: &self.db },
                        &members,
                    )),
                    Some(_) => continue,
                };
                events.push(event);
            }
        }
        if !fresh.is_empty() {
            let mut channels: Vec<Channel> = self.view(server)?.channels(me);
            channels.retain(|c| {
                model::parse_hex32(&c.id).is_some_and(|id| fresh.contains(&ChannelId::from_bytes(id)))
            });
            self.fill_unread(cipher, server, &mut channels)?;
            events.extend(channels.into_iter().map(Event::ChannelUpdated));
            events.push(Event::ServerUpdated(self.counted_summary(cipher, server)?));
        }
        self.typing_events(events);
        Ok(())
    }

    /// The server's summary with its unread dot and mention badge (G-21,
    /// G-24): what `listServers` returns and `server.updated` carries after
    /// new messages or `markRead`.
    fn counted_summary(&mut self, cipher: &dyn GroupCipher, server: ServerId) -> CoreResult<ServerSummary> {
        let mut summary = self.summary(server)?;
        let me = self.me.as_ref().map(Me::key);
        let mut channels = self.view(server)?.channels(me);
        self.fill_unread(cipher, server, &mut channels)?;
        summary.unread = channels.iter().any(|c| c.unread);
        summary.mentions = channels.iter().map(|c| c.mentions).fold(0, u32::saturating_add);
        Ok(summary)
    }

    /// Seals `text` for `channel`'s members. If no key is usable yet, a
    /// moderator or above rotates first; anyone else gets `not-allowed`.
    /// Whether a refused seal in `server` only means the key hasn't reached
    /// me yet: I'm a current member of an open server who can't rotate
    /// (`seal`'s `not-allowed` for anyone else is final).
    /// Holds a message until its channel key reaches me (`send_message`),
    /// shown after the channel's stored messages.
    fn hold_for_key(
        &mut self,
        ports: &Ports,
        server: ServerId,
        channel: ChannelId,
        body: &str,
    ) -> CoreResult<Message> {
        let author = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        // Bounded (tech lead): past the cap, the plain refusal.
        if self.key_pending.iter().filter(|p| p.channel == channel && !p.failed).count() >= MAX_KEY_PENDING {
            return Err(ErrorCode::NotAllowed.into());
        }
        let mut tag = [0u8; 8];
        OsRng.fill_bytes(&mut tag);
        let held = KeyPending {
            id: format!("{KEY_PENDING_PREFIX}{}", hex::encode(tag)),
            server,
            channel,
            author,
            body: Zeroizing::new(body.to_owned()),
            created_at: ports.clock.now_ms(),
            failed: false,
        };
        let index = self.message_count(&*ports.cipher, server, channel)?
            + self.key_pending.iter().filter(|p| p.channel == channel).count();
        let message = held.message(index);
        self.key_pending.push(held);
        Ok(message)
    }

    /// The sync loop's part (`sync_now`): each held message whose key has
    /// come is sealed and sent (`message.updated` with `replaces`, then
    /// listed like any other); one still without it after
    /// [`KEY_PENDING_FOR`], or that can no longer be sent (kicked, left,
    /// closed), turns `failed` (`message.updated`, `notice: rekey-waiting`)
    /// and stays listed until a restart.
    fn send_key_pending(&mut self, ports: &Ports, events: &mut Events) -> CoreResult<()> {
        let now = ports.clock.now_ms();
        let mut i = 0;
        while i < self.key_pending.len() {
            if self.key_pending[i].failed {
                i += 1;
                continue;
            }
            let (server, channel) = (self.key_pending[i].server, self.key_pending[i].channel);
            let body = self.key_pending[i].body.clone();
            let waiting = self.db.has_server(server)? && {
                self.load(server)?;
                // Still within a join re-key's wait: neither sent nor failed.
                if self.waits_for_join_key(ports, server, channel)? {
                    i += 1;
                    continue;
                }
                match self.seal_with(ports, server, channel, body.as_bytes(), false) {
                    Ok(sealed) => {
                        let held = self.key_pending.remove(i);
                        let record =
                            self.sign_in_channel(ports, server, channel, None, Kind::Message, sealed)?;
                        self.store(server, record.clone())?;
                        ports.network.publish(&record);
                        let mut message = self.message(&*ports.cipher, server, channel, record.id())?;
                        message.replaces = Some(held.id);
                        events.push(Event::MessageUpdated(message));
                        continue;
                    }
                    Err(e) => e.code == ErrorCode::NotAllowed && self.awaiting_key(server)?,
                }
            };
            let held = &self.key_pending[i];
            let expired = now.saturating_sub(held.created_at) >= KEY_PENDING_FOR.as_millis() as u64;
            if !waiting || expired {
                self.key_pending[i].failed = true;
                let index = self.message_count(&*ports.cipher, server, channel)?
                    + self.key_pending[..i].iter().filter(|p| p.channel == channel).count();
                events.push(Event::MessageUpdated(self.key_pending[i].message(index)));
                events.push(Event::Notice {
                    kind: NoticeKind::RekeyWaiting,
                    server_id: model::hex_id(server.as_bytes()),
                });
            }
            i += 1;
        }
        // Failed ones are bounded too (sec-lead): beyond MAX_KEY_PENDING in
        // a channel, the oldest are dropped, their text with them.
        let channels: BTreeSet<ChannelId> = self.key_pending.iter().map(|p| p.channel).collect();
        for channel in channels {
            let failed = self.key_pending.iter().filter(|p| p.channel == channel && p.failed).count();
            let mut extra = failed.saturating_sub(MAX_KEY_PENDING);
            self.key_pending.retain(|p| {
                let drop = extra > 0 && p.channel == channel && p.failed;
                extra -= usize::from(drop);
                !drop
            });
        }
        Ok(())
    }

    /// LM-2 (SL and TL, lan-first-message P1): a message I sealed before
    /// I applied someone's Join never reaches them: they weren't a reader,
    /// and no rotation ever gives them that epoch (D30). So, for each
    /// accepted Join of X, I re-seal my own messages that:
    /// - don't reach the Join (it isn't in their `auth_deps`' past);
    /// - have `ts ≥ Join.ts − 60 s`, and I sent them at most 10 min before
    ///   I applied the Join (a backdated Join gets at most that);
    /// - are in a channel X reads now (18+: adults), and that I never
    ///   edited (bar earlier re-seals) or deleted.
    ///
    /// Each is a `MessageEdit` with the same text and the original's `ts`,
    /// sealed for the current readers only once the join re-key covers X,
    /// never by rotating past a removal. A Join of someone no longer a
    /// member re-seals nothing. At most 50 per channel per Join and 100 a
    /// minute. The text is read back from my log; nothing is held, and no
    /// text or key is logged.
    fn reseal_for_joins(&mut self, ports: &Ports) {
        let Some(me) = self.me.as_ref().map(Me::key) else { return };
        let now = ports.clock.now_ms();
        let servers = match self.db.servers() {
            Ok(servers) => servers,
            Err(_) => return,
        };
        for server in servers {
            if let Err(e) = self.reseal_server(ports, server, me, now) {
                tracing::debug!(target: "mvs::keys", code = ?e.code, "re-seal for a join skipped this round");
            }
        }
        let over: Vec<(ServerId, RecordId)> = self
            .reseal
            .iter()
            .filter(|(_, r)| now.saturating_sub(r.applied_at) >= RESEAL_SENT_WITHIN_MS)
            .map(|(k, _)| *k)
            .collect();
        for key in over {
            self.reseal.remove(&key);
            if self.reseal_done.len() >= RESEAL_DONE_MAX {
                self.reseal_done.clear();
            }
            self.reseal_done.insert(key.1);
        }
    }

    fn reseal_server(&mut self, ports: &Ports, server: ServerId, me: PublicKey, now: u64) -> CoreResult<()> {
        self.load(server)?;
        let view = self.view(server)?;
        if !view.state.is_member(me) || view.is_kicked(&me) || view.state.closed.is_some() {
            return Ok(());
        }
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        let joins: Vec<(RecordId, PublicKey, u64)> = log
            .records
            .iter()
            .filter(|r| r.kind() == Kind::Join && r.author() != me && view.state.accepted.contains(&r.id()))
            .filter(|r| !self.reseal_done.contains(&r.id()))
            .map(|r| (r.id(), r.author(), r.ts()))
            .collect();
        // Every Join first, so one re-seal can count for all it covers.
        // `applied_at` is this process's first sight: after a restart an
        // old Join looks freshly applied. That's harmless: a message I sent
        // after I first applied it reaches it (its `auth_deps` were my heads
        // then), so `reaches` leaves it out; only messages that truly never
        // reached the Join qualify, still within `ts ≥ Join.ts − 60 s`.
        for (join, joiner, _) in &joins {
            self.reseal.entry((server, *join)).or_insert_with(|| Reseal {
                applied_at: now,
                joiner: *joiner,
                sealed: HashSet::new(),
                per_channel: HashMap::new(),
            });
        }
        for (join, joiner, join_ts) in joins {
            let entry = self.reseal.get(&(server, join)).ok_or(ErrorCode::Internal)?;
            let applied_at = entry.applied_at;
            let done = entry.sealed.clone();
            let view = self.view(server)?;
            // A concurrent removal of the joiner: nothing for them.
            if !view.state.members.contains(&joiner) {
                continue;
            }
            let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
            // Edited (other than by a re-seal) or deleted: never re-sealed.
            let mut touched: HashSet<RecordId> = HashSet::new();
            let mine: HashMap<RecordId, u64> = log
                .channel
                .iter()
                .filter(|r| r.kind() == Kind::Message && r.author() == me)
                .map(|r| (r.id(), r.ts()))
                .collect();
            for r in &log.channel {
                let Some(of) = chat::target(r) else { continue };
                let Some(&ts) = mine.get(&of) else { continue };
                let reseal = r.kind() == Kind::MessageEdit && r.author() == me && r.ts() == ts;
                if !reseal && matches!(r.kind(), Kind::MessageEdit | Kind::MessageDelete) {
                    touched.insert(of);
                }
            }
            // B7-k (Tech Lead, child safety): for a joiner who isn't an adult,
            // a channel that was ever 18+ re-seals only messages whose deps
            // reach its latest edit back to plain; none without one. Nothing
            // from its 18+ time ever reaches them.
            // Each ever-18+ channel's latest edit back to plain, found once per
            // Join (dev-sync on #635): the one with every other plain edit
            // for that channel in its past; None (none, or concurrent ones)
            // fails closed.
            let latest_plain: HashMap<ChannelId, Option<RecordId>> = if view.state.adults.contains(&joiner) {
                HashMap::new()
            } else {
                let mut plain: HashMap<ChannelId, Vec<RecordId>> = HashMap::new();
                for e in log.records.iter().filter(|e| view.state.accepted.contains(&e.id())) {
                    if let Some(Action::ChannelEdit { channel, adult: false, .. }) = Action::from_record(e) {
                        plain.entry(channel).or_default().push(e.id());
                    }
                }
                view.state
                    .adult_edits
                    .keys()
                    .map(|channel| {
                        let edits = plain.remove(channel).unwrap_or_default();
                        let latest =
                            edits.iter().find(|p| edits.iter().all(|o| o == *p || log.resolver.reaches(*o, &[**p])));
                        (*channel, latest.copied())
                    })
                    .collect()
            };
            let after_plain = |r: &Record, channel: ChannelId| match latest_plain.get(&channel) {
                None => true,
                Some(Some(edit)) => log.resolver.reaches(*edit, r.auth_deps()),
                Some(None) => false,
            };
            // G-52 (forward-only lowering): for a joiner who isn't an adult,
            // in a server that was ever 18+, only messages written after the
            // latest lowering, so their deps reach it; nothing from the 18+
            // time is ever re-sealed to them.
            let ever_adult = log.genesis_min >= 18 || view.state.age_raise.is_some();
            let lowered_at = if ever_adult && !view.state.adults.contains(&joiner) {
                let lowerings: Vec<RecordId> = log
                    .records
                    .iter()
                    .filter(|r| view.state.accepted.contains(&r.id()))
                    .filter(|r| matches!(Action::from_record(r), Some(Action::ServerAgeLimit { min }) if min < 18))
                    .map(|r| r.id())
                    .collect();
                // The owner signs them in a chain: the latest reaches the rest.
                let latest = lowerings.iter().find(|l| lowerings.iter().all(|o| o == *l || log.resolver.reaches(*o, &[**l])));
                Some(latest.copied())
            } else {
                None
            };
            let after_lowering = |r: &Record| match lowered_at {
                None => true,
                Some(Some(lowering)) => log.resolver.reaches(lowering, r.auth_deps()),
                Some(None) => false,
            };
            // RA-7 (GAP-29, sec-lead #755): a returner (a member with an
            // accepted Kick) never gets a message from its kicked window. A
            // re-seal is sealed for every reader whose key is in place, not
            // only this joiner, so the rule covers every returner who is a
            // member now, whoever's Join this is: for each accepted kick of
            // one, the message's deps reach an accepted Unban of that key with
            // that kick in its past (sent knowing it was let back). A message
            // from the kicked window, or concurrent with the lifting Unban,
            // never qualifies, whatever `Join.ts` claims. With no returner
            // among the members, nothing changes.
            let mut kicks: Vec<(PublicKey, RecordId)> = Vec::new();
            let mut unbans: Vec<(PublicKey, RecordId)> = Vec::new();
            for e in log.records.iter().filter(|e| view.state.accepted.contains(&e.id())) {
                match Action::from_record(e) {
                    Some(Action::Kick { target, .. }) if view.state.members.contains(&target) => {
                        kicks.push((target, e.id()))
                    }
                    Some(Action::Unban { target }) if view.state.members.contains(&target) => {
                        unbans.push((target, e.id()))
                    }
                    _ => {}
                }
            }
            let lifted_by: Vec<Vec<RecordId>> = kicks
                .iter()
                .map(|(key, kick)| {
                    unbans
                        .iter()
                        .filter(|(of, unban)| of == key && log.resolver.reaches(*kick, &[*unban]))
                        .map(|(_, unban)| *unban)
                        .collect()
                })
                .collect();
            let after_unban = |r: &Record| {
                lifted_by.iter().all(|lifts| lifts.iter().any(|u| log.resolver.reaches(*u, r.auth_deps())))
            };
            let mut by_channel: BTreeMap<ChannelId, Vec<(RecordId, u64)>> = BTreeMap::new();
            for r in &log.channel {
                let Scope::Channel(channel) = r.scope() else { continue };
                let fits = r.kind() == Kind::Message
                    && r.author() == me
                    && r.ts() >= join_ts.saturating_sub(RESEAL_BEFORE_JOIN_MS)
                    && applied_at.saturating_sub(r.ts()) <= RESEAL_SENT_WITHIN_MS
                    && !done.contains(&r.id())
                    && !touched.contains(&r.id())
                    && !log.resolver.reaches(join, r.auth_deps())
                    && after_plain(r, channel)
                    && after_lowering(r)
                    && after_unban(r);
                if fits && channel_readers(&view, channel).contains(&joiner) {
                    by_channel.entry(channel).or_default().push((r.id(), r.ts()));
                }
            }
            for (channel, messages) in by_channel {
                // Only once the join re-key covers them (#517's wait).
                if self.waits_for_join_key(ports, server, channel)?
                    || ports.cipher.missing_readers(server, channel).contains(&joiner)
                {
                    continue;
                }
                // Who a re-seal now reaches: every reader whose key is in
                // place. One re-seal covers each such joiner's Join too.
                let missing: HashSet<PublicKey> = ports.cipher.missing_readers(server, channel).into_iter().collect();
                let covered: HashSet<PublicKey> =
                    channel_readers(&self.view(server)?, channel).into_iter().filter(|r| !missing.contains(r)).collect();
                let shown = self.shown(&*ports.cipher, server, channel)?;
                for (target, ts) in messages {
                    let entry = self.reseal.get(&(server, join)).ok_or(ErrorCode::Internal)?;
                    if entry.per_channel.get(&channel).copied().unwrap_or(0) >= RESEAL_PER_CHANNEL {
                        break;
                    }
                    while self.reseal_sent.front().is_some_and(|at| now.saturating_sub(*at) >= 60_000) {
                        self.reseal_sent.pop_front();
                    }
                    if self.reseal_sent.len() >= RESEAL_PER_MINUTE {
                        return Ok(());
                    }
                    let Some(text) = shown
                        .iter()
                        .find(|s| s.record.id() == target && !s.deleted && s.unreadable.is_none())
                        .map(|s| Zeroizing::new(s.text.clone()))
                    else {
                        continue;
                    };
                    let sealed = self.seal_with(ports, server, channel, text.as_bytes(), false)?;
                    let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
                    let seq = chat::channel_seq(log, channel, &me);
                    let deps = chat::deps_with(log, channel, target);
                    let auth = auth_deps(&self.view(server)?);
                    let body = [target.as_bytes().as_slice(), &sealed].concat();
                    let record = self.sign_channel(server, channel, seq, deps, auth, ts, Kind::MessageEdit, body)?;
                    let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
                    if !chat::would_accept(log, &record) {
                        continue;
                    }
                    self.store(server, record.clone())?;
                    ports.network.publish(&record);
                    self.reseal_sent.push_back(now);
                    let entry = self.reseal.get_mut(&(server, join)).ok_or(ErrorCode::Internal)?;
                    *entry.per_channel.entry(channel).or_default() += 1;
                    for ((at, _), other) in self.reseal.iter_mut() {
                        if *at == server && covered.contains(&other.joiner) {
                            other.sealed.insert(target);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether a new message in `channel` should wait for a join re-key:
    /// some current members can't read its key yet, for less than
    /// [`JOIN_KEY_WAIT`] so far. Sealed now, the message would never reach
    /// them (lost-message P1). A moderator's sync round makes that re-key
    /// (GAP-8 bucket); everyone else's arrives with it.
    fn waits_for_join_key(&mut self, ports: &Ports, server: ServerId, channel: ChannelId) -> CoreResult<bool> {
        let members = self.view(server)?.state.members.clone();
        let cipher = &*ports.cipher;
        cipher.membership_changed(server, &members);
        chat::sync_cipher(cipher, server, self.logs.get(&server).ok_or(ErrorCode::Internal)?);
        let missing: BTreeSet<PublicKey> = cipher.missing_readers(server, channel).into_iter().collect();
        if missing.is_empty() {
            self.join_key_wait.remove(&(server, channel));
            return Ok(false);
        }
        let now = ports.clock.now_ms();
        let wait = self.join_key_wait.entry((server, channel)).or_insert_with(|| (missing.clone(), now));
        // Someone missing who wasn't before (a later joiner): its own wait,
        // from now. The same set (or fewer) keeps counting from its start.
        if !missing.is_subset(&wait.0) {
            *wait = (missing.clone(), now);
        }
        if now.saturating_sub(wait.1) < JOIN_KEY_WAIT.as_millis() as u64 {
            return Ok(true);
        }
        let missing = missing.len();
        tracing::info!(target: "mvs::keys", missing, "join key wait over: sending under the current key");
        Ok(false)
    }

    fn awaiting_key(&self, server: ServerId) -> CoreResult<bool> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let view = self.view(server)?;
        Ok(view.state.is_member(me)
            && !view.is_kicked(&me)
            && view.state.closed.is_none()
            && view.state.role(me) < authority::Role::Moderator)
    }

    fn seal(
        &mut self,
        ports: &Ports,
        server: ServerId,
        channel: ChannelId,
        plaintext: &[u8],
    ) -> CoreResult<Vec<u8>> {
        self.seal_with(ports, server, channel, plaintext, true)
    }

    /// [`Self::seal`]; `sync: false` when [`Self::waits_for_join_key`] has
    /// just given the cipher the members and rotations (dev-identity on
    /// #517: not twice per send).
    fn seal_with(
        &mut self,
        ports: &Ports,
        server: ServerId,
        channel: ChannelId,
        plaintext: &[u8],
        sync: bool,
    ) -> CoreResult<Vec<u8>> {
        let cipher = &*ports.cipher;
        let key = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let view = self.view(server)?;
        let members = view.state.members.clone();
        let readers = channel_readers(&view, channel);
        let may_rotate = view.state.role(key) >= authority::Role::Moderator;
        let auth_deps = auth_deps(&view);
        if sync {
            cipher.membership_changed(server, &members);
            chat::sync_cipher(cipher, server, self.logs.get(&server).ok_or(ErrorCode::Internal)?);
        }
        match cipher.encrypt(server, channel, plaintext) {
            Err(CipherError::NoKey | CipherError::RotationRequired) if may_rotate => {
                // Fail closed: no rotation, no message (`not-allowed`).
                // B7-k: an 18+ channel's key goes to its adult readers only.
                self.rotate_channel(ports, server, channel, &readers, &auth_deps)
                    .map_err(|_| CoreError::from(ErrorCode::NotAllowed))?;
                cipher.encrypt(server, channel, plaintext).map_err(cipher_error)
            }
            other => other.map_err(cipher_error),
        }
    }

    /// A new record of mine in `channel`, on its heads (plus `target` for an
    /// edit or delete) and our latest control heads.
    fn sign_in_channel(
        &self,
        ports: &Ports,
        server: ServerId,
        channel: ChannelId,
        target: Option<RecordId>,
        kind: Kind,
        body: Vec<u8>,
    ) -> CoreResult<Record> {
        let key = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        let seq = chat::channel_seq(log, channel, &key);
        let deps = match target {
            Some(target) => chat::deps_with(log, channel, target),
            None => chat::channel_deps(log, channel),
        };
        let auth_deps = auth_deps(&self.view(server)?);
        self.sign_channel(server, channel, seq, deps, auth_deps, ports.clock.now_ms(), kind, body)
    }

    /// Signs an edit or delete of `target`; `not-allowed` unless authority
    /// would accept it (dry run), so a refused one is never stored or sent.
    #[allow(clippy::too_many_arguments)]
    fn tombstone_or_edit(
        &mut self,
        ports: &Ports,
        events: &mut Events,
        server: ServerId,
        channel: ChannelId,
        target: RecordId,
        kind: Kind,
        body: Vec<u8>,
    ) -> CoreResult<()> {
        let record = self.sign_in_channel(ports, server, channel, Some(target), kind, body)?;
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        if !chat::would_accept(log, &record) {
            return Err(ErrorCode::NotAllowed.into());
        }
        self.store(server, record.clone())?;
        ports.network.publish(&record);
        let message = self.message(&*ports.cipher, server, channel, target)?;
        self.prune(ports, server)?;
        events.push(Event::MessageUpdated(message));
        Ok(())
    }

    /// The `Message` record `message_id` in one of my servers' known
    /// channels; `not-found` otherwise.
    /// Also a message pruned to its stub (B6-p): then no full record.
    fn find_message(
        &mut self,
        message_id: &str,
    ) -> CoreResult<(ServerId, ChannelId, RecordId, Option<Record>)> {
        let id =
            model::parse_hex32(message_id).map(RecordId::from_bytes).ok_or(ErrorCode::NotFound)?;
        for server in self.db.servers()? {
            self.load(server)?;
            let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
            let known = chat::known_channels(server, log.resolver.state());
            let in_known = |kind: Kind, scope: Scope| {
                kind == Kind::Message && matches!(scope, Scope::Channel(c) if known.contains(&c))
            };
            if let Some(r) =
                log.channel.iter().find(|r| r.id() == id && in_known(r.kind(), r.scope()))
            {
                let Scope::Channel(channel) = r.scope() else { unreachable!("matched") };
                return Ok((server, channel, id, Some(r.clone())));
            }
            if let Some(s) = log.stubs.get(&id).filter(|s| in_known(s.kind(), s.scope())) {
                let Scope::Channel(channel) = s.scope() else { unreachable!("matched") };
                return Ok((server, channel, id, None));
            }
        }
        Err(ErrorCode::NotFound.into())
    }

    /// One shown message as JSON, with its index; `internal` if it isn't
    /// shown (it should be: we just wrote it or it was found).
    fn message(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        channel: ChannelId,
        id: RecordId,
    ) -> CoreResult<Message> {
        self.seed_announced(cipher, server)?;
        let me = self.me.as_ref().map(Me::key);
        let shown = self.shown(cipher, server, channel)?;
        let (index, s) = shown
            .iter()
            .enumerate()
            .find(|(_, s)| s.record.id() == id)
            .ok_or(ErrorCode::Internal)?;
        // Announced by the command itself; sync won't repeat it.
        let state = announced(s, me, &Status { net: &*self.net, db: &self.db });
        self.announced.entry(server).or_default().insert(s.record.id(), state);
        let members = self.view(server)?.state.members.clone();
        Ok(message_json(s, index, channel, me, &Status { net: &*self.net, db: &self.db }, &members))
    }

    /// A fresh key for `channel`, for `members` (we must be a moderator or
    /// above). Every part is signed once, stored with the others in one
    /// transaction, and only then published: a failure publishes nothing
    /// (#91). A later attempt makes a new rotation, never re-signs a part.
    fn rotate_channel(
        &mut self,
        ports: &Ports,
        server: ServerId,
        channel: ChannelId,
        members: &BTreeSet<PublicKey>,
        auth_deps: &[RecordId],
    ) -> CoreResult<()> {
        // RU1: nothing signed while a required update is pending.
        self.may_sign()?;
        let cipher = &*ports.cipher;
        let parts = cipher.rotate(server, channel, members).map_err(cipher_error)?;
        let key = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        let seq = chat::channel_seq(log, channel, &key);
        let deps = chat::channel_deps(log, channel);
        let mut signed = Vec::new();
        for (i, part) in parts.into_iter().enumerate() {
            signed.push(self.sign_channel(
                server,
                channel,
                seq + i as u64,
                deps.clone(),
                auth_deps.to_vec(),
                ports.clock.now_ms(),
                Kind::KeyRotation,
                part,
            )?);
        }
        self.db.put_records(&signed)?;
        let log = self.logs.get_mut(&server).ok_or(ErrorCode::Internal)?;
        for record in &signed {
            log.add(record.clone());
        }
        let started = std::time::Instant::now();
        for record in &signed {
            ports.network.publish(record);
        }
        let publish_ms = started.elapsed().as_millis() as u64;
        tracing::debug!(target: "mvs::keys", parts = signed.len(), readers = members.len(), publish_ms, "re-key published");
        chat::sync_cipher(cipher, server, log);
        self.keyed_for.insert((server, channel), members.clone());
        Ok(())
    }

    /// After members were removed (a kick or revoke, ours or read): every
    /// known channel whose key removed members still hold gets a fresh one
    /// if we may rotate (`notice: encryption-renewed`); otherwise the UI
    /// learns it waits for a moderator (`notice: rekey-waiting`). After
    /// joins: re-keyed for the new members as the server's token bucket
    /// allows (`crate::rekey`).
    fn rekey(&mut self, ports: &Ports, server: ServerId, events: &mut Events) -> CoreResult<()> {
        // Waiting only if this round says so: an early return or error (no
        // longer a member, may no longer rotate) never leaves it waiting.
        self.join_waiting.remove(&server);
        let Some(me) = self.me.as_ref().map(Me::key) else { return Ok(()) };
        let view = self.view(server)?;
        if !view.state.is_member(me) {
            return Ok(());
        }
        let members = view.state.members.clone();
        let may_rotate = view.state.role(me) >= authority::Role::Moderator;
        let auth_deps = auth_deps(&view);
        let cipher = &*ports.cipher;
        cipher.membership_changed(server, &members);
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        chat::sync_cipher(cipher, server, log);
        let server_id = model::hex_id(server.as_bytes());
        // B7-k: each channel's readers; an 18+ channel's are its adults.
        let channels = self.known(server)?;
        let view = self.view(server)?;
        let readers: HashMap<ChannelId, BTreeSet<PublicKey>> =
            channels.iter().map(|c| (*c, channel_readers(&view, *c))).collect();
        // Channels a join left stale: re-keyed together, for one token.
        let mut joined = Vec::new();
        for channel in channels {
            let members = &readers[&channel];
            // A probe: an empty plaintext, never sent.
            let probe = cipher.encrypt(server, channel, b"");
            if probe != Err(CipherError::RotationRequired) {
                // v0.2.0 smoke: no key yet, or members joined since we keyed it
                // (unknown after a restart: once). A moderator or above keys the
                // channel for everyone now, so a joiner can write and read
                // without waiting for a moderator to send first. A failure only
                // leaves things as they were: the next round tries again.
                let stale = self.keyed_for.get(&(server, channel)) != Some(members);
                let no_key = probe == Err(CipherError::NoKey);
                // Latency (TL plan): why this channel is or isn't re-keyed.
                let reason = match (may_rotate, no_key, probe.is_ok() && stale, members.len() > 1) {
                    (false, _, _, _) => "not a rotator",
                    (_, _, _, false) => "only me",
                    (_, true, _, _) => "no key yet",
                    (_, _, true, _) => "readers changed",
                    _ => "up to date",
                };
                // Only the reasons that lead to a re-key, not every channel each round.
                if matches!(reason, "no key yet" | "readers changed") {
                    tracing::debug!(target: "mvs::keys", reason, readers = members.len(), "re-key check");
                }
                if may_rotate && (no_key || (probe.is_ok() && stale)) && members.len() > 1 {
                    joined.push(channel);
                } else if !may_rotate && no_key {
                    // A joiner without a key yet: waiting for a moderator, not ready.
                    let kind = NoticeKind::RekeyWaiting;
                    events.push(Event::Notice { kind, server_id: server_id.clone() });
                }
                continue;
            }
            // A kick, leave or revoke: never waits, spends no token.
            // Fail closed: a rotation that didn't happen is never announced as
            // one, and the channel stays blocked by `RotationRequired` until the
            // next sync or send retries.
            let renewed = may_rotate
                && self.rotate_channel(ports, server, channel, members, &auth_deps).is_ok();
            let kind =
                if renewed { NoticeKind::EncryptionRenewed } else { NoticeKind::RekeyWaiting };
            events.push(Event::Notice { kind, server_id: server_id.clone() });
        }
        if joined.is_empty() {
            return Ok(());
        }
        // GAP-8 (`rekey`): a token re-keys now; without one, everyone who
        // joined meanwhile shares the re-key fired when the next is due.
        let now = ports.clock.now_ms();
        let bucket = self.join_buckets.entry(server).or_insert_with(|| JoinBucket::new(now));
        if !bucket.take(now) {
            let due_in_ms = bucket.due().saturating_sub(now);
            tracing::debug!(target: "mvs::keys", channels = joined.len(), due_in_ms, "join re-key waits for a token");
            self.join_waiting.insert(server);
            return Ok(());
        }
        tracing::debug!(target: "mvs::keys", channels = joined.len(), "join re-key: a token, re-keying now");
        for channel in joined {
            // Fail closed, as for a kick: a failed rotation is never announced
            // as one, and the UI learns the channel waits.
            if self.rotate_channel(ports, server, channel, &readers[&channel], &auth_deps).is_err() {
                let kind = NoticeKind::RekeyWaiting;
                events.push(Event::Notice { kind, server_id: server_id.clone() });
            }
        }
        Ok(())
    }

    /// The server of my default channel `channel_id`; `not-found` for any
    /// other. Loads the server.
    /// The server a channel of mine is in, 18+ ones included (whether I may
    /// use it is the caller's check).
    fn channel_server(&mut self, channel: ChannelId) -> CoreResult<ServerId> {
        for server in self.db.servers()? {
            self.load(server)?;
            if self.known(server)?.contains(&channel) {
                return Ok(server);
            }
        }
        Err(ErrorCode::NotFound.into())
    }

    fn find_channel(&mut self, channel_id: &str) -> CoreResult<(ServerId, ChannelId)> {
        let channel =
            model::parse_hex32(channel_id).map(ChannelId::from_bytes).ok_or(ErrorCode::NotFound)?;
        for server in self.db.servers()? {
            self.load(server)?;
            if self.visible(server)?.contains(&channel) {
                return Ok((server, channel));
            }
        }
        Err(ErrorCode::NotFound.into())
    }

    #[allow(clippy::too_many_arguments)]
    fn sign_channel(
        &self,
        server: ServerId,
        channel: ChannelId,
        seq: u64,
        deps: Vec<RecordId>,
        auth_deps: Vec<RecordId>,
        ts: u64,
        kind: Kind,
        body: Vec<u8>,
    ) -> CoreResult<Record> {
        // RU1: nothing signed while a required update is pending.
        self.may_sign()?;
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        Draft { server, scope: Scope::Channel(channel), seq, deps, auth_deps, ts, kind, body }
            .sign(me.identity.signing_key())
            .map_err(|_| ErrorCode::BadRequest.into())
    }

    /// A placeholder (`Message.unreadable`) takes no reaction, edit or
    /// delete: `bad-request`, as the UI offers none (the PO, dev-ui).
    fn refuse_unreadable(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        channel: ChannelId,
        target: RecordId,
    ) -> CoreResult<()> {
        let shown = self.shown(cipher, server, channel)?;
        if shown.iter().any(|s| s.record.id() == target && s.unreadable.is_some()) {
            return Err(ErrorCode::BadRequest.into());
        }
        Ok(())
    }

    /// The channel's shown messages, after giving the cipher what's new.
    fn shown(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        channel: ChannelId,
    ) -> CoreResult<Vec<chat::Shown>> {
        let now = self.clock.now_ms();
        let me = self.me.as_ref().map(Me::key);
        let members = self.view(server)?.state.members.clone();
        cipher.membership_changed(server, &members);
        let log = self.logs.get_mut(&server).ok_or(ErrorCode::Internal)?;
        chat::sync_cipher(cipher, server, log);
        Ok(chat::messages(cipher, server, channel, log, now, me))
    }

    /// G-21: my read marker in `channel`: the last message I read, as
    /// (time, ID). Never read: from when this device joined the server, so
    /// history from before isn't unread.
    fn read_marker(&self, server: ServerId, channel: ChannelId) -> CoreResult<(u64, [u8; 32])> {
        let key = format!("{KV_READ_PREFIX}{}", model::hex_id(channel.as_bytes()));
        if let Some(raw) = self.db.get(&key)? {
            if let Ok((ts, id)) = serde_json::from_slice::<(u64, String)>(&raw) {
                if let Some(id) = model::parse_hex32(&id) {
                    return Ok((ts, id));
                }
            }
        }
        Ok((self.db.joined_at(server)?.unwrap_or(0), [0; 32]))
    }

    /// G-21: `firstUnreadIndex` and `unreadCount` for each of `channels`
    /// (of `server`): the messages after my read marker, in `getMessages`
    /// order, that aren't mine. Local only: the stored records, no network
    /// and no paging.
    fn fill_unread(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        channels: &mut [Channel],
    ) -> CoreResult<()> {
        let Some(me) = self.me.as_ref().map(Me::key) else { return Ok(()) };
        for json in channels {
            let Some(channel) = model::parse_hex32(&json.id).map(ChannelId::from_bytes) else {
                continue;
            };
            let marker = self.read_marker(server, channel)?;
            let shown = self.shown(cipher, server, channel)?;
            let after = |s: &chat::Shown| (s.record.ts(), *s.record.id().as_bytes()) > marker;
            // Placeholders never count as unread (the PO).
            let unread =
                |s: &&chat::Shown| after(s) && s.record.author() != me && s.unreadable.is_none();
            let count = shown.iter().filter(unread).count() as u64;
            json.unread_count = Some(count);
            json.first_unread_index = shown.iter().position(|s| unread(&s)).map(|i| i as u64);
            json.unread = count > 0;
            // G-24: unread messages that mention me (the badge).
            let mentions = shown.iter().filter(unread).filter(|s| model::mention_tokens(&s.text).contains(&me));
            json.mentions = u32::try_from(mentions.count()).unwrap_or(u32::MAX);
        }
        Ok(())
    }

    fn message_count(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        channel: ChannelId,
    ) -> CoreResult<usize> {
        Ok(self.shown(cipher, server, channel)?.len())
    }

    fn challenge(&self) -> CoreResult<Option<Challenge>> {
        match self.db.get(KV_RECOVERY_CHALLENGE)? {
            None => Ok(None),
            // Unreadable: start over rather than lock the user out.
            Some(json) => Ok(serde_json::from_slice(&json).ok()),
        }
    }

    fn save_challenge(&self, challenge: &Challenge) -> CoreResult<()> {
        self.db.set(KV_RECOVERY_CHALLENGE, &serde_json::to_vec(challenge).expect("plain struct"))
    }

    fn new_me(&self, phrase: RecoveryPhrase, profile: Profile) -> CoreResult<Me> {
        let identity = phrase.identity();
        let key = *identity.storage_key().expose_secret();
        self.db.save_profile(&key, &serde_json::to_vec(&profile).expect("plain struct"))?;
        self.me_from(phrase, identity, profile)
    }

    /// Keeps the phrase only while the recovery check is still to do.
    fn me_from(
        &self,
        phrase: RecoveryPhrase,
        identity: identity::Identity,
        profile: Profile,
    ) -> CoreResult<Me> {
        let checked = self.vault.recovery_check_done(&identity).map_err(vault_error)?;
        Ok(Me { phrase: (!checked).then_some(phrase), identity, profile })
    }

    fn load_me(&self, phrase: RecoveryPhrase) -> CoreResult<Me> {
        let identity = phrase.identity();
        let key = *identity.storage_key().expose_secret();
        let profile = match self.db.load_profile(&key)? {
            Some(json) => serde_json::from_slice(&json).map_err(|_| ErrorCode::Internal)?,
            None => Profile::default(),
        };
        self.me_from(phrase, identity, profile)
    }

    /// Device link: what the approving device sends. The words come from the
    /// keychain (they are gone from memory once the recovery check passed).
    fn link_payload(&self) -> CoreResult<devicelink::Payload> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let phrase = self.vault.open().map_err(vault_error)?;
        let p = &me.profile;
        Ok(devicelink::Payload {
            seed: Zeroizing::new(phrase.words().join(" ")),
            profile: devicelink::PayloadProfile {
                display_name: p.display_name.clone(),
                avatar_small: p.avatar_small.clone().filter(|a| !a.is_empty()),
                color: p.color.clone().filter(|c| !c.is_empty()),
            },
            birth_date: p.birth_date.clone(),
            birth_date_trusted: p.birth_date_trusted,
            country: p.country.clone(),
        })
    }

    fn identity_json(&self, me: &Me) -> CoreResult<Identity> {
        let key = me.key();
        Ok(Identity {
            id: model::hex_id(key.as_bytes()),
            short_code: model::short_code(&key),
            display_name: me.profile.display_name.clone(),
            avatar_color: model::color_for(key.as_bytes()),
            avatar_data_url: me.profile.avatar_data_url.clone(),
            color: me.profile.color.clone(),
            bio: me.profile.bio.clone(),
            country: me.profile.country.clone(),
            birth_date: me.profile.birth_date.clone(),
            pending_birth_date: me.profile.pending_birth_date.as_ref().map(|p| PendingBirthDate {
                date: p.date.clone(),
                effective_at: p.effective_at,
            }),
            recovery_checked: self.vault.recovery_check_done(&me.identity).map_err(vault_error)?,
        })
    }

    /// #354, #378: a pending profile change goes out at once while the burst
    /// lasts ([`PROFILE_POST_BURST`]), then once per [`PROFILE_POST_EVERY_MS`]
    /// (coalesced: the latest values). Called on a change and every sync
    /// round; the pending flag is stored.
    fn flush_profile(&mut self, ports: &Ports) -> CoreResult<()> {
        let pending = self.db.get(KV_PROFILE_PENDING)?.is_some();
        // Servers whose last profile post was refused (Tech Lead on #359):
        // only they are tried again, so one refusing server doesn't send
        // every other server a new post every 10 minutes.
        let retry: BTreeSet<ServerId> = self
            .db
            .get(KV_PROFILE_RETRY)?
            .and_then(|json| serde_json::from_slice::<Vec<String>>(&json).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|id| model::parse_hex32(id).map(ServerId::from_bytes))
            .collect();
        if !pending && retry.is_empty() {
            return Ok(());
        }
        // GCRA (#378): each post moves `tat` on by the interval; one may go
        // while `tat` is at most BURST − 1 intervals ahead of now.
        let now = ports.clock.now_ms();
        let tat = self
            .db
            .get(KV_PROFILE_POST_TAT)?
            .and_then(|v| v.try_into().ok())
            .map_or(0, u64::from_le_bytes);
        if tat > now.saturating_add((PROFILE_POST_BURST - 1) * PROFILE_POST_EVERY_MS) {
            return Ok(());
        }
        let (sent, failed) = self.post_profile_everywhere(ports, (!pending).then_some(&retry))?;
        // Counted once a post was made or tried (sign-up sets a name before
        // I'm in any server: nothing either way).
        if sent > 0 || !failed.is_empty() {
            let tat = tat.max(now).saturating_add(PROFILE_POST_EVERY_MS);
            self.db.set(KV_PROFILE_POST_TAT, &tat.to_le_bytes())?;
        }
        let failed: Vec<String> = failed.iter().map(|s| model::hex_id(s.as_bytes())).collect();
        self.db.set(KV_PROFILE_RETRY, &serde_json::to_vec(&failed).expect("plain list"))?;
        self.db.delete(KV_PROFILE_PENDING)
    }

    /// My profile (name, small picture, colour) as one profile post per
    /// server I'm still a member of (not closed, not kicked, not left), or
    /// only to `only`. A server that refuses it is logged. Returns how many
    /// went out and the servers that refused. A database error is returned
    /// (Tech Lead on #361), so the pending change stays for the next round.
    fn post_profile_everywhere(
        &mut self,
        ports: &Ports,
        only: Option<&BTreeSet<ServerId>>,
    ) -> CoreResult<(usize, Vec<ServerId>)> {
        let mut servers = self.db.servers()?;
        if let Some(only) = only {
            servers.retain(|s| only.contains(s));
        }
        let Some(me) = self.me.as_ref() else { return Ok((0, Vec::new())) };
        let (mut sent, mut failed) = (0, Vec::new());
        let key = me.key();
        let p = &me.profile;
        let action = model::profile_action_with(&p.display_name, p.avatar_small.as_deref(), p.color.as_deref());
        for server in servers {
            let posted = (|| -> CoreResult<bool> {
                if self.db.closed_at(server)?.is_some() {
                    return Ok(false);
                }
                self.load(server)?;
                let view = self.view(server)?;
                if view.state.closed.is_some() || !view.state.is_member(key) {
                    return Ok(false);
                }
                self.publish_control(ports, server, &action)?;
                Ok(true)
            })();
            match posted {
                Ok(true) => sent += 1,
                Ok(false) => {}
                Err(e) => {
                    failed.push(server);
                    eprintln!("mvs-core: a profile post wasn't published: {:?}", e.code);
                }
            }
        }
        Ok((sent, failed))
    }

    /// Signs `action` on our heads in loaded `server`, dry-runs it on the
    /// live resolver, then stores and publishes it. Its deps are our heads,
    /// so it joins at once; if `authority` doesn't accept it, it was never
    /// stored or sent (`not-allowed`), and the log is rebuilt from the store
    /// so it leaves no trace.
    // TODO(records B4): `Resolver::would_accept` instead.
    fn publish_control(
        &mut self,
        ports: &Ports,
        server: ServerId,
        action: &Action,
    ) -> CoreResult<Record> {
        // RU1: nothing signed while a required update is pending.
        self.may_sign()?;
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let view = self.view(server)?;
        // A revoke-invite lists its invite in its deps.
        let extra = match action {
            Action::RevokeInvite { invite } => Some(*invite),
            _ => None,
        };
        let record = authority::sign_control(
            me.identity.signing_key(),
            server,
            view.next_seq(&me.key()),
            view.deps(extra),
            ports.clock.now_ms(),
            action,
        )
        .map_err(|_| ErrorCode::BadRequest)?;
        let log = self.logs.get_mut(&server).ok_or(ErrorCode::Internal)?;
        let joined = log.add(record.clone());
        if !log.accepted(&record.id()) {
            self.logs.remove(&server);
            return Err(ErrorCode::NotAllowed.into());
        }
        if matches!(action, Action::Leave { .. }) {
            // Never stored: it goes to the leave outbox (`leave_server`).
            return Ok(record);
        }
        for record in &joined {
            self.db.put_own_record(record)?;
        }
        ports.network.publish(&record);
        Ok(record)
    }

    /// One round of the leave outbox for `server` (#261, both leads), on
    /// what reachable peers hold (`fetched`; nothing of it is stored):
    /// - kicked first, or the server closed: the `Leave` is dropped;
    /// - a member has it (B6 `sent` or `received`; on a transport that
    ///   doesn't track that, it took it): done, the entry and the sync
    ///   secret go, and the subscription closes;
    /// - otherwise, once the gate is open, it is (re)published.
    fn flush_leave(
        &mut self,
        ports: &Ports,
        server: ServerId,
        leave: &Record,
        fetched: Vec<Record>,
    ) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        let finish = |db: &Db| -> CoreResult<()> {
            db.drop_leave(server)?;
            ports.network.close_server(server);
            Ok(())
        };
        let log = Log::new(server, fetched);
        let Some(view) = ServerView::build(server, &log) else { return Ok(()) };
        if view.is_kicked(&me) || view.state.closed.is_some() {
            return finish(&self.db);
        }
        let state = ports.network.send_state(leave.id());
        if matches!(state, Some(SendState::Sent | SendState::Received)) {
            return finish(&self.db);
        }
        if !gate_open(&view, me, model::SERVER_LIFECYCLE_CAP) || state == Some(SendState::Pending) {
            return Ok(());
        }
        ports.network.publish(leave);
        let took = ports.network.send_state(leave.id()).is_none()
            && ports.network.fetch(server).iter().any(|r| r.id() == leave.id());
        if took {
            return finish(&self.db);
        }
        Ok(())
    }

    /// G-14: `channel.updated` for each channel I can see whose topic is not
    /// what it was in `before`.
    fn topic_events(
        &mut self,
        cipher: &dyn GroupCipher,
        server: ServerId,
        before: &BTreeMap<ChannelId, String>,
        me: Option<PublicKey>,
        events: &mut Vec<Event>,
    ) -> CoreResult<()> {
        let view = self.view(server)?;
        let after = &view.state.topics;
        let changed: Vec<String> = before
            .keys()
            .chain(after.keys())
            .filter(|id| before.get(*id) != after.get(*id))
            .map(|id| model::hex_id(id.as_bytes()))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let mut channels = view.channels(me);
        channels.retain(|c| changed.contains(&c.id));
        self.fill_unread(cipher, server, &mut channels)?;
        events.extend(channels.into_iter().map(Event::ChannelUpdated));
        Ok(())
    }

    /// `not-allowed` below `role` in loaded `server` (before the gate, so a
    /// member learns they can't, not that others must update).
    fn lifecycle_role(&self, server: ServerId, role: authority::Role) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        if self.view(server)?.state.role(me) < role {
            return Err(ErrorCode::NotAllowed.into());
        }
        Ok(())
    }

    /// A rollout gate (server lifecycle #229, reactions G-26):
    /// `update-needed` unless every other current member's latest profile
    /// post carries `cap` (no profile post counts as needing an update).
    /// This version reads them itself. Checked before anything is signed.
    fn cap_gate(&self, server: ServerId, cap: &str) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        if !gate_open(&self.view(server)?, me, cap) {
            return Err(ErrorCode::UpdateNeeded.into());
        }
        Ok(())
    }

    /// The release that adds a cap: my latest profile post in `server` lacks
    /// one of [`model::CAPS`] (posted by an older version), so post it
    /// again, once.
    /// B7-k K2 (Security Lead on #544): to an owner or admin of a server
    /// with an 18+ channel, `notice: adult-keys-outdated` once while some
    /// member's latest profile post lacks `adult-keys-v1` (such a member, if
    /// a moderator, re-keys 18+ channels for every member). Sent again only
    /// after the list has been empty.
    fn adult_keys_notice(&mut self, server: ServerId, me: PublicKey, events: &mut Events) -> CoreResult<()> {
        let view = self.view(server)?;
        let outdated = view.state.role(me) >= authority::Role::Admin
            && view.state.channels.values().any(|c| c.adult)
            && !view.lacking(model::ADULT_KEYS_CAP, me).is_empty();
        if !outdated {
            self.adult_keys_warned.remove(&server);
        } else if self.adult_keys_warned.insert(server) {
            events.push(Event::Notice {
                kind: NoticeKind::AdultKeysOutdated,
                server_id: model::hex_id(server.as_bytes()),
            });
        }
        Ok(())
    }

    fn post_caps(&mut self, ports: &Ports, server: ServerId) -> CoreResult<()> {
        let Some(me) = self.me.as_ref() else { return Ok(()) };
        let (key, name) = (me.key(), me.profile.display_name.clone());
        // #359: the picture and colour too (None stays absent).
        let (me_small, me_color) = (me.profile.avatar_small.clone(), me.profile.color.clone());
        let view = self.view(server)?;
        let member = view.state.is_member(key) && !view.state.kicked.contains(&key);
        let has_all = model::CAPS.iter().all(|cap| view.caps(cap).get(&key) == Some(&true));
        if !member || view.state.closed.is_some() || has_all {
            return Ok(());
        }
        let (small, color) = (me_small, me_color);
        let action = model::profile_action_with(&name, small.as_deref(), color.as_deref());
        self.publish_control(ports, server, &action).map(drop)
    }

    /// Server lifecycle (#229, the security lead's rule 5): after I leave,
    /// or the server is deleted, removes it from this device. My call there
    /// ends first (with a bye); then its records, sync secret, channel keys
    /// and sync subscription go, and every per-server loop forgets it.
    /// `server.removed` follows. Not erasure: other members keep copies.
    ///
    /// `keep`: for a closed server's last purge, its genesis and close.
    /// `leaving`: my `Leave` is in the outbox, so the sync secret and
    /// subscription stay until it is delivered (`flush_leave`).
    #[allow(clippy::too_many_arguments)]
    fn purge_server(
        &mut self,
        ports: &Ports,
        server: ServerId,
        reason: RemovedReason,
        keep: &[RecordId],
        leaving: bool,
        events: &mut Events,
    ) -> CoreResult<()> {
        // G-77: an age removal says which restriction I'm now under.
        let required = (reason == RemovedReason::Age)
            .then(|| self.view(server).ok().map(|v| v.age_limit()))
            .flatten();
        // T17: the leave-seen times go with the server (TL and SL on #630).
        self.forget_leaves_seen(server, |_| true)?;
        self.stop_using(ports, server, !leaving, events);
        self.db.purge_server(server, keep, leaving)?;
        // Held text goes with the server (lost-message P1, SL C3).
        self.key_pending.retain(|p| p.server != server);
        self.join_key_wait.retain(|(s, _), _| *s != server);
        self.logs.remove(&server);
        self.announced.remove(&server);
        self.refresh_relay_scope(ports);
        events.push(Event::ServerRemoved {
            server_id: model::hex_id(server.as_bytes()),
            reason: Some(reason),
            required,
        });
        Ok(())
    }

    /// Server lifecycle: the owner closed `server` (read, or my own close).
    /// It isn't purged at once (the Tech Lead's #229 answer): any call there
    /// ends, its keys and sync subscription go, and it's no longer synced;
    /// it stays listed, read-only (`closed`), for [`CLOSED_RETENTION_MS`]
    /// after we received the close. Then the rest goes, and its genesis and
    /// close stay forever, so it reads as closed, never unknown.
    fn close_locally(
        &mut self,
        ports: &Ports,
        server: ServerId,
        events: &mut Events,
    ) -> CoreResult<()> {
        self.stop_using(ports, server, true, events);
        self.db.mark_closed(server, ports.clock.now_ms())?;
        self.refresh_relay_scope(ports);
        events.push(Event::ServerClosed { server_id: model::hex_id(server.as_bytes()) });
        Ok(())
    }

    /// Closed servers whose 30 days are up: purged but for their genesis
    /// and close (`server.removed`, `closed`).
    fn expire_closed(&mut self, ports: &Ports, events: &mut Events) -> CoreResult<()> {
        let now = ports.clock.now_ms();
        for (server, at) in self.db.closed_servers()? {
            if now.saturating_sub(at) < CLOSED_RETENTION_MS {
                continue;
            }
            self.load(server)?;
            let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
            let genesis = log.records.iter().find(|r| r.kind() == Kind::Genesis).map(Record::id);
            let close = log.resolver.state().closed;
            let keep: Vec<RecordId> = genesis.into_iter().chain(close).collect();
            self.purge_server(ports, server, RemovedReason::Closed, &keep, false, events)?;
        }
        Ok(())
    }

    /// What every way out of a server shares: my call there ends (with a
    /// bye), and its keys, sync subscription (unless `close_sync` is false:
    /// a `Leave` still to deliver) and per-server state go, and its short
    /// links stop being served (T8-02; the rows go with `Db::purge_server`).
    fn stop_using(
        &mut self,
        ports: &Ports,
        server: ServerId,
        close_sync: bool,
        events: &mut Events,
    ) {
        if self.calls.in_server(server) {
            if let Some(key) = self.me.as_ref().map(|me| me.identity.signing_key().clone()) {
                let mut calls = std::mem::take(&mut self.calls);
                let mut ctx = voice::Ctx { key: &key, now: ports.clock.now_ms(), events };
                calls.leave(&mut ctx, self);
                self.calls = calls;
            }
        }
        self.calls.forget_server(server);
        ports.cipher.forget(server);
        if close_sync {
            ports.network.close_server(server);
        }
        ports.network.drop_server_invites(server);
        self.presence_seen.remove(&server);
        self.keyed_for.retain(|(s, _), _| *s != server);
        // Its join re-key tokens and any re-key waiting on them (#250).
        self.join_buckets.remove(&server);
        self.join_waiting.remove(&server);
    }

    /// Loads `server`'s log from the store unless it is already in memory.
    fn load(&mut self, server: ServerId) -> CoreResult<()> {
        if !self.logs.contains_key(&server) {
            let mut log = Log::new(server, self.db.records(server)?);
            for stub in self.db.stubs(server)? {
                log.add_stub(stub);
            }
            self.logs.insert(server, log);
        }
        Ok(())
    }

    /// Loads a server I'm in; `not-found` for any other.
    fn load_mine(&mut self, server: ServerId) -> CoreResult<ServerId> {
        if !self.db.has_server(server)? {
            return Err(ErrorCode::NotFound.into());
        }
        self.load(server)?;
        Ok(server)
    }

    /// G-47: blocks or unblocks `user`. On a change: the name as known now
    /// is kept for the list (a blocked account often shares no server
    /// later), the members of servers it's in are re-sent, and
    /// `blocks.changed` carries the new list.
    fn set_blocked(&mut self, user: PublicKey, blocked: bool, events: &mut Events) -> CoreResult<()> {
        // Never myself, from either command (Security Lead on #502).
        if self.me.as_ref().map(Me::key) == Some(user) {
            return Err(ErrorCode::BadRequest.into());
        }
        let name = if blocked { self.known_names(&[user])?.remove(&user) } else { None };
        if !self.db.set_block(&user, blocked)? {
            return Ok(());
        }
        match name {
            Some(name) => self.db.set(&blocked_name_key(&user), name.as_bytes())?,
            None => self.db.delete(&blocked_name_key(&user))?,
        }
        for server in self.db.servers()? {
            self.load(server)?;
            let view = self.view(server)?;
            if view.members().iter().any(|m| m.key == user) {
                events.push(Event::MembersChanged {
                    server_id: model::hex_id(server.as_bytes()),
                    members: self.members_json(&view)?,
                });
            }
        }
        events.push(Event::BlocksChanged { blocked: self.blocked_list()? });
        Ok(())
    }

    /// G-47: the display names `users` have in the servers I'm in.
    fn known_names(&mut self, users: &[PublicKey]) -> CoreResult<BTreeMap<PublicKey, String>> {
        let mut out = BTreeMap::new();
        if users.is_empty() {
            return Ok(out);
        }
        for server in self.db.servers()? {
            self.load(server)?;
            for (key, name) in self.view(server)?.display_names() {
                if users.contains(&key) {
                    out.insert(key, name);
                }
            }
        }
        Ok(out)
    }

    /// G-47: the block list, each with its name in a shared server, else
    /// the one kept when it was blocked.
    fn blocked_list(&mut self) -> CoreResult<Vec<BlockedUser>> {
        let users = self.db.blocked_users()?;
        let mut names = self.known_names(&users)?;
        users
            .into_iter()
            .map(|user| {
                let name = match names.remove(&user) {
                    Some(name) => Some(name),
                    None => self.db.get(&blocked_name_key(&user))?.and_then(|b| String::from_utf8(b).ok()),
                };
                Ok(BlockedUser { user_id: model::hex_id(user.as_bytes()), short_code: model::short_code(&user), name })
            })
            .collect()
    }

    /// A loaded server's view.
    fn view(&self, server: ServerId) -> CoreResult<ServerView<'_>> {
        let log = self.logs.get(&server).ok_or(ErrorCode::Internal)?;
        ServerView::build(server, log).ok_or_else(|| ErrorCode::NotFound.into())
    }

    /// Offers a record to the loaded log and stores whatever joined because
    /// of it; false if nothing joined (a duplicate, or still waiting on deps).
    fn store(&mut self, server: ServerId, record: Record) -> CoreResult<bool> {
        let me = self.me.as_ref().map(Me::key);
        let log = self.logs.get_mut(&server).ok_or(ErrorCode::Internal)?;
        let joined = log.add(record);
        for record in &joined {
            // Mine durably (TL on the WAL PR): it is published next, and only
            // this device has it until then. Others' come back from the network.
            if Some(record.author()) == me {
                self.db.put_own_record(record)?;
            } else {
                self.db.put_record(record)?;
            }
        }
        Ok(!joined.is_empty())
    }

    fn members_json(&self, view: &ServerView) -> CoreResult<Vec<Member>> {
        let me = self.me.as_ref().map(Me::key);
        // M2: online from sync's presence; only authority's members are
        // listed, so a bound non-member or a kicked key never shows.
        let reach = self.net.presence(view.id).unwrap_or_default();
        let server_id = model::hex_id(view.id.as_bytes());
        let mut out = Vec::new();
        let looks = view.looks();
        // G-52: the owner and admins see who isn't an adult in an 18+ server.
        let staff = me.is_some_and(|me| view.state.role(me) >= authority::Role::Admin);
        let adult_server = view.age_limit() == AgeRestriction::Eighteen;
        // Profile save (#378): my own row shows my saved profile at once,
        // not what my last profile post said (it may still be waiting).
        let mine = self.me.as_ref().map(|me| {
            let set = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
            let p = &me.profile;
            (p.display_name.clone(), set(&p.avatar_small), set(&p.color))
        });
        for mut member in view.members() {
            let (mut avatar, mut color) = looks.get(&member.key).cloned().unwrap_or_default();
            if let (Some((name, my_avatar, my_color)), true) = (&mine, Some(member.key) == me) {
                if !name.is_empty() {
                    member.display_name = name.clone();
                }
                (avatar, color) = (my_avatar.clone(), my_color.clone());
            }
            let blocked = self.db.is_blocked(&member.key)?;
            out.push(Member {
                id: model::hex_id(member.key.as_bytes()),
                server_id: server_id.clone(),
                display_name: member.display_name,
                short_code: model::short_code(&member.key),
                avatar_color: model::color_for(member.key.as_bytes()),
                // TODO(sync): real presence from connections.
                presence: if Some(member.key) == me || reach.online.contains(&member.key) {
                    Presence::Online
                } else {
                    Presence::Offline
                },
                connection: (Some(member.key) != me && reach.online.contains(&member.key)).then(
                    || match reach.direct.contains(&member.key) {
                        true => Connection::Direct,
                        false => Connection::Relay,
                    },
                ),
                is_owner: member.key == view.owner,
                role: member.role,
                blocked: blocked.then_some(true),
                bio: None,
                avatar_data_url: avatar,
                color,
                not_adult: (staff && adult_server && !view.state.adults.contains(&member.key)).then_some(true),
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn join(
        &mut self,
        ports: &Ports,
        server: ServerId,
        invite: RecordId,
        secret: &[u8; 32],
        link: &str,
        fetched: Vec<Record>,
        events: &mut Events,
    ) -> CoreResult<JoinStatus> {
        // RU1: nothing signed while a required update is pending.
        self.may_sign()?;
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let link = link.to_owned();
        let server_hex = model::hex_id(server.as_bytes());
        if self.db.has_server(server)? {
            return Ok(JoinStatus::Joined { link, server_id: server_hex });
        }
        if fetched.is_empty() {
            return Ok(JoinStatus::NobodyOnline { link });
        }
        let mut log = Log::new(server, fetched);
        let Some(view) = ServerView::build(server, &log) else {
            return Ok(JoinStatus::Invalid { link });
        };
        // G-53r-2: first, before the close, kick and undo logic: a link whose
        // secret a verified rotation replaced no longer works (T17 Q3). It is
        // the plain `invalid`, like any other bad link (SL condition 3), and
        // the log says "rotated" only.
        if rotated_away(&view, &*ports.cipher, &me.key(), &control_handle(secret)) {
            tracing::info!(target: "mvs::join", "join: the link's secret was rotated");
            return Ok(JoinStatus::Invalid { link });
        }
        // Server lifecycle: an old invite (or a stale peer) for a server its
        // owner closed. Its genesis and close say so: closed, not unknown.
        if view.state.closed.is_some() {
            return Ok(JoinStatus::Closed { link });
        }
        let key = me.key();
        // Kicked and not let back: say so, before the age gate. Only I learn
        // it, about my own account; nothing else about the server is told.
        if view.is_kicked(&key) {
            return Ok(JoinStatus::Removed { link });
        }
        // Already a member (this device lost its copy, e.g. a restore on a
        // new computer): no new join, and nothing that would overwrite what
        // the server already holds about me.
        let member = view.state.is_member(key);
        let required = view.age_limit();
        // As it counts now: at most 17 while a raise waits its 30 days.
        let age = me.profile.effective_age(ports.clock.now_ms());
        // A member's earlier age claim stands while this device has no birth
        // date (a restore doesn't carry it yet); a known age too low still
        // blocks.
        let age_unknown_member = member && age.is_none();
        if required.min_age() > 0
            && !age_unknown_member
            && age.is_none_or(|age| age < required.min_age())
        {
            return Ok(JoinStatus::AgeBlocked { link, required });
        }
        let sign = |view: &ServerView, deps, action: &Action| {
            authority::sign_control(
                me.identity.signing_key(),
                server,
                view.next_seq(&key),
                deps,
                ports.clock.now_ms(),
                action,
            )
            .map_err(|_| CoreError::from(ErrorCode::BadRequest))
        };
        let mut mine = Vec::new();
        if !member {
            // An invite we don't hold, revoked or used up: `authority`
            // refuses the join, and nothing is stored or sent.
            // TODO(ui): phases for "invite expired" and "invite used up".
            let join = sign(&view, view.deps(Some(invite)), &Action::Join { invite })?;
            log.add(join.clone());
            if !log.accepted(&join.id()) {
                return Ok(JoinStatus::Invalid { link });
            }
            mine.push(join);
        }
        let view = ServerView::build(server, &log).ok_or(ErrorCode::Internal)?;
        // A member without a name here (a restore) keeps the profile the
        // server holds: an empty one would replace my name for everyone.
        let post_profile = !(member && me.profile.display_name.trim().is_empty());
        let profile = post_profile
            .then(|| {
                let p = &me.profile;
                let action = model::profile_action_with(&p.display_name, p.avatar_small.as_deref(), p.color.as_deref());
                sign(&view, view.deps(None), &action)
            })
            .transpose()?;
        // Latency (TL, gap 1): the local writes before the first publish,
        // timed. Counts and durations only.
        let writing = std::time::Instant::now();
        let fetched_records = log.records.len() + log.channel.len();
        // One durable batch (TL on the WAL PR): the fetched log, my join,
        // profile and claim, the secret and the server row commit together
        // with one fsync, before anything is published that refers to them.
        self.db.begin(true)?;
        let stored = (|| -> CoreResult<()> {
            for record in log.records.iter().chain(&log.channel) {
                self.db.put_record(record)?;
            }
            self.logs.insert(server, log);
            if let Some(profile) = profile {
                mine.push(profile.clone());
                self.store(server, profile)?;
            }
            // Likewise a member without a birth date keeps its earlier claim:
            // a claim from no date would say "not adult", which counts at once.
            if !age_unknown_member {
                if let Some(claim) = self.age_claim(ports, server)? {
                    mine.push(claim.clone());
                    self.store(server, claim)?;
                }
            }
            self.save_secret(server, secret)?;
            self.db.add_server(server, ports.clock.now_ms())
        })();
        let ended = self.db.end(stored.is_ok());
        if stored.is_err() || ended.is_err() {
            // Nothing of the join reached the disk: no loaded log either.
            self.logs.remove(&server);
        }
        stored?;
        ended?;
        let store_ms = writing.elapsed().as_millis() as u64;
        tracing::debug!(target: "mvs::join", records = fetched_records, store_ms, "join: stored locally");
        let started = std::time::Instant::now();
        for record in &mine {
            ports.network.publish(record);
        }
        let publish_ms = started.elapsed().as_millis() as u64;
        tracing::debug!(target: "mvs::join", records = mine.len(), publish_ms, "join: records published");
        events.push(Event::ServerAdded(self.summary(server)?));
        Ok(JoinStatus::Joined { link, server_id: server_hex })
    }
}

impl ServerView<'_> {
    /// `me` picks my own invite for the link when I have one.
    /// `secret`: the server's sync secret, which the link carries (GAP-4).
    fn summary(&self, me: Option<PublicKey>, secret: Option<&[u8; 32]>) -> ServerSummary {
        let id = model::hex_id(self.id.as_bytes());
        // No usable invite left, or no secret: no link.
        let invite_link = match (self.invite(me), secret) {
            (Some(invite), Some(secret)) => model::invite_link(self.id, invite, secret),
            _ => String::new(),
        };
        // The latest accepted rename, else the genesis name.
        let name = self.state.server_name.clone().unwrap_or_else(|| self.genesis.name.clone());
        ServerSummary {
            initials: model::initials(&name),
            name,
            color: model::color_for(self.id.as_bytes()),
            age_restriction: self.age_limit(),
            owner_id: model::hex_id(self.owner.as_bytes()),
            invite_link,
            unread: false,
            mentions: 0,
            closed: self.state.closed.is_some(),
            icon_data_url: self.state.server_icon.as_ref().map(crate::avatar::icon_data_url),
            description: self.state.server_description.clone(),
            update_needed: false,
            id,
        }
    }

    /// The channels authority knows, with their names as created; a server
    /// from before #113 shows its derived #general.
    /// TODO(#116): hide 18+ channels from members without an 18+ claim.
    ///
    /// The one place 18+ channels, with their names and G-14 topics, are
    /// withheld from members without an 18+ claim: `listChannels`, every
    /// `channel.updated` (`channel_json`, `topic_events`) and anything later
    /// that quotes a channel go through here. Display-only (GAP-22): the
    /// control log is plaintext to every member.
    fn channels(&self, me: Option<PublicKey>) -> Vec<Channel> {
        let server_id = model::hex_id(self.id.as_bytes());
        let positions = self.channel_positions();
        let channel = |id: ChannelId, name: &str, adult: bool, general: bool| Channel {
            id: model::hex_id(id.as_bytes()),
            server_id: server_id.clone(),
            name: name.to_owned(),
            adult,
            unread: false,
            mentions: 0,
            is_default: general,
            first_unread_index: None,
            unread_count: None,
            position: positions.get(&id).cloned(),
            topic: self.state.topics.get(&id).cloned(),
        };
        if self.state.channels.is_empty() && self.state.deleted_channels.is_empty() {
            return vec![channel(model::default_channel(self.id), model::GENERAL, false, true)];
        }
        // B7: 18+ channels only for members with an accepted 18+ claim.
        let adult = me.is_some_and(|me| self.state.adults.contains(&me));
        self.ordered_channels()
            .into_iter()
            .filter_map(|id| self.state.channels.get(&id).map(|c| (id, c)))
            .filter(|(_, c)| adult || !c.adult)
            .map(|(id, c)| channel(id, &c.name, c.adult, c.general))
            .collect()
    }

    /// G-11: every live channel in order. Placed ones first, by key (then
    /// ID, for keys two admins happened to pick alike); the rest after, in
    /// the order they were made (`creation_order`, #323).
    fn ordered_channels(&self) -> Vec<ChannelId> {
        let positions = self.channel_positions();
        let created = self.creation_order();
        let mut ids: Vec<ChannelId> = self.state.channels.keys().copied().collect();
        ids.sort_by(|a, b| match (positions.get(a), positions.get(b)) {
            (Some(x), Some(y)) => x.cmp(y).then(a.cmp(b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => created.get(a).cmp(&created.get(b)),
        });
        ids
    }
}

/// B7-k: who a channel's key is for, as the cipher counts it: the
/// members, and for an 18+ channel only those with an accepted 18+ claim.
fn channel_readers(view: &ServerView, channel: ChannelId) -> BTreeSet<PublicKey> {
    let members = view.state.members.iter().copied();
    // G-52: while the server is 18+, every channel is read by its adults only.
    if view.age_limit() == AgeRestriction::Eighteen || view.state.channels.get(&channel).is_some_and(|c| c.adult) {
        members.filter(|m| view.state.adults.contains(m)).collect()
    } else {
        members.collect()
    }
}

/// Control heads a channel record relies on, at most `MAX_AUTH_DEPS`.
fn auth_deps(view: &ServerView) -> Vec<RecordId> {
    let heads = view.deps(None);
    heads[heads.len().saturating_sub(records::MAX_AUTH_DEPS)..].to_vec()
}

/// What `message.updated` compares: the edit, the deletion, the send state
/// and (G-26) the reactions shown.
type Announced =
    (Option<u64>, bool, Option<SendState>, Vec<(String, Vec<PublicKey>)>, Option<chat::Unreadable>);

/// Where my messages' send states come from: the network's live state and
/// the last one stored, so a restart doesn't lose it.
struct Status<'a> {
    net: &'a dyn Network,
    db: &'a Db,
}

fn announced(s: &chat::Shown, me: Option<PublicKey>, st: &Status) -> Announced {
    // A placeholder that opens later changes: `message.updated` (the PO).
    (s.edited_at, s.deleted, send_state(s, me, st), s.reactions.clone(), s.unreadable)
}

/// B6, on my own messages only: `pending` until it left this device,
/// `sent` once it did (`NodeEvent::Sent`), `received` once a member's node
/// acknowledged it (`NodeEvent::Delivered`). The higher of the live state
/// and the stored one counts, and a live advance is stored, so a message
/// written offline is still `pending` after a restart. A network that
/// doesn't track this (in process) says `sent`.
fn send_state(s: &chat::Shown, me: Option<PublicKey>, st: &Status) -> Option<SendState> {
    if Some(s.record.author()) != me {
        return None;
    }
    let id = s.record.id();
    let live = st.net.send_state(id);
    let stored = st.db.send_state(id).ok().flatten();
    if live.map(rank) > stored.map(rank) {
        // Best effort: losing it only shows an older state.
        let _ = st.db.set_send_state(id, live.expect("compared above"));
    }
    Some(match (live, stored) {
        (None, None) => SendState::Sent,
        (a, b) => a.into_iter().chain(b).max_by_key(|s| rank(*s)).expect("one is set"),
    })
}

fn rank(state: SendState) -> u8 {
    match state {
        SendState::Pending | SendState::Failed => 0,
        SendState::Sent => 1,
        SendState::Received => 2,
    }
}

fn message_json(
    s: &chat::Shown,
    index: usize,
    channel: ChannelId,
    me: Option<PublicKey>,
    st: &Status,
    members: &BTreeSet<PublicKey>,
) -> Message {
    // G-24: `<@userId>` tokens; only current members are listed (the UI
    // shows a former member's token as "Former member"), and "mentions me"
    // from the token alone.
    let tokens = model::mention_tokens(&s.text);
    let listed: Vec<Id> = tokens
        .iter()
        .filter(|key| members.contains(*key))
        .map(|key| model::hex_id(key.as_bytes()))
        .collect();
    let unreadable = s.unreadable.map(|why| match why {
        chat::Unreadable::NoKey => Unreadable::NoKey,
        chat::Unreadable::Untrusted => Unreadable::Untrusted,
    });
    // An untrusted placeholder names no author (the PO).
    let untrusted = unreadable == Some(Unreadable::Untrusted);
    Message {
        id: model::hex_id(s.record.id().as_bytes()),
        channel_id: model::hex_id(channel.as_bytes()),
        index,
        author_id: if untrusted { String::new() } else { model::hex_id(s.record.author().as_bytes()) },
        body: s.text.clone(),
        created_at: s.record.ts(),
        edited_at: s.edited_at,
        deleted: s.deleted.then_some(true),
        send_state: if untrusted { None } else { send_state(s, me, st) },
        replaces: None,
        // A placeholder's text is empty: no tokens, so neither of these.
        mentions: (!listed.is_empty()).then_some(listed),
        mentions_me: me.filter(|me| tokens.contains(me)).map(|_| true),
        reactions: reactions_json(&s.reactions, me),
        unreadable,
    }
}

/// G-26: `Message.reactions`, absent when there are none.
fn reactions_json(shown: &[(String, Vec<PublicKey>)], me: Option<PublicKey>) -> Option<Vec<ReactionCount>> {
    let list: Vec<ReactionCount> = shown
        .iter()
        .map(|(emoji, authors)| ReactionCount {
            emoji: emoji.clone(),
            count: authors.len() as u32,
            mine: me.is_some_and(|me| authors.contains(&me)),
        })
        .collect();
    (!list.is_empty()).then_some(list)
}
/// Can't write yet (no key, or a rotation only a moderator can make):
/// `not-allowed`. No group encryption: `not-implemented`.
fn cipher_error(error: CipherError) -> CoreError {
    match error {
        CipherError::NoKey | CipherError::RotationRequired => ErrorCode::NotAllowed.into(),
        CipherError::Unavailable => ErrorCode::NotImplemented.into(),
        CipherError::Rejected => ErrorCode::Internal.into(),
    }
}

/// Hands the group cipher our member secret: at identity load, create and
/// restore, and again after the app lock (`Core::unlock_keys`). The next
/// read or send gives it the channels, the accepted set and the stored
/// rotations again (`chat::sync_cipher`).
fn unlock_cipher(ports: &Ports, me: Option<&Me>) {
    if let Some(me) = me {
        ports.cipher.unlock(Arc::new(MemberSecret::new(me.identity.signing_key())));
        // GAP-4: peer bindings with the identity key.
        ports.network.unlock(me.identity.signing_key());
    }
}

/// A join status's name for the join log (no link, no IDs).
/// G-78: the app lock's settings and verifier, and its attempt counter.
const KV_APP_LOCK: &str = "app-lock";
const KV_APP_LOCK_ATTEMPTS: &str = "app-lock-attempts";

/// G-78: what a passcode or words attempt checks, run outside the core lock
/// (Argon2id takes 19 MiB and some tens of ms).
enum LockCheck {
    /// Against the stored verifier.
    Passcode(Zeroizing<String>),
    /// The 12 words against my identity (the restore check).
    Words(Zeroizing<String>),
}

impl Core {
    /// G-78 `getAppLock`: the settings, never the verifier or the salt.
    pub fn get_app_lock(&self) -> CoreResult<AppLock> {
        let now = self.ports.clock.now_ms();
        let inner = self.lock();
        let stored = app_lock_stored(&inner.db)?;
        let wait = app_lock_attempts(&inner.db)?.wait_ms(now);
        Ok(AppLock {
            // Any record counts, readable or not: an unreadable one is a lock
            // that no passcode opens (Security Lead on #476), never "off".
            enabled: app_lock_present(&inner.db)?,
            method: stored.as_ref().map_or(AppLockMethod::Passcode, |s| s.method),
            idle_minutes: stored.as_ref().map_or(applock::DEFAULT_IDLE_MINUTES, |s| s.idle_minutes),
            lock_on_sleep: stored.as_ref().is_none_or(|s| s.lock_on_sleep),
            retry_after: wait.map(applock::retry_after_secs),
        })
    }

    /// G-78 `verifyAppLock`. With no lock set there's nothing to check: `ok`.
    pub fn verify_app_lock(&self, passcode: Zeroizing<String>) -> CoreResult<AppLockAnswer> {
        let _gate = self.app_lock_gate.lock().expect("not poisoned");
        if !app_lock_present(&self.lock().db)? {
            return Ok(AppLockAnswer { result: AppLockResult::Ok, retry_after: None });
        }
        self.app_lock_attempt(LockCheck::Passcode(passcode))
    }

    /// G-78 `setAppLock`: a new passcode and settings. When a lock is set,
    /// `current` must check out first (and counts as an attempt). A bad new
    /// passcode or setting is `bad-request`, checked before anything counts.
    pub fn set_app_lock(
        &self,
        current: Option<Zeroizing<String>>,
        passcode: Zeroizing<String>,
        method: AppLockMethod,
        idle_minutes: u8,
        lock_on_sleep: bool,
    ) -> CoreResult<AppLockAnswer> {
        if !applock::new_passcode_ok(&passcode) || !applock::IDLE_MINUTES.contains(&idle_minutes) {
            return Err(ErrorCode::BadRequest.into());
        }
        let _gate = self.app_lock_gate.lock().expect("not poisoned");
        if app_lock_present(&self.lock().db)? {
            let current = current.ok_or(ErrorCode::BadRequest)?;
            let answer = self.app_lock_attempt(LockCheck::Passcode(current))?;
            if answer.result != AppLockResult::Ok {
                return Ok(answer);
            }
        }
        let mut salt = [0u8; 16];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut salt);
        let params = identity::LockParams::MIN;
        // Argon2id outside the core lock.
        let hash = identity::app_lock_verifier(&passcode, &salt, params).ok_or(ErrorCode::Internal)?;
        let stored = applock::Stored {
            v: 1,
            salt: hex::encode(salt),
            m_kib: params.m_kib,
            t: params.t,
            p: params.p,
            hash: hex::encode(*hash),
            method,
            idle_minutes,
            lock_on_sleep,
        };
        self.lock().db.set(KV_APP_LOCK, &serde_json::to_vec(&stored).expect("plain struct"))?;
        Ok(AppLockAnswer { result: AppLockResult::Ok, retry_after: None })
    }

    /// G-78 `clearAppLock`: turns the lock off after `current` checks out.
    pub fn clear_app_lock(&self, current: Zeroizing<String>) -> CoreResult<AppLockAnswer> {
        let _gate = self.app_lock_gate.lock().expect("not poisoned");
        if !app_lock_present(&self.lock().db)? {
            return Ok(AppLockAnswer { result: AppLockResult::Ok, retry_after: None });
        }
        let answer = self.app_lock_attempt(LockCheck::Passcode(current))?;
        if answer.result == AppLockResult::Ok {
            self.lock().db.delete(KV_APP_LOCK)?;
        }
        Ok(answer)
    }

    /// G-78 `clearAppLockWithWords` ("forgot the passcode"): turns the lock
    /// off when the 12 words are this identity's. Rate-limited by the same
    /// counter; unknown or another identity's words are just `wrong`.
    pub fn clear_app_lock_with_words(&self, words: Zeroizing<String>) -> CoreResult<AppLockAnswer> {
        if words.len() > applock::MAX_WORDS_LEN {
            return Err(ErrorCode::BadRequest.into());
        }
        let _gate = self.app_lock_gate.lock().expect("not poisoned");
        if self.lock().me.is_none() {
            return Err(ErrorCode::NotFound.into());
        }
        let answer = self.app_lock_attempt(LockCheck::Words(words))?;
        if answer.result == AppLockResult::Ok {
            self.lock().db.delete(KV_APP_LOCK)?;
        }
        Ok(answer)
    }

    /// One attempt against the shared counter (the gate is held): while a
    /// delay runs, `rate-limited` without checking; otherwise the check runs
    /// outside the core lock, and the counter is reset or advanced.
    fn app_lock_attempt(&self, check: LockCheck) -> CoreResult<AppLockAnswer> {
        let now = self.ports.clock.now_ms();
        let (stored, attempts, me) = {
            let inner = self.lock();
            (app_lock_stored(&inner.db)?, app_lock_attempts(&inner.db)?, inner.me.as_ref().map(Me::key))
        };
        if let Some(wait) = attempts.wait_ms(now) {
            let retry_after = Some(applock::retry_after_secs(wait));
            return Ok(AppLockAnswer { result: AppLockResult::RateLimited, retry_after });
        }
        let right = match check {
            LockCheck::Passcode(passcode) => stored.as_ref().is_some_and(|s| app_lock_matches(s, &passcode)),
            LockCheck::Words(words) => me.is_some_and(|me| {
                RecoveryPhrase::parse(&words).is_ok_and(|phrase| phrase.identity().public_key() == me)
            }),
        };
        let mut attempts = attempts;
        let answer = if right {
            attempts = applock::Attempts::default();
            AppLockAnswer { result: AppLockResult::Ok, retry_after: None }
        } else {
            attempts.fail(now);
            let retry_after = attempts.wait_ms(now).map(applock::retry_after_secs);
            AppLockAnswer { result: AppLockResult::Wrong, retry_after }
        };
        self.lock()
            .db
            .set(KV_APP_LOCK_ATTEMPTS, &serde_json::to_vec(&attempts).expect("plain struct"))?;
        Ok(answer)
    }
}

/// The stored lock, if it parses. A record that doesn't (or has another
/// `v`) is still a lock: see [`app_lock_present`].
fn app_lock_stored(db: &Db) -> CoreResult<Option<applock::Stored>> {
    Ok(db.get(KV_APP_LOCK)?.and_then(|json| serde_json::from_slice(&json).ok()))
}

/// Whether any app-lock record is stored. An unreadable one still means
/// "on": verify, set and clear then answer `wrong` (counted), and only the
/// 12 words clear it. Fail closed (Security Lead on #476).
fn app_lock_present(db: &Db) -> CoreResult<bool> {
    Ok(db.get(KV_APP_LOCK)?.is_some())
}

fn app_lock_attempts(db: &Db) -> CoreResult<applock::Attempts> {
    Ok(db.get(KV_APP_LOCK_ATTEMPTS)?.and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default())
}

/// The passcode against the stored verifier, in constant time. A passcode
/// outside the rules, or a stored record that doesn't parse, never matches.
fn app_lock_matches(stored: &applock::Stored, passcode: &str) -> bool {
    if stored.v != 1 || !applock::attempt_ok(passcode) {
        return false;
    }
    let (Ok(salt), Some(want)) = (hex::decode(&stored.salt), model::parse_hex32(&stored.hash)) else {
        return false;
    };
    let params = identity::LockParams { m_kib: stored.m_kib, t: stored.t, p: stored.p };
    let Some(got) = identity::app_lock_verifier(passcode, &salt, params) else { return false };
    got.iter().zip(want.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// G-91 (Security Lead on #457): whether a restore's join answer settles
/// that server for good. Only a definite answer does:
/// - `Joined`: it's back;
/// - `Closed`: its owner closed it;
/// - `Invalid` with evidence ([`removal_shown`]): the log shows an accepted
///   kick or leave of me, so authority refuses the join.
///
/// Anything else waits for the next try: `NobodyOnline`, `Searching`,
/// `AgeBlocked` (it depends on whether the log shows me as a member, which
/// a partial log can miss: Security Lead on #457),
/// `Invalid` without that evidence (a partial log), and every error
/// (locked, network, internal). One bad round never loses a server.
/// G-91 (Security Lead on #457): whether the fetched log shows I left this
/// server: an accepted kick of me, or an accepted leave of mine. Only then
/// is a restore's "invalid" final; a log missing my join (or the kick)
/// proves nothing, and the server waits for a fuller answer.
fn removal_shown(server: ServerId, me: PublicKey, fetched: &[Record]) -> bool {
    let log = Log::new(server, fetched.iter().cloned());
    let Some(view) = ServerView::build(server, &log) else { return false };
    if view.state.is_member(me) {
        return false;
    }
    view.is_kicked(&me)
        || log.records.iter().any(|r| r.kind() == Kind::Leave && r.author() == me && log.accepted(&r.id()))
}

fn restore_settles(status: &CoreResult<JoinStatus>, judged: bool) -> bool {
    match status {
        // Removed: the log holds an accepted kick of me, which is evidence.
        Ok(JoinStatus::Joined { .. } | JoinStatus::Closed { .. } | JoinStatus::Removed { .. }) => true,
        Ok(JoinStatus::Invalid { .. }) => judged,
        Ok(JoinStatus::NobodyOnline { .. } | JoinStatus::Searching { .. } | JoinStatus::AgeBlocked { .. }) | Err(_) => false,
    }
}

/// G-53r: `Removed` judged from a log no peer that holds the server
/// refreshed in this attempt (this device's own copy: a kick it holds, an
/// undo it may have missed) isn't final: the join tries again, like
/// nobody online. A kick a peer's log confirms stays `Removed`.
fn unconfirmed_removed_retries(status: JoinStatus, confirmed: bool) -> JoinStatus {
    match status {
        JoinStatus::Removed { link } if !confirmed => {
            tracing::info!(target: "mvs::join", "join: removed in my own copy only; trying again");
            JoinStatus::NobodyOnline { link }
        }
        status => status,
    }
}

fn join_status_name(status: &JoinStatus) -> &'static str {
    match status {
        JoinStatus::Searching { .. } => "searching",
        JoinStatus::NobodyOnline { .. } => "nobody-online",
        JoinStatus::Joined { .. } => "joined",
        JoinStatus::Invalid { .. } => "invalid",
        JoinStatus::AgeBlocked { .. } => "age-blocked",
        JoinStatus::Closed { .. } => "closed",
        JoinStatus::Removed { .. } => "removed",
    }
}


/// A device notice's label as shown: plain text, trimmed, at most 64
/// characters, with no control characters; anything else, or empty, is
/// left out (Security Lead on #415). Today the new device sends none; the
/// cross-device notice will pass what it carries through here.
fn notice_label(raw: Option<&str>) -> Option<String> {
    let label = raw?.trim();
    let ok = !label.is_empty() && label.chars().count() <= 64 && !label.chars().any(hidden_char);
    ok.then(|| label.to_owned())
}
/// Characters a label must not hold: controls, plus the invisible format and
/// direction marks `char::is_control` misses (zero-width, bidi embeddings,
/// overrides and isolates, word joiner, line/paragraph separators, BOM),
/// which could make a label render reversed or hide text.
fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}
fn device_notices(db: &Db) -> CoreResult<Vec<u64>> {
    Ok(db.get(KV_DEVICE_NOTICES)?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default())
}

fn link_state(state: DeviceLinkPhase, sas: Option<String>, reason: Option<DeviceLinkReason>) -> Event {
    Event::DeviceLinkState(DeviceLinkState { state, sas, reason })
}

fn link_error(e: DeviceLinkError) -> CoreError {
    match e {
        DeviceLinkError::NotFound => ErrorCode::NotFound.into(),
        // Another device's Hello holds the link: someone else may be trying
        // (Security Lead on #394; dev-ui shows "start again").
        DeviceLinkError::Refused => ErrorCode::LockedOut.into(),
        DeviceLinkError::Network => ErrorCode::Offline.into(),
    }
}

#[cfg(test)]
mod relay_only_tests {
    use super::{stored_relay_only, Db, KV_RELAY_ONLY};

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mvs-relayonly-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Security lead (#272): stored_relay_only fails closed.
    #[test]
    fn the_stored_setting_fails_closed() {
        let dir = dir("unit");
        let db = dir.join("core.db");
        // A fresh data dir: no setting yet, so off.
        assert!(!stored_relay_only(&db));
        // Off and on as stored; anything else is on.
        for (value, on) in [(&[0u8][..], false), (&[1], true), (&[2], true), (b"", true)] {
            Db::open(Some(&db)).unwrap().set(KV_RELAY_ONLY, value).unwrap();
            assert_eq!(stored_relay_only(&db), on, "{value:?}");
        }
        // Can't be opened (its folder is missing) or isn't a database: on.
        assert!(stored_relay_only(&dir.join("missing").join("core.db")));
        let junk = dir.join("junk.db");
        std::fs::write(&junk, vec![0x5a; 4096]).unwrap();
        assert!(stored_relay_only(&junk));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod device_notice_tests {
    use super::{notice_label, restore_settles, unconfirmed_removed_retries, Db, KV_DEVICE_NOTICES, MAX_DEVICE_NOTICES};
    use crate::types::{AgeRestriction, ErrorCode, JoinStatus};

    /// G-91 (Security Lead on #457): only a definite answer drops a server
    /// from a restore; a temporary one waits for the next try.
    #[test]
    fn only_definite_join_answers_settle_a_restored_server() {
        let link = String::new;
        let joined = JoinStatus::Joined { link: link(), server_id: "s".into() };
        let blocked = JoinStatus::AgeBlocked { link: link(), required: AgeRestriction::Eighteen };
        for status in [joined, JoinStatus::Closed { link: link() }] {
            assert!(restore_settles(&Ok(status.clone()), false), "{status:?}");
        }
        assert!(!restore_settles(&Ok(blocked), true), "age-blocked waits: a partial log can miss my membership");
        let invalid = JoinStatus::Invalid { link: link() };
        assert!(restore_settles(&Ok(invalid.clone()), true), "kicked or not a member");
        assert!(!restore_settles(&Ok(invalid), false), "a partial fetch: not yet");
        for status in [JoinStatus::NobodyOnline { link: link() }, JoinStatus::Searching { link: link() }] {
            assert!(!restore_settles(&Ok(status.clone()), true), "{status:?}");
        }
        for code in [ErrorCode::Internal, ErrorCode::NotFound, ErrorCode::NotAllowed, ErrorCode::BadRequest] {
            assert!(!restore_settles(&Err(code.into()), true), "{code:?}");
        }
    }

    /// G-53r: `Removed` from my own copy only (no peer that holds the
    /// server answered) tries again; a confirmed one is final; nothing
    /// else changes.
    #[test]
    fn an_unconfirmed_removed_tries_again_and_a_confirmed_one_is_final() {
        let link = String::new;
        let removed = JoinStatus::Removed { link: link() };
        assert_eq!(unconfirmed_removed_retries(removed.clone(), true), removed);
        assert_eq!(unconfirmed_removed_retries(removed, false), JoinStatus::NobodyOnline { link: link() });
        let joined = JoinStatus::Joined { link: link(), server_id: "s".into() };
        for status in [joined, JoinStatus::Closed { link: link() }, JoinStatus::Invalid { link: link() }] {
            assert_eq!(unconfirmed_removed_retries(status.clone(), false), status);
        }
    }

    /// Security Lead on #415: a label is plain text, at most 64 characters.
    #[test]
    fn labels_are_plain_short_text_or_left_out() {
        assert_eq!(notice_label(Some("  Windows laptop ")).as_deref(), Some("Windows laptop"));
        assert_eq!(notice_label(Some(&"א".repeat(64))).map(|l| l.chars().count()), Some(64));
        assert_eq!(notice_label(Some(&"x".repeat(65))), None);
        assert_eq!(notice_label(Some("bad\u{1b}[31m")), None);
        assert_eq!(notice_label(Some("two\nlines")), None);
        for bad in ["\u{202E}gpj.exe", "a\u{200B}b", "a\u{200F}", "\u{2066}x\u{2069}", "\u{FEFF}x", "x\u{061C}", "a\u{2028}b", "a\u{2060}b"] {
            assert_eq!(notice_label(Some(bad)), None, "{bad:?}");
        }
        assert_eq!(notice_label(Some("מחשב נייד")).as_deref(), Some("מחשב נייד"));
        assert_eq!(notice_label(Some("   ")), None);
        assert_eq!(notice_label(None), None);
    }

    /// Tech Lead on #415: the stored list keeps only the newest 32.
    #[test]
    fn the_notice_list_is_capped() {
        let db = Db::open(None).unwrap();
        let notices: Vec<u64> = (0..40).collect();
        let extra = notices.len().saturating_sub(MAX_DEVICE_NOTICES);
        let kept: Vec<u64> = notices[extra..].to_vec();
        db.set(KV_DEVICE_NOTICES, &serde_json::to_vec(&kept).unwrap()).unwrap();
        let stored = super::device_notices(&db).unwrap();
        assert_eq!(stored.len(), 32);
        assert_eq!((stored[0], stored[31]), (8, 39), "the newest are kept");
    }
}

// ---- G-48: report to the owners --------------------------------------------
//
// Design `docs/design/report-to-owners.md` (Tech Lead's Amendment 1, the
// security lead's R1–R7, the Product Owner's decisions). Everything on disk
// is a sealed box: my outbox holds boxes sealed to each recipient, and my
// inbox holds the boxes sealed to me, opened only when listed. None of it is
// in the account backup or the logs.

/// My reports waiting for each recipient's ack.
const KV_REPORT_OUTBOX: &str = "report-outbox";
/// Reports sealed to me, as staff: one store per server,
/// `report-inbox/<server>` (the Tech Lead's #515 follow-up). The bare key is
/// the first release's single store, moved over on first use.
const KV_REPORT_INBOX: &str = "report-inbox";
/// The servers that have a `report-inbox/<server>` store, so pruning finds
/// them (kv has no prefix scan).
const KV_REPORT_INBOXES: &str = "report-inboxes";
/// Report IDs I received, with their reporter, for dedup and the receiver's
/// per-reporter cap; kept 31 days.
const KV_REPORT_SEEN: &str = "report-seen";
/// Reports I made, for my own caps; kept 30 days.
const KV_REPORT_SENT: &str = "report-sent";
/// The reporter's caps per server (before signing).
const REPORTS_PER_HOUR: usize = 5;
const REPORTS_PER_DAY: usize = 20;
/// The receiver's cap per reporter.
const RECEIVED_PER_REPORTER_HOUR: usize = 10;
/// Stored reports per server; the oldest dismissed go first, then the oldest.
const MAX_STORED_REPORTS: usize = 1000;
/// Received report IDs remembered for dedup, at most (oldest out).
const MAX_SEEN_REPORTS: usize = 4096;
const HOUR_MS: u64 = 60 * 60 * 1000;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Clone, Serialize, Deserialize)]
struct OutRow {
    server: String,
    id: String,
    to: String,
    reported: String,
    at: u64,
    sealed: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct InRow {
    server: String,
    /// The report ID (hex): `find_report` matches on it without opening any
    /// box. Empty in rows from the first release, filled on first lookup.
    #[serde(default)]
    id: String,
    sealed: String,
    at: u64,
    dismissed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SeenRow {
    id: String,
    reporter: String,
    at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct SentRow {
    server: String,
    target: String,
    at: u64,
}

impl Core {
    /// G-48: the network that carries report boxes.
    pub fn set_report_net(&self, net: Arc<dyn crate::report::ReportNet>) {
        self.lock().report_net = Some(net);
    }

    /// G-48 `reportContent(serverId, target, reason, text?)`: signs a report
    /// and seals it for the server's owner and admins, minus the reported
    /// member (for a message, its author) and me. The outbox delivers it.
    /// Errors, with nothing signed: `bad-request` (reason or text),
    /// `not-found` (no such message or member here), `not-allowed`
    /// (myself, or I'm not a member), `rate-limited` (5 an hour, 20 a day
    /// per server), `already-reported` (the same target within 30 days),
    /// `no-recipient`.
    pub fn report_content(
        &self,
        server_id: &str,
        target: &ReportTargetInput,
        reason: &str,
        text: Option<&str>,
    ) -> CoreResult<ReportReceipt> {
        let reason = Reason::from_name(reason).ok_or(ErrorCode::BadRequest)?;
        let text = text.unwrap_or("").trim().to_owned();
        if !report::text_ok(&text) {
            return Err(ErrorCode::BadRequest.into());
        }
        let server = parse_server(server_id)?;
        self.run(|inner, ports, events| {
            inner.load_mine(server)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
            let (me_key, signing) = (me.key(), me.identity.signing_key().clone());
            {
                let view = inner.view(server)?;
                if !view.state.is_member(me_key) || view.is_kicked(&me_key) || view.state.closed.is_some() {
                    return Err(ErrorCode::NotAllowed.into());
                }
            }
            let (target, reported, evidence) = match target {
                ReportTargetInput::Message { message_id } => {
                    let (found, channel, id, record) = inner.find_message(message_id)?;
                    // Only a full record is evidence, in a channel I can see.
                    let record = record.ok_or(ErrorCode::NotFound)?;
                    if found != server || !inner.visible(server)?.contains(&channel) {
                        return Err(ErrorCode::NotFound.into());
                    }
                    (report::Target::Message { channel, record: id }, record.author(), record.encode())
                }
                ReportTargetInput::Member { user_id } => {
                    let member = parse_user(user_id)?;
                    let view = inner.view(server)?;
                    if !view.state.is_member(member) && !view.state.removed.contains_key(&member) {
                        return Err(ErrorCode::NotFound.into());
                    }
                    (report::Target::Member(member), member, Vec::new())
                }
            };
            if reported == me_key {
                return Err(ErrorCode::NotAllowed.into());
            }
            let now = ports.clock.now_ms();
            let target_hex = report_target_hex(&target);
            let mut sent: Vec<SentRow> = inner.kv_json(KV_REPORT_SENT)?.unwrap_or_default();
            sent.retain(|r| now.saturating_sub(r.at) < report::MAX_AGE_MS);
            let server_hex = model::hex_id(server.as_bytes());
            let mine: Vec<&SentRow> = sent.iter().filter(|r| r.server == server_hex).collect();
            if mine.iter().any(|r| r.target == target_hex) {
                return Err(ErrorCode::AlreadyReported.into());
            }
            let within = |ms: u64| mine.iter().filter(|r| now.saturating_sub(r.at) < ms).count();
            if within(HOUR_MS) >= REPORTS_PER_HOUR || within(DAY_MS) >= REPORTS_PER_DAY {
                return Err(ErrorCode::RateLimited.into());
            }
            let recipients: Vec<PublicKey> = inner
                .report_staff(server)?
                .into_iter()
                .filter(|k| *k != reported && *k != me_key)
                .collect();
            if recipients.is_empty() {
                return Err(ErrorCode::NoRecipient.into());
            }
            let mut nonce = [0u8; 16];
            OsRng.fill_bytes(&mut nonce);
            let draft = Report { server, reporter: me_key, target, reason, ts: now, nonce, text: text.clone(), evidence };
            let signed = draft.sign(&signing).ok_or(ErrorCode::BadRequest)?;
            let id = model::hex_id(&draft.id());
            let mut outbox: Vec<OutRow> = inner.kv_json(KV_REPORT_OUTBOX)?.unwrap_or_default();
            for to in &recipients {
                let sealed = groupkeys::seal_box(server, to, &signed, &mut OsRng)
                    .map_err(|_| ErrorCode::Internal)?;
                outbox.push(OutRow {
                    server: server_hex.clone(),
                    id: id.clone(),
                    to: model::hex_id(to.as_bytes()),
                    reported: model::hex_id(reported.as_bytes()),
                    at: now,
                    sealed: hex::encode(sealed),
                });
            }
            inner.set_kv_json(KV_REPORT_OUTBOX, &outbox)?;
            sent.push(SentRow { server: server_hex, target: target_hex, at: now });
            inner.set_kv_json(KV_REPORT_SENT, &sent)?;
            let count = recipients.len() as u32;
            events.push(Event::ReportStatus { report_id: id.clone(), delivered: 0, pending: count });
            Ok(ReportReceipt { report_id: id, recipients: count })
        })
    }

    /// G-48: delivers my outbox. Each row's recipient is resolved again
    /// first (R1): a row whose recipient is no longer the owner or an admin,
    /// is the reported member, or whose server I left is dropped, and so
    /// are rows older than 30 days. Delivery runs without the lock.
    pub fn report_tick(&self) {
        // RU1: the network is quiet while a required update is pending (or
        // the launch gate holds); the rows stay and go out later.
        if self.lock().sync_held() {
            return;
        }
        let Ok((net, due)) = self.run(|inner, ports, _| {
            inner.prune_reports(ports.clock.now_ms())?;
            let outbox: Vec<OutRow> = inner.kv_json(KV_REPORT_OUTBOX)?.unwrap_or_default();
            Ok((inner.report_net.clone(), outbox))
        }) else {
            return;
        };
        let Some(net) = net else { return };
        let mut acked: Vec<(String, String)> = Vec::new();
        for row in &due {
            let (Some(to), Ok(sealed)) = (model::parse_hex32(&row.to), hex::decode(&row.sealed)) else {
                continue;
            };
            if net.deliver(PublicKey::from_bytes(to), sealed) {
                acked.push((row.id.clone(), row.to.clone()));
            }
        }
        if acked.is_empty() {
            return;
        }
        let _ = self.run(|inner, _, events| {
            let mut outbox: Vec<OutRow> = inner.kv_json(KV_REPORT_OUTBOX)?.unwrap_or_default();
            outbox.retain(|r| !acked.contains(&(r.id.clone(), r.to.clone())));
            inner.set_kv_json(KV_REPORT_OUTBOX, &outbox)?;
            let mut ids: Vec<&String> = acked.iter().map(|(id, _)| id).collect();
            ids.sort();
            ids.dedup();
            for id in ids {
                let delivered = acked.iter().filter(|(a, _)| a == id).count() as u32;
                let pending = outbox.iter().filter(|r| &r.id == id).count() as u32;
                events.push(Event::ReportStatus { report_id: id.clone(), delivered, pending });
            }
            Ok(())
        });
    }

    /// G-48: a box sync acked (R7: the same answer for every box, before
    /// this runs). Kept only if it opens for me in one of my servers, the
    /// report verifies and was signed by the identity sync bound the peer
    /// to, its time is within 30 days back and 10 minutes ahead, I am the
    /// owner or an admin there, the reporter is a current member, a member
    /// target is a current or removed member, it is new, and the reporter
    /// is under 10 an hour. Anything else is dropped quietly.
    pub fn report_received(&self, from: Option<PublicKey>, sealed: &[u8]) {
        let _ = self.run(|inner, ports, events| {
            let now = ports.clock.now_ms();
            let Some((server, opened)) = inner.open_report(sealed)? else { return Ok(()) };
            // Its log may not be loaded yet (right after start).
            inner.load(server)?;
            let me = inner.me.as_ref().map(Me::key);
            let fresh = opened.ts <= now.saturating_add(report::MAX_AHEAD_MS)
                && now.saturating_sub(opened.ts) <= report::MAX_AGE_MS;
            if from != Some(opened.reporter) || me == Some(opened.reporter) || !fresh {
                return Ok(());
            }
            // Never a report about me, sealed to me by a modified client.
            let about_me = match opened.target {
                report::Target::Member(m) => Some(m) == me,
                report::Target::Message { .. } => {
                    report::check_evidence(&opened).is_some_and(|r| Some(r.author()) == me)
                }
            };
            if about_me {
                return Ok(());
            }
            {
                let view = inner.view(server)?;
                let reporter_in =
                    view.state.is_member(opened.reporter) && !view.is_kicked(&opened.reporter);
                let target_ok = match opened.target {
                    report::Target::Member(m) => {
                        view.state.is_member(m) || view.state.removed.contains_key(&m)
                    }
                    report::Target::Message { .. } => true,
                };
                if !reporter_in || !target_ok {
                    return Ok(());
                }
            }
            if !inner.report_staff(server)?.iter().any(|k| Some(*k) == me) {
                return Ok(());
            }
            let id = model::hex_id(&opened.id());
            let reporter = model::hex_id(opened.reporter.as_bytes());
            let mut seen: Vec<SeenRow> = inner.kv_json(KV_REPORT_SEEN)?.unwrap_or_default();
            seen.retain(|r| now.saturating_sub(r.at) < report::MAX_AGE_MS + DAY_MS);
            // Bounded by count too (oldest out): beyond it, a replay of the
            // oldest is still refused by the 30-day `ts` window only.
            if seen.len() >= MAX_SEEN_REPORTS {
                seen.drain(..=seen.len() - MAX_SEEN_REPORTS);
            }
            let recent = seen
                .iter()
                .filter(|r| r.reporter == reporter && now.saturating_sub(r.at) < HOUR_MS)
                .count();
            if seen.iter().any(|r| r.id == id) || recent >= RECEIVED_PER_REPORTER_HOUR {
                return Ok(());
            }
            seen.push(SeenRow { id, reporter, at: now });
            inner.set_kv_json(KV_REPORT_SEEN, &seen)?;
            let server_hex = model::hex_id(server.as_bytes());
            let mut inbox = inner.inbox(server)?;
            inbox.push(InRow {
                server: server_hex.clone(),
                id: model::hex_id(&opened.id()),
                sealed: hex::encode(sealed),
                at: now,
                dismissed: false,
            });
            if inbox.len() > inner.report_store_cap {
                // The oldest dismissed one, else the oldest.
                let pick = inbox.iter().position(|r| r.dismissed).unwrap_or(0);
                inbox.remove(pick);
            }
            inner.set_inbox(server, &inbox)?;
            let summary = inner.report_summary(server, &opened, now, false)?;
            events.push(Event::ReportReceived { server_id: server_hex, report: summary });
            Ok(())
        });
    }

    /// G-48 `listReports(serverId)`: the reports staff got here, newest
    /// first, never with evidence. `not-allowed` unless I am the owner or
    /// an admin now; losing that role deletes them (A3).
    pub fn list_reports(&self, server_id: &str) -> CoreResult<Vec<ReportSummary>> {
        let server = parse_server(server_id)?;
        self.run(|inner, ports, _| {
            inner.load_mine(server)?;
            inner.prune_reports(ports.clock.now_ms())?;
            inner.staff_check(server)?;
            let inbox = inner.inbox(server)?;
            let mut out = Vec::new();
            for row in inbox.iter().rev() {
                let Ok(sealed) = hex::decode(&row.sealed) else { continue };
                let Some((_, opened)) = inner.open_report(&sealed)? else { continue };
                out.push(inner.report_summary(server, &opened, row.at, row.dismissed)?);
            }
            Ok(out)
        })
    }

    /// G-48 `dismissReport(reportId)`: my own triage, on this device only.
    pub fn dismiss_report(&self, report_id: &str) -> CoreResult<()> {
        self.run(|inner, _, _| {
            let (index, server, _) = inner.find_report(report_id)?;
            inner.staff_check(server)?;
            let mut inbox = inner.inbox(server)?;
            inbox[index].dismissed = true;
            inner.set_inbox(server, &inbox)
        })
    }

    /// Tests only (the Tech Lead's #515 follow-up; feature `test-hooks`,
    /// never in a release build): signs `report` as me, with none of
    /// `reportContent`'s checks, and seals it to `to`, so a test can hand a
    /// receiver what a modified client would send. Not a command.
    #[cfg(feature = "test-hooks")]
    pub fn sealed_report_for_tests(&self, report: &Report, to: PublicKey) -> CoreResult<Vec<u8>> {
        let inner = self.lock();
        let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?;
        let signed = report.sign(me.identity.signing_key()).ok_or(ErrorCode::BadRequest)?;
        groupkeys::seal_box(report.server, &to, &signed, &mut OsRng).map_err(|_| ErrorCode::Internal.into())
    }

    /// Tests only (feature `test-hooks`): how many reports a server's store
    /// keeps, so the eviction can be tested without a thousand boxes.
    #[cfg(feature = "test-hooks")]
    pub fn set_report_store_cap_for_tests(&self, cap: usize) {
        self.lock().report_store_cap = cap;
    }

    /// G-48 `getReportEvidence(reportId)`: the reported message, on an
    /// explicit click only. `not-allowed` unless I am staff there, and, for
    /// the reasons `sexual` and `minor`, unless I have an 18+ claim there
    /// (Product Owner). `bad-request` when the evidence isn't that message
    /// (R4). Its text is plain text for the UI to show as such.
    pub fn get_report_evidence(&self, report_id: &str) -> CoreResult<ReportEvidence> {
        self.run(|inner, ports, _| {
            let (_, server, opened) = inner.find_report(report_id)?;
            inner.staff_check(server)?;
            let me = inner.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
            if opened.reason.sensitive() && !inner.view(server)?.state.adults.contains(&me) {
                return Err(ErrorCode::NotAllowed.into());
            }
            let record = inner.report_evidence(server, &opened)?.ok_or(ErrorCode::BadRequest)?;
            let report::Target::Message { channel, .. } = opened.target else {
                return Err(ErrorCode::NotFound.into());
            };
            let text = chat::try_open(&*ports.cipher, server, channel, record.author(), record.body()).ok();
            Ok(ReportEvidence {
                author_id: model::hex_id(record.author().as_bytes()),
                channel_id: model::hex_id(channel.as_bytes()),
                ts: record.ts(),
                text,
            })
        })
    }
}

fn report_target_hex(target: &report::Target) -> String {
    match target {
        report::Target::Message { record, .. } => model::hex_id(record.as_bytes()),
        report::Target::Member(member) => model::hex_id(member.as_bytes()),
    }
}

impl Inner {
    /// A report store's rows. Unreadable bytes are never overwritten: they
    /// are kept aside under `<key>.unreadable` (the latest only), logged
    /// without content, and the store starts empty.
    fn kv_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> CoreResult<Option<T>> {
        let Some(bytes) = self.db.get(key)? else { return Ok(None) };
        match serde_json::from_slice(&bytes) {
            Ok(rows) => Ok(Some(rows)),
            Err(_) => {
                tracing::warn!(store = key, len = bytes.len(), "unreadable report store kept aside");
                self.db.set(&format!("{key}.unreadable"), &bytes)?;
                self.db.delete(key)?;
                Ok(None)
            }
        }
    }

    /// R4 and the Tech Lead's #515 review: the evidence of a message report,
    /// if it is that very message (`report::check_evidence`) in a channel
    /// that exists in `server`.
    fn report_evidence(&self, server: ServerId, opened: &Report) -> CoreResult<Option<Record>> {
        let Some(record) = report::check_evidence(opened) else { return Ok(None) };
        let report::Target::Message { channel, .. } = opened.target else { return Ok(None) };
        Ok(self.known(server)?.contains(&channel).then_some(record))
    }

    fn set_kv_json<T: Serialize>(&self, key: &str, value: &T) -> CoreResult<()> {
        self.db.set(key, &serde_json::to_vec(value).expect("plain rows"))
    }

    /// The owner and the admins of `server`, current members, not kicked.
    fn report_staff(&mut self, server: ServerId) -> CoreResult<Vec<PublicKey>> {
        self.load(server)?;
        let view = self.view(server)?;
        let state = &view.state;
        Ok(state
            .members
            .iter()
            .copied()
            .filter(|m| !state.kicked.contains(m) && state.role(*m) >= authority::Role::Admin)
            .collect())
    }

    /// `not-allowed` unless I am the owner or an admin of `server` now.
    fn staff_check(&mut self, server: ServerId) -> CoreResult<()> {
        let me = self.me.as_ref().ok_or(ErrorCode::NotFound)?.key();
        if !self.report_staff(server)?.contains(&me) {
            return Err(ErrorCode::NotAllowed.into());
        }
        Ok(())
    }

    /// Opens a box sealed to me in one of my servers and verifies the report
    /// in it; `None` if it is anything else. Every server is tried, so the
    /// work doesn't depend on which one it is for (R7).
    fn open_report(&mut self, sealed: &[u8]) -> CoreResult<Option<(ServerId, Report)>> {
        let Some(me) = self.me.as_ref() else { return Ok(None) };
        let secret = MemberSecret::new(me.identity.signing_key());
        let mut found = None;
        for server in self.db.servers()? {
            if let Ok(signed) = secret.open_box(server, sealed) {
                found = Report::verify(&signed).filter(|r| r.server == server).map(|r| (server, r));
            }
        }
        Ok(found)
    }

    /// My stored report `report_id`: its index in its server's inbox, the
    /// server and its contents. Matched by the stored ID; only the match is
    /// opened (rows from the first release get their ID filled once).
    fn find_report(&mut self, report_id: &str) -> CoreResult<(usize, ServerId, Report)> {
        for server in self.inbox_servers()? {
            let mut inbox = self.inbox(server)?;
            let mut filled = false;
            for row in inbox.iter_mut().filter(|r| r.id.is_empty()) {
                let opened = hex::decode(&row.sealed).ok().map(|s| self.open_report(&s)).transpose()?.flatten();
                if let Some((_, opened)) = opened {
                    row.id = model::hex_id(&opened.id());
                    filled = true;
                }
            }
            if filled {
                self.set_inbox(server, &inbox)?;
            }
            let Some(index) = inbox.iter().position(|r| r.id == report_id) else { continue };
            let sealed = hex::decode(&inbox[index].sealed).map_err(|_| ErrorCode::Internal)?;
            if let Some((found, opened)) = self.open_report(&sealed)? {
                if found == server && model::hex_id(&opened.id()) == report_id {
                    return Ok((index, server, opened));
                }
            }
        }
        Err(ErrorCode::NotFound.into())
    }

    fn inbox_key(server: ServerId) -> String {
        format!("{KV_REPORT_INBOX}/{}", model::hex_id(server.as_bytes()))
    }

    /// The servers with an inbox store, after moving the first release's
    /// single store over (once).
    fn inbox_servers(&mut self) -> CoreResult<Vec<ServerId>> {
        if let Some(legacy) = self.kv_json::<Vec<InRow>>(KV_REPORT_INBOX)? {
            let mut by_server: BTreeMap<String, Vec<InRow>> = BTreeMap::new();
            for row in legacy {
                by_server.entry(row.server.clone()).or_default().push(row);
            }
            for (hex, rows) in by_server {
                let Some(server) = model::parse_hex32(&hex).map(ServerId::from_bytes) else { continue };
                let mut inbox: Vec<InRow> = self.kv_json(&Self::inbox_key(server))?.unwrap_or_default();
                // A move cut short by a crash may have copied some already.
                for row in rows {
                    if !inbox.iter().any(|r| r.sealed == row.sealed) {
                        inbox.push(row);
                    }
                }
                self.set_inbox(server, &inbox)?;
            }
            self.db.delete(KV_REPORT_INBOX)?;
        }
        let list: Vec<String> = self.kv_json(KV_REPORT_INBOXES)?.unwrap_or_default();
        Ok(list.iter().filter_map(|h| model::parse_hex32(h).map(ServerId::from_bytes)).collect())
    }

    /// One server's stored reports, oldest first.
    fn inbox(&mut self, server: ServerId) -> CoreResult<Vec<InRow>> {
        self.inbox_servers()?;
        Ok(self.kv_json(&Self::inbox_key(server))?.unwrap_or_default())
    }

    /// Writes one server's reports; an empty list deletes the store.
    fn set_inbox(&mut self, server: ServerId, rows: &[InRow]) -> CoreResult<()> {
        let hex = model::hex_id(server.as_bytes());
        let mut list: Vec<String> = self.kv_json(KV_REPORT_INBOXES)?.unwrap_or_default();
        if rows.is_empty() {
            self.db.delete(&Self::inbox_key(server))?;
            list.retain(|h| *h != hex);
        } else {
            self.set_kv_json(&Self::inbox_key(server), &rows)?;
            if !list.contains(&hex) {
                list.push(hex);
            }
        }
        self.set_kv_json(KV_REPORT_INBOXES, &list)
    }

    fn report_summary(
        &mut self,
        server: ServerId,
        opened: &Report,
        received_at: u64,
        dismissed: bool,
    ) -> CoreResult<ReportSummary> {
        let evidence = self.report_evidence(server, opened)?;
        let (target, reported) = match opened.target {
            report::Target::Message { channel, record } => (
                ReportTarget::Message {
                    message_id: model::hex_id(record.as_bytes()),
                    channel_id: model::hex_id(channel.as_bytes()),
                },
                evidence.as_ref().map(|r| r.author()),
            ),
            report::Target::Member(member) => {
                (ReportTarget::Member { user_id: model::hex_id(member.as_bytes()) }, Some(member))
            }
        };
        let me = self.me.as_ref().map(Me::key);
        let adult = match me {
            Some(me) => self.view(server)?.state.adults.contains(&me),
            None => false,
        };
        Ok(ReportSummary {
            id: model::hex_id(&opened.id()),
            server_id: model::hex_id(server.as_bytes()),
            reporter_id: model::hex_id(opened.reporter.as_bytes()),
            target,
            reported_id: reported.map(|k| model::hex_id(k.as_bytes())).unwrap_or_default(),
            reason: opened.reason.name().to_owned(),
            text: (!opened.text.is_empty()).then(|| opened.text.clone()),
            ts: opened.ts,
            received_at,
            dismissed,
            evidence_valid: evidence.is_some(),
            evidence_withheld: opened.reason.sensitive() && !adult,
        })
    }

    /// A3, A2, R1: drops what I may no longer hold. My stored reports of a
    /// server where I'm not the owner or an admin now (or that I left); my
    /// outbox rows for a server I left, older than 30 days, or whose
    /// recipient is no longer staff or is the reported member.
    fn prune_reports(&mut self, now: u64) -> CoreResult<()> {
        let me = self.me.as_ref().map(Me::key);
        let mut staff: HashMap<String, Vec<String>> = HashMap::new();
        let mut member_of: HashSet<String> = HashSet::new();
        for server in self.db.servers()? {
            let list = self.report_staff(server)?;
            let hex = model::hex_id(server.as_bytes());
            let view = self.view(server)?;
            if me.is_some_and(|me| view.state.is_member(me) && !view.is_kicked(&me)) {
                member_of.insert(hex.clone());
            }
            staff.insert(hex, list.iter().map(|k| model::hex_id(k.as_bytes())).collect());
        }
        let me_hex = me.map(|k| model::hex_id(k.as_bytes())).unwrap_or_default();
        // A server's whole store goes when I'm no longer staff there, or no
        // longer in it at all (left, kicked, purged).
        for server in self.inbox_servers()? {
            let hex = model::hex_id(server.as_bytes());
            if !staff.get(&hex).is_some_and(|s| s.contains(&me_hex)) {
                self.set_inbox(server, &[])?;
            }
        }
        let outbox: Vec<OutRow> = self.kv_json(KV_REPORT_OUTBOX)?.unwrap_or_default();
        let kept: Vec<OutRow> = outbox
            .iter()
            .filter(|r| {
                member_of.contains(&r.server)
                    && now.saturating_sub(r.at) < report::MAX_AGE_MS
                    && r.to != r.reported
                    && staff.get(&r.server).is_some_and(|s| s.contains(&r.to))
            })
            .cloned()
            .collect();
        if kept.len() != outbox.len() {
            self.set_kv_json(KV_REPORT_OUTBOX, &kept)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod birth_date_tests {
    use super::{PendingBirth, Profile, AGE_RAISE_DELAY_MS};

    /// 2026-11-03.
    const NOW: u64 = 20_760 * 86_400_000;

    fn profile(birth: &str, pending: Option<PendingBirth>) -> Profile {
        Profile { birth_date: birth.into(), pending_birth_date: pending, ..Profile::default() }
    }

    fn pending(date: &str, correction: bool, capped: bool) -> Option<PendingBirth> {
        Some(PendingBirth { date: date.into(), effective_at: NOW + AGE_RAISE_DELAY_MS, correction, capped })
    }

    /// G-77: a correction counts from the current date until it settles,
    /// then its date replaces it; the restore form counts at most 17; a
    /// correction made over a waiting restore-form raise keeps the cap.
    #[test]
    fn corrections_count_from_the_current_date_until_they_settle() {
        let mut fix = profile("2010-01-01", pending("1990-01-01", true, false));
        assert_eq!(fix.effective_age(NOW), Some(16));
        assert!(!fix.settle(NOW + AGE_RAISE_DELAY_MS - 1));
        assert!(fix.pending_birth_date.is_some(), "not due: kept");
        assert!(fix.settle(NOW + AGE_RAISE_DELAY_MS));
        assert_eq!(fix.birth_date, "1990-01-01");
        assert!(fix.pending_birth_date.is_none() && fix.birth_date_trusted);

        let restored = profile("1990-01-01", pending("1990-01-01", false, false));
        assert_eq!(restored.effective_age(NOW), Some(17));
        let mut over = profile("1990-01-01", pending("1980-01-01", true, true));
        assert_eq!(over.effective_age(NOW), Some(17), "the restore cap stays");
        assert!(over.settle(NOW + AGE_RAISE_DELAY_MS));
        assert_eq!(over.effective_age(NOW + AGE_RAISE_DELAY_MS), Some(46));

        // An adult raising an adult age: no cap while it waits.
        let older = profile("1990-01-01", pending("1980-01-01", true, false));
        assert_eq!(older.effective_age(NOW), Some(36));
    }

    /// Tech Lead on #512: a lowering (or the same date) over a waiting
    /// restore cap keeps the cap until its own time, for the new date; a
    /// raise over it keeps it too. Without a cap, a lowering leaves nothing.
    #[test]
    fn a_restore_cap_survives_corrections() {
        use crate::types::AgeCorrectionKind::{Lower, Raise, Same};
        let until = NOW + AGE_RAISE_DELAY_MS;
        // Restored as 1990 (capped at 17); "corrected" to 17 today, 18 tomorrow.
        let mut p = profile("1990-01-01", pending("1990-01-01", false, false));
        p.correct(Lower, "2008-11-04", 0, NOW);
        assert_eq!(p.birth_date, "2008-11-04");
        let kept = p.pending_birth_date.as_ref().unwrap();
        assert_eq!((kept.effective_at, kept.correction), (until, false), "the cap stays, uncancellable");
        assert_eq!(p.effective_age(NOW + 2 * 86_400_000), Some(17), "18 by date, still capped");
        assert_eq!(p.effective_age(until), Some(18));

        let mut same = profile("1990-01-01", pending("1990-01-01", false, false));
        same.correct(Same, "1990-01-01", 0, NOW);
        assert_eq!(same.effective_age(NOW), Some(17));

        let mut raised = profile("1990-01-01", pending("1990-01-01", false, false));
        raised.correct(Raise, "1980-01-01", NOW + 2 * AGE_RAISE_DELAY_MS, NOW);
        assert!(raised.pending_birth_date.as_ref().unwrap().capped);
        assert_eq!(raised.effective_age(NOW), Some(17));

        let mut free = profile("1990-01-01", None);
        free.correct(Lower, "2000-01-01", 0, NOW);
        assert!(free.pending_birth_date.is_none());
        assert_eq!(free.effective_age(NOW), Some(26));
    }

    /// Profiles saved before G-77 read their pending as the restore form.
    #[test]
    fn an_old_pending_reads_as_the_restore_form() {
        let old: PendingBirth = serde_json::from_str(r#"{"date":"1990-01-01","effectiveAt":5}"#).unwrap();
        assert!(!old.correction && !old.capped);
    }
}

// ---- Required updates (docs/design/required-update.md) ----------------------
//
// An accepted signed manifest that revokes this version makes an update
// required. The core then (RU1, the security lead's condition) signs nothing
// on its own and syncs nothing, for the rest of the process: every signing
// path checks `may_sign`, the sync round does nothing, and the network goes
// quiet. Update checks and downloads (HTTPS, not the P2P network) go on, at
// once and then every 15 minutes.

/// Between update checks while an update is required ("not available yet"
/// keeps checking).
pub const REQUIRED_RECHECK: Duration = Duration::from_secs(15 * 60);

impl Inner {
    /// RU1: `update-required` while a required update is pending, and the
    /// same while the launch gate holds (`checking`, `unverified`).
    fn may_sign(&self) -> CoreResult<()> {
        if self.sync_held() {
            return Err(ErrorCode::UpdateRequired.into());
        }
        Ok(())
    }

    /// RU1 or the launch gate: no sync, no signing, no network.
    fn sync_held(&self) -> bool {
        self.update_required.is_some() || self.update_hold.is_some()
    }
}

// ---- The launch gate (docs/design/always-required-update.md §2) -------------
//
// Every start checks for updates before it syncs. mvs-core opens the core,
// calls `hold_for_launch_check`, and starts the network only once
// `wait_network_release` says so: until the check settles, nothing is
// dialled, gossiped, relayed or signed (SL on #700). Up to date, or a failed
// check within 7 days of the last verified one: released. A revocation: the
// required gate (RU1), never released. A failed check past the grace, or a
// clock behind what was seen: `unverified`, retried every 15 minutes and on
// "Try again", released once a check verifies.

impl Core {
    /// In-app update is on (`with_updates`).
    pub fn updates_on(&self) -> bool {
        self.updates.is_some()
    }

    /// Holds sync for the launch check (`checking`). mvs-core calls it right
    /// after `with_updates`; without updates there is nothing to check.
    pub fn hold_for_launch_check(&self) {
        if self.updates.is_none() {
            return;
        }
        self.lock().update_hold = Some(UpdateHold::Checking);
        self.net_gate.0.lock().unwrap_or_else(|p| p.into_inner()).open = false;
    }

    /// A packaged build that can't check (no update root, SL on #700): held
    /// as `unverified` for the whole run, never released.
    pub fn hold_unverified(&self) {
        self.lock().update_hold = Some(UpdateHold::Unverified);
        self.net_gate.0.lock().unwrap_or_else(|p| p.into_inner()).open = false;
    }

    /// Blocks until the network may start (true), or until the core stops
    /// (false). At once when nothing holds it.
    pub fn wait_network_release(&self) -> bool {
        let (lock, cvar) = &self.net_gate;
        let gate = lock.lock().unwrap_or_else(|p| p.into_inner());
        let gate = cvar.wait_while(gate, |g| !g.open && !g.stopped).unwrap_or_else(|p| p.into_inner());
        gate.open && !gate.stopped
    }

    /// Sets the hold, emits `update.hold` when it changed, and opens the
    /// network gate when `release`.
    fn set_hold(&self, hold: Option<UpdateHold>, release: bool) {
        let changed = {
            let mut inner = self.lock();
            let changed = inner.update_hold != hold;
            inner.update_hold = hold;
            changed
        };
        if release {
            let (lock, cvar) = &self.net_gate;
            lock.lock().unwrap_or_else(|p| p.into_inner()).open = true;
            cvar.notify_all();
        }
        if changed {
            let last_verified_at = self.hold_last_verified_at(hold);
            self.emit(vec![Event::UpdateHold { reason: hold, last_verified_at }]);
        }
    }

    /// `lastVerifiedAt` for `unverified`, else `None`.
    fn hold_last_verified_at(&self, hold: Option<UpdateHold>) -> Option<u64> {
        if hold != Some(UpdateHold::Unverified) {
            return None;
        }
        let (updates, channel) = (self.updates.as_ref()?, self.ui_channel().ok()?);
        updates.last_verified_at_ms(channel)
    }

    /// The launch phase of `run_update_loop`. False once stopped.
    fn run_launch_check(&self, updates: &Updates) -> bool {
        use crate::update::{LaunchVerdict, LAUNCH_CHECK_TIMEOUT};
        loop {
            let verdict = match self.ui_channel() {
                Ok(channel) => updates.launch_check(channel, self.now_secs(), LAUNCH_CHECK_TIMEOUT),
                Err(_) => LaunchVerdict::Unverified,
            };
            self.refresh_required();
            match verdict {
                LaunchVerdict::Go => {
                    self.set_hold(None, true);
                    return true;
                }
                // The required gate (RU1) takes over; the network stays down.
                LaunchVerdict::Required => {
                    self.set_hold(None, false);
                    return true;
                }
                LaunchVerdict::Unverified => {
                    self.set_hold(Some(UpdateHold::Unverified), false);
                    if !updates.wait(REQUIRED_RECHECK) {
                        return false;
                    }
                }
            }
        }
    }
}

impl Core {
    /// Reads the updater's verdict and applies it. Turning on (or a newer
    /// version on offer) emits `update.required`, quiets the network and
    /// wakes the update loop so the download starts at once. Never turns
    /// off within a process: only a restart into a version that isn't
    /// revoked clears it.
    fn refresh_required(&self) {
        let Some(updates) = &self.updates else { return };
        let Ok(channel) = self.ui_channel() else { return };
        let Some(now) = updates.required(channel) else { return };
        let changed = {
            let mut inner = self.lock();
            let changed = inner.update_required.as_ref() != Some(&now);
            inner.update_required = Some(now.clone());
            changed
        };
        if changed {
            // RU1: no voice frames either (SL on #556).
            self.media.shut();
            self.ports.network.set_quiet();
            updates.wake();
            self.emit(vec![Event::UpdateRequired(UpdateRequired { version: now })]);
        }
    }
}

#[cfg(test)]
mod rotation_handle_tests {
    use super::control_handle;

    /// G-53r-2 (SL): `replaces` uses the wire's own derivation (sync's
    /// control-log topic), never a second one; pinned.
    #[test]
    fn replaces_is_the_wire_control_handle() {
        let secret = [0x44; 32];
        let wire = sync::ServerSecret::from_bytes(secret).handle(sync::Scope::Control);
        assert_eq!(control_handle(&secret), *wire.as_bytes());
        assert_eq!(hex::encode(control_handle(&secret)), "d994f74f15176ffec7e2bfb89304f9d9c8e9d2368e3be809b83456a0664f7eaf");
    }
}
