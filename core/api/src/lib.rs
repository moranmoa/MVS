//! The MVS core API: what the UI calls. Mirrors `CoreApi` in
//! `ui/src/core/api.ts` and `ui/src/core/types.ts`, and stays shell-agnostic:
//! a shell (Tauri, Electron, plain IPC) only forwards JSON to
//! [`Core::handle`] and forwards [`Event`]s from its [`EventSink`].
//!
//! In process, no network yet. Wired to `identity` (create, restore, the
//! recovery check before creating a server), `records` + `authority`
//! (servers, roles, kicks) and a local SQLite store. Sync networking and
//! group encryption sit behind [`Network`] and [`GroupCipher`] until their
//! crates are merged.

mod access;
mod applock;
pub mod avatar;
pub mod backup;
mod chat;
pub mod crypto;
mod datadir;
mod devicelink;
mod db;
mod dispatch;
mod gate;
pub mod heldnet;
pub mod invite_link;
mod model;
pub mod netdiag;
mod ports;
pub mod reaction;
// Member recovery: the pure parts first; the service wiring follows.
#[allow(dead_code)]
mod recovery;
#[allow(dead_code)]
mod recovery_holder;
#[allow(dead_code)]
mod recovery_device;
mod rekey;
mod service;
pub mod sidecar;
pub mod syncnet;
pub mod types;
pub mod update;
pub mod report;
pub mod relay_health;
pub mod typing;
mod voice;
mod voice_media;

pub use access::{KeyBinder, MemberReadGate, MemberStubGate, BINDING_PREFIX};
pub use dispatch::NOT_YET;
pub use gate::MemberGate;
pub use ports::{
    CipherError, CipherOutcome, Clock, CollectingSink, EventSink, FixedClock, GroupCipher,
    LoopbackNetwork, Network, Opened, OpenedSecret, PendingGroupKeys, PreviousSecret, Ports, Reach, RelayPresence,
    RelayStat, ServerPresence, SharedSecrets,
    SystemClock, store_identity_tag,
};
pub use rekey::{JOIN_REKEY_BURST, JOIN_REKEY_REFILL_MS};
pub use service::{finish_sign_out, sign_out_pending, stored_relay_only};
pub use service::{
    Config, Core, ADMIN_LEAVE_JITTER_MS, ADMIN_LEAVE_ROTATE_MS, AGE_RAISE_DELAY_MS, PREVIOUS_SECRET_FOR_MS, BACKUP_BUDDIES, BACKUP_REPUBLISH_MS, BUDDY_CHECK_MS, BACKUP_RETRY_FIRST_MS, BACKUP_RETRY_MAX_MS, CHALLENGE_POSITIONS, CLOSED_RETENTION_MS, JOIN_RETRY_FIRST, JOIN_RETRY_FOR,
    JOIN_KEY_WAIT, JOIN_RETRY_MAX, KEY_PENDING_FOR, KEY_PENDING_PREFIX, MAX_CHECK_FAILURES, MAX_KEY_PENDING,
    MEMBER_RELAY_CAP_DEFAULT_MB, MEMBER_RELAY_CAP_MB, PROFILE_POST_BURST, PROFILE_POST_EVERY_MS, REKEY_WAKE_FLOOR,
    SYNC_EVERY,
};
pub use types::*;
pub use report::ReportNet;
pub use typing::TypingNet;
pub use voice_media::VoiceFrames;
pub use voice::{
    VoiceNet, CLOCK_WINDOW_MS, HELLO_EVERY_MS, HELLO_TIMEOUT_MS, MAX_PARTICIPANTS, MAX_PAYLOAD,
    SIGNAL_PREFIX,
};
