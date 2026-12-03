//! Relay health (#638, UX spec `docs/ux/specs/relay-health.md`, #663): how
//! well a server works through its members' computers, without the MVS
//! relay. Staff see `{ countBucket, colour, measuring }`; anyone below admin
//! gets nothing (SL condition 1, enforced in the core).
//!
//! - The count: this server's members (me excluded) whose relay offer this
//!   computer holds now, capped at 6+.
//! - good: at least [`GOOD_RELAYS`] relays that are current now and were
//!   present in at least 95% of the buckets this computer observed the
//!   server in (PO on #686: off, asleep or offline time counts for nothing).
//! - low: 0 to [`LOW_MAX`] current relays, even while measuring.
//! - fair: anything else.
//! - measuring: fewer than [`MEASURING_BELOW`] observed buckets (6 h) in the
//!   last 24 h; it only blocks good.
//!
//! Recomputed only on the fixed 10-minute tick ([`TICK_MS`], SL): never on
//! an event, so a change can't be tied to a member turning relaying on.
//! Built only from what sync already holds (RR3): no queries.

use std::collections::BTreeSet;

use records::PublicKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ports::ServerPresence;

/// The fixed tick, wall-clock aligned.
pub const TICK_MS: u64 = 10 * 60 * 1000;
/// Observed buckets (6 h) below which a server is still measuring (#686).
pub const MEASURING_BELOW: u16 = 36;
/// Uptime for good, in percent of the observed buckets.
pub const GOOD_PERCENT: u32 = 95;
/// Relays at 95% for "good".
pub const GOOD_RELAYS: usize = 6;
/// Up to this many current relays is "low".
pub const LOW_MAX: usize = 2;

/// `relayHealth`'s answer (UX spec §1): the bucketed count, the state and
/// whether this computer is still measuring. Never `good` while measuring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayHealth {
    /// `null` only in the members' "state only" view (not used by default).
    pub count_bucket: Option<CountBucket>,
    pub colour: RelayColour,
    pub measuring: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayColour {
    Good,
    Fair,
    Low,
}

/// `0 | 1 | 2 | 3 | 4 | 5 | '6+'`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountBucket(u8);

impl CountBucket {
    pub fn of(count: usize) -> CountBucket {
        CountBucket(count.min(GOOD_RELAYS) as u8)
    }
}

impl Serialize for CountBucket {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if usize::from(self.0) >= GOOD_RELAYS {
            s.serialize_str("6+")
        } else {
            s.serialize_u8(self.0)
        }
    }
}

impl<'de> Deserialize<'de> for CountBucket {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(s) if s == "6+" => Ok(CountBucket(GOOD_RELAYS as u8)),
            serde_json::Value::Number(n) => match n.as_u64() {
                Some(n) if (n as usize) < GOOD_RELAYS => Ok(CountBucket(n as u8)),
                _ => Err(serde::de::Error::custom("bad countBucket")),
            },
            _ => Err(serde::de::Error::custom("bad countBucket")),
        }
    }
}

/// The tick a time falls in.
pub fn tick_of(now_ms: u64) -> u64 {
    now_ms / TICK_MS
}

/// One server's health from the presence sync holds for it, for the staff
/// view. A relay counts toward good only if it is current now and at
/// 95% of the observed buckets (TL on #686); integers only.
pub fn compute(presence: &ServerPresence, members: &BTreeSet<PublicKey>, me: PublicKey) -> RelayHealth {
    let observed = u32::from(presence.observed_buckets);
    let ours = presence.relays.iter().filter(|r| r.member != me && members.contains(&r.member));
    let (mut current, mut steady) = (0usize, 0usize);
    for relay in ours.filter(|r| r.current) {
        current += 1;
        if u32::from(relay.present_observed) * 100 >= GOOD_PERCENT * observed {
            steady += 1;
        }
    }
    let measuring = presence.observed_buckets < MEASURING_BELOW;
    let colour = if current <= LOW_MAX {
        RelayColour::Low
    } else if steady >= GOOD_RELAYS && !measuring {
        RelayColour::Good
    } else {
        RelayColour::Fair
    };
    RelayHealth { count_bucket: Some(CountBucket::of(current)), colour, measuring }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::RelayStat;

    fn key(n: u8) -> PublicKey {
        PublicKey::from_bytes(records::SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes())
    }

    /// Relays as (member, current, present_observed).
    fn presence(observed: u16, relays: &[(u8, bool, u16)]) -> ServerPresence {
        ServerPresence {
            observed_buckets: observed,
            relays: relays
                .iter()
                .map(|&(n, current, present_observed)| RelayStat { member: key(n), current, present_observed })
                .collect(),
        }
    }

    fn members(ns: impl IntoIterator<Item = u8>) -> BTreeSet<PublicKey> {
        ns.into_iter().map(key).collect()
    }

    fn colour(observed: u16, relays: &[(u8, bool, u16)]) -> RelayColour {
        compute(&presence(observed, relays), &members(1..=10), key(99)).colour
    }

    fn steady(n: u8, present: u16) -> Vec<(u8, bool, u16)> {
        (1..=n).map(|i| (i, true, present)).collect()
    }

    /// The PO's boundaries (#638, #686): 2/3 relays, 5/6 relays, and 95% of
    /// the observed buckets: 34/36 isn't good, 35/36 is.
    #[test]
    fn the_thresholds_match_the_po_tests() {
        assert_eq!(colour(144, &steady(2, 144)), RelayColour::Low, "2 relays: low");
        assert_eq!(colour(144, &steady(3, 144)), RelayColour::Fair, "3 relays: fair");
        assert_eq!(colour(144, &steady(5, 144)), RelayColour::Fair, "5 at 100%: fair");
        assert_eq!(colour(144, &steady(6, 144)), RelayColour::Good, "6 at 100%: good");
        assert_eq!(colour(36, &steady(6, 34)), RelayColour::Fair, "34/36 = 94.4%");
        assert_eq!(colour(36, &steady(6, 35)), RelayColour::Good, "35/36 = 97.2%");
        // Off for 16 h: 48 observed buckets, present in all of them.
        assert_eq!(colour(48, &steady(6, 48)), RelayColour::Good, "unobserved buckets are neutral");
        assert_eq!(colour(144, &[]), RelayColour::Low);
        let all = compute(&presence(144, &steady(9, 144)), &members(1..=10), key(99));
        assert_eq!(all.count_bucket, Some(CountBucket(6)), "capped at 6+");
    }

    /// TL on #686: a relay at 100% that isn't current now doesn't count
    /// toward the 6.
    #[test]
    fn good_needs_six_that_are_current_now() {
        let mut six = steady(6, 144);
        six[5].1 = false;
        assert_eq!(colour(144, &six), RelayColour::Fair);
    }

    /// Measuring below 36 observed buckets blocks only good.
    #[test]
    fn measuring_blocks_only_good() {
        let young = compute(&presence(35, &steady(6, 35)), &members(1..=10), key(99));
        assert_eq!(young, RelayHealth { count_bucket: Some(CountBucket(6)), colour: RelayColour::Fair, measuring: true });
        let ready = compute(&presence(36, &steady(6, 36)), &members(1..=10), key(99));
        assert_eq!((ready.colour, ready.measuring), (RelayColour::Good, false), "36 observed: a colour");
        assert_eq!(colour(0, &[(1, true, 0)]), RelayColour::Low);
    }

    /// Only this server's current members count, never me, and an offer
    /// that isn't current doesn't either.
    #[test]
    fn only_current_offers_of_other_members_count() {
        let p = presence(144, &[(1, true, 144), (2, true, 144), (3, false, 144), (4, true, 10), (50, true, 144)]);
        let h = compute(&p, &members([1, 2, 3, 4]), key(1));
        assert_eq!(h.count_bucket, Some(CountBucket(2)), "2 and 4");
        assert_eq!(h.colour, RelayColour::Low);
    }

    #[test]
    fn the_wire_form_is_exact() {
        let h = RelayHealth { count_bucket: Some(CountBucket(6)), colour: RelayColour::Good, measuring: false };
        assert_eq!(serde_json::to_value(h).unwrap(), serde_json::json!({ "countBucket": "6+", "colour": "good", "measuring": false }));
        let h = RelayHealth { count_bucket: Some(CountBucket(4)), colour: RelayColour::Fair, measuring: true };
        assert_eq!(serde_json::to_value(h).unwrap(), serde_json::json!({ "countBucket": 4, "colour": "fair", "measuring": true }));
        assert!(serde_json::from_value::<CountBucket>(serde_json::json!(6)).is_err());
        assert!(serde_json::from_value::<CountBucket>(serde_json::json!("7+")).is_err());
        assert_eq!(tick_of(TICK_MS * 3 + 5), 3);
    }
}
