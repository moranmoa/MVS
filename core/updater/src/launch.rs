//! The launch gate's memory (docs/design/always-required-update.md §2.2,
//! with the Security Lead's conditions G1–G4 and E1–E2 on #700).
//!
//! Every app start checks for updates before it syncs. When that check
//! fails (offline, the host unreachable, a timeout), the app still syncs if
//! it last verified a signed manifest less than [`GRACE_SECS`] ago. Past
//! that, or when the clock looks wound back, it stays held (`unverified`).
//!
//! What counts as verified (G1): a manifest validly signed for this
//! channel whose `issued_at` is at least the highest one seen. An older one
//! is a failed check: it refreshes nothing. An expired manifest counts only
//! up to its expiry (E1: `last_verified_at = min(now, expires_at)`), so the
//! grace runs out 7 days after it expires, however often it is served.
//!
//! This state is this device's own (G4): it is never put in a record, a
//! sync payload or `lv:N`. Deleting it only resets the grace to now, as a
//! reinstall does; local tampering is out of scope (the gate protects the
//! network from honest clients that are behind, not from a modified one).

use serde::{Deserialize, Serialize};

use crate::{FreshnessProof, MAX_CLOCK_SKEW_SECS};

/// How long after the last verified check a failed launch check still
/// starts sync (SL: 7 days).
pub const GRACE_SECS: u64 = 7 * 86_400;

/// `launch.json` in the update state folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LaunchRecord {
    /// Local time (Unix seconds) of the last check that counted (G1), capped
    /// at the manifest's expiry (E1). The first run starts it at "now".
    pub last_verified_at: u64,
    /// The highest signed `issued_at` this device has seen. Never goes down.
    pub highest_issued_at: u64,
}

/// Where a launch stands against the grace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grace {
    /// A failed check still starts sync.
    Within,
    /// More than [`GRACE_SECS`] since the last verified check.
    Past,
    /// The clock is behind what this device already saw (G2): treated as
    /// past the grace until a check succeeds.
    ClockBehind,
}

impl LaunchRecord {
    /// No record yet (a fresh install, or the file was lost): the running
    /// version counts as verified now (design §2.2, "first run").
    pub fn first_run(now: u64) -> LaunchRecord {
        LaunchRecord { last_verified_at: now, highest_issued_at: 0 }
    }

    /// Notes a validly signed manifest. True when it counted (G1): this
    /// channel and not older than the highest `issued_at` seen. Then
    /// `last_verified_at` becomes `min(now, expires_at)` (E1). False leaves
    /// the record as it was.
    pub fn note(&mut self, proof: &FreshnessProof, channel: &str, now: u64) -> bool {
        if proof.channel != channel || proof.issued_at < self.highest_issued_at {
            return false;
        }
        self.highest_issued_at = proof.issued_at;
        self.last_verified_at = now.min(proof.expires_at);
        true
    }

    /// G2: the clock went back if `now` is before the last verified check,
    /// or more than a day before the newest signed `issued_at`.
    pub fn grace(&self, now: u64) -> Grace {
        if now < self.last_verified_at || now < self.highest_issued_at.saturating_sub(MAX_CLOCK_SKEW_SECS) {
            return Grace::ClockBehind;
        }
        if now - self.last_verified_at < GRACE_SECS {
            Grace::Within
        } else {
            Grace::Past
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    fn proof(issued_at: u64, expires_at: u64) -> FreshnessProof {
        FreshnessProof { channel: "alpha".into(), issued_at, expires_at, revoked: Default::default() }
    }

    #[test]
    fn a_fresh_manifest_refreshes_the_grace() {
        let mut r = LaunchRecord::first_run(NOW - 30 * DAY);
        assert_eq!(r.grace(NOW), Grace::Past);
        assert!(r.note(&proof(NOW - DAY, NOW + 13 * DAY), "alpha", NOW));
        assert_eq!(r, LaunchRecord { last_verified_at: NOW, highest_issued_at: NOW - DAY });
        assert_eq!(r.grace(NOW + 7 * DAY - 1), Grace::Within);
        assert_eq!(r.grace(NOW + 7 * DAY), Grace::Past);
    }

    #[test]
    fn an_older_manifest_or_another_channel_refreshes_nothing() {
        let mut r = LaunchRecord { last_verified_at: NOW - 6 * DAY, highest_issued_at: NOW - 6 * DAY };
        let before = r;
        // G1: a validly signed but older body is a failed check (rollback).
        assert!(!r.note(&proof(NOW - 20 * DAY, NOW + DAY), "alpha", NOW));
        let mut beta = proof(NOW, NOW + 14 * DAY);
        beta.channel = "beta".into();
        assert!(!r.note(&beta, "alpha", NOW));
        assert_eq!(r, before);
        // The same body again still counts (a re-fetch is not a rollback).
        assert!(r.note(&proof(NOW - 6 * DAY, NOW + 8 * DAY), "alpha", NOW));
        assert_eq!(r.last_verified_at, NOW);
    }

    #[test]
    fn an_expired_manifest_counts_only_until_its_expiry() {
        // E1: served long after expiry, it can't keep anyone syncing: the
        // grace ends 7 days after `expires_at`, however often it is fetched.
        let expires = NOW - 3 * DAY;
        let mut r = LaunchRecord::first_run(NOW - 20 * DAY);
        assert!(r.note(&proof(expires - 14 * DAY, expires), "alpha", NOW));
        assert_eq!(r.last_verified_at, expires);
        assert_eq!(r.grace(NOW), Grace::Within);
        assert!(r.note(&proof(expires - 14 * DAY, expires), "alpha", expires + 7 * DAY));
        assert_eq!(r.grace(expires + 7 * DAY), Grace::Past);
    }

    #[test]
    fn a_clock_behind_what_was_seen_is_past_the_grace() {
        let r = LaunchRecord { last_verified_at: NOW, highest_issued_at: NOW - DAY };
        // G2, first half: before the last verified check.
        assert_eq!(r.grace(NOW - 1), Grace::ClockBehind);
        // G2, second half: more than a day before the newest signed time,
        // even with no verified check after it.
        let r = LaunchRecord { last_verified_at: NOW - 10 * DAY, highest_issued_at: NOW };
        assert_eq!(r.grace(NOW - DAY), Grace::Past, "a day of skew is allowed");
        assert_eq!(r.grace(NOW - DAY - 1), Grace::ClockBehind);
        // A check that succeeds clears it.
        let mut r = LaunchRecord { last_verified_at: NOW + 30 * DAY, highest_issued_at: NOW };
        assert_eq!(r.grace(NOW), Grace::ClockBehind);
        assert!(r.note(&proof(NOW, NOW + 14 * DAY), "alpha", NOW));
        assert_eq!(r.grace(NOW), Grace::Within);
    }

    #[test]
    fn the_record_keeps_its_shape() {
        let r = LaunchRecord { last_verified_at: 5, highest_issued_at: 4 };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, r#"{"lastVerifiedAt":5,"highestIssuedAt":4}"#);
        assert!(serde_json::from_str::<LaunchRecord>(r#"{"lastVerifiedAt":5,"highestIssuedAt":4,"x":1}"#).is_err());
    }
}
