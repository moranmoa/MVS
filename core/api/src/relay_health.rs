//! Relay health (#638, UX spec `docs/ux/specs/relay-health.md`, #663): how
//! well a server works through its members' computers, without the MVS
//! relay. Staff see `{ countBucket, colour, measuring }`; anyone below admin
//! gets nothing (SL condition 1, enforced in the core).
//!
//! - The count: this server's members (me excluded) whose relay offer this
//!   computer holds now, capped at 6+.
//! - good: at least [`GOOD_RELAYS`] current relays present in at least
//!   [`GOOD_BUCKETS`] of the last [`DAY_BUCKETS`] ten-minute buckets (95%).
//! - low: 0 to [`LOW_MAX`] current relays, even while measuring.
//! - fair: anything else.
//! - measuring: this computer's data covers under 24 h; it only blocks good.
//!
//! Recomputed only on the fixed 10-minute tick ([`TICK_MS`], SL): never on
//! an event, so a change can't be tied to a member turning relaying on.
//! Built only from what sync already holds (RR3): no queries.

use std::collections::BTreeSet;

use records::PublicKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ports::RelayPresence;

/// The fixed tick, wall-clock aligned.
pub const TICK_MS: u64 = 10 * 60 * 1000;
/// Ten-minute buckets in 24 h.
pub const DAY_BUCKETS: u16 = 144;
/// 95% of a day's buckets, rounded up.
pub const GOOD_BUCKETS: u16 = 137;
/// Relays at 95% for "good".
pub const GOOD_RELAYS: usize = 6;
/// Up to this many current relays is "low".
pub const LOW_MAX: usize = 2;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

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

/// One server's health from the presence sync holds, for the staff view.
pub fn compute(presence: &RelayPresence, members: &BTreeSet<PublicKey>, me: PublicKey) -> RelayHealth {
    let ours = presence.relays.iter().filter(|r| r.member != me && members.contains(&r.member));
    let (mut current, mut steady) = (0usize, 0usize);
    for relay in ours {
        if relay.current {
            current += 1;
            if relay.buckets_present >= GOOD_BUCKETS {
                steady += 1;
            }
        }
    }
    let measuring = presence.covered_ms < DAY_MS;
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

    fn presence(relays: &[(u8, bool, u16)], covered_ms: u64) -> RelayPresence {
        RelayPresence {
            relays: relays.iter().map(|&(n, current, buckets_present)| RelayStat { member: key(n), current, buckets_present }).collect(),
            covered_ms,
        }
    }

    fn members(ns: impl IntoIterator<Item = u8>) -> BTreeSet<PublicKey> {
        ns.into_iter().map(key).collect()
    }

    /// The PO's boundary tests (#638): 2/3 relays, 5/6 relays, 94/95%.
    #[test]
    fn the_thresholds_match_the_po_tests() {
        let all = members(1..=10);
        let me = key(99);
        let h = |relays: &[(u8, bool, u16)]| compute(&presence(relays, DAY_MS), &all, me);
        let steady = |ns: std::ops::RangeInclusive<u8>| ns.map(|n| (n, true, 144)).collect::<Vec<_>>();
        assert_eq!(h(&steady(1..=2)).colour, RelayColour::Low, "2 relays: low");
        assert_eq!(h(&steady(1..=3)).colour, RelayColour::Fair, "3 relays: fair");
        assert_eq!(h(&steady(1..=5)).colour, RelayColour::Fair, "5 at 100%: fair");
        assert_eq!(h(&steady(1..=6)).colour, RelayColour::Good, "6 at 100%: good");
        // 95% of 144 buckets is 136.8: 137 counts, 136 doesn't.
        let at = |buckets: u16| (1..=6u8).map(|n| (n, true, buckets)).collect::<Vec<_>>();
        assert_eq!(h(&at(137)).colour, RelayColour::Good, "95%");
        assert_eq!(h(&at(136)).colour, RelayColour::Fair, "94%");
        assert_eq!(h(&[]).colour, RelayColour::Low);
        assert_eq!(h(&[]).count_bucket, Some(CountBucket(0)));
        assert_eq!(h(&steady(1..=9)).count_bucket, Some(CountBucket(6)), "capped at 6+");
    }

    /// Measuring blocks only good: low still shows, good becomes fair.
    #[test]
    fn measuring_blocks_only_good() {
        let all = members(1..=10);
        let young = |relays: &[(u8, bool, u16)]| compute(&presence(relays, DAY_MS - 1), &all, key(99));
        let six: Vec<_> = (1..=6u8).map(|n| (n, true, 144)).collect();
        assert_eq!(young(&six), RelayHealth { count_bucket: Some(CountBucket(6)), colour: RelayColour::Fair, measuring: true });
        assert_eq!(young(&[(1, true, 144)]).colour, RelayColour::Low);
    }

    /// Only this server's current members count, never me, and an offer
    /// that isn't current doesn't either.
    #[test]
    fn only_current_offers_of_other_members_count() {
        let me = key(1);
        let ours = members([1, 2, 3, 4]);
        let p = presence(&[(1, true, 144), (2, true, 144), (3, false, 144), (4, true, 10), (50, true, 144)], DAY_MS);
        let h = compute(&p, &ours, me);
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
