//! Relay health (#663, 0.7): how present each member's relay offer was over
//! this computer's last 24 h, in 10-minute buckets, for the staff chip's
//! "≥95% uptime" rule. The core reads it through `Network::relay_presence`
//! (#667) and sets what is collected with `set_relay_presence_scope`.
//!
//! SL conditions (#667, this PR):
//! - Scope (1, a): bits are kept only for member identities in the scope the
//!   core sets: the members of servers where this user is owner or admin.
//!   Until the core first sets it, nothing is collected. An empty scope
//!   collects nothing and drops everything; anyone who leaves the scope is
//!   dropped at once (c). A scope never set yet doesn't purge what an
//!   earlier run kept (TL): only an explicit scope, sign-out or purge does.
//! - Bits only (2): one bit per member per 10-minute bucket, a rolling
//!   144-bucket (24 h) window; no addresses, ports, peer IDs or times
//!   beyond the bucket index. Kept on this device only (a file in the
//!   node's data directory), never synced, backed up, logged or put in
//!   diagnostics.
//! - Deleted (3): leaving a server shrinks the scope; sign-out and purge
//!   call [`RelayUptime::clear`] (memory and file).
//! - Passive (4, RR3): a bucket is marked only when a verified member's
//!   pull answer, which this node receives anyway, carries a relay offer.
//!   Offers are R1-gated (a member offers only once a member's dial-back
//!   proved it publicly reachable), so a member behind CGNAT never counts.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use records::PublicKey;

/// One bucket's length.
pub const BUCKET_SECS: u64 = 600;
/// The window: 24 h.
pub const BUCKETS: u64 = 144;
/// "Its offer is current": seen in this bucket or the one before.
const CURRENT: u64 = 2;

/// A rolling window: bit k is bucket `last - k`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Window {
    last: u64,
    bits: [u64; 3],
}

impl Window {
    fn advance(&mut self, to: u64) {
        if to <= self.last {
            return;
        }
        let d = to - self.last;
        self.last = to;
        if d >= BUCKETS {
            self.bits = [0; 3];
            return;
        }
        // Shift the 192-bit value left by d (< 144), keeping 144 bits.
        let d = d as u32;
        let (words, bits) = ((d / 64) as usize, d % 64);
        let old = self.bits;
        let mut new = [0u64; 3];
        for i in words..3 {
            let mut v = old[i - words] << bits;
            if bits > 0 && i > words {
                v |= old[i - words - 1] >> (64 - bits);
            }
            new[i] = v;
        }
        new[2] &= (1u64 << (BUCKETS - 128)) - 1;
        self.bits = new;
    }

    fn mark(&mut self, bucket: u64) {
        self.advance(bucket);
        let k = self.last - bucket;
        if k < BUCKETS {
            self.bits[(k / 64) as usize] |= 1 << (k % 64);
        }
    }

    /// Buckets marked among the `span` newest as of `now`.
    fn count(&self, now: u64, span: u64) -> u64 {
        let skip = now.saturating_sub(self.last);
        (0..BUCKETS)
            .filter(|k| k + skip < span.min(BUCKETS) && self.bits[(*k / 64) as usize] & (1 << (*k % 64)) != 0)
            .count() as u64
    }
}

/// One member relay, as the core reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayStat {
    /// The member identity bound to the offering peer.
    pub member: PublicKey,
    /// Its offer was seen in the current or previous bucket.
    pub current: bool,
    /// Of the last 144 buckets, those in which its offer was seen.
    pub buckets_present: u16,
}

/// What `Node::relay_presence` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayPresence {
    /// Every member in scope with an offer seen in the last 24 h.
    pub relays: Vec<RelayStat>,
    /// How much of the last 24 h this computer's data covers (ms, at most
    /// 24 h; kept across restarts). Under 24 h is "measuring".
    pub covered_ms: u64,
}

#[derive(Default)]
pub(crate) struct RelayUptime {
    /// `None` until the core first sets it: nothing collected, nothing
    /// purged.
    scope: Option<BTreeSet<PublicKey>>,
    /// The first bucket collected (coverage), kept across restarts.
    since: Option<u64>,
    rows: HashMap<PublicKey, Window>,
    file: Option<PathBuf>,
    dirty: bool,
}

pub(crate) fn bucket_of(unix_secs: u64) -> u64 {
    unix_secs / BUCKET_SECS
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

impl RelayUptime {
    /// Loads what an earlier run kept (a restart doesn't restart
    /// measuring). A missing or damaged file is simply empty.
    pub(crate) fn keep_in(&mut self, file: PathBuf) {
        if let Ok(text) = std::fs::read_to_string(&file) {
            for line in text.lines() {
                let num = |s: &str| s.parse::<u64>().ok();
                match line.split(' ').collect::<Vec<_>>().as_slice() {
                    ["since", since] => self.since = num(since),
                    ["row", member, last, a, b, c] => {
                        if let (Some(m), Some(last), Some(a), Some(b), Some(c)) =
                            (unhex(member), num(last), num(a), num(b), num(c))
                        {
                            self.rows.insert(PublicKey::from_bytes(m), Window { last, bits: [a, b, c] });
                        }
                    }
                    _ => {}
                }
            }
        }
        self.file = Some(file);
    }

    /// The core's scope (#667). Anyone outside it is dropped at once; an
    /// empty scope drops everything, coverage included.
    pub(crate) fn set_scope(&mut self, scope: BTreeSet<PublicKey>, bucket: u64) {
        let before = self.rows.len();
        self.rows.retain(|member, _| scope.contains(member));
        self.dirty |= self.rows.len() != before;
        if scope.is_empty() {
            self.dirty |= self.since.take().is_some();
        } else if self.since.is_none() {
            self.since = Some(bucket);
            self.dirty = true;
        }
        self.scope = Some(scope);
    }

    /// Everything gone (sign-out, purge): memory and file. Nothing is
    /// collected again until the core sets a scope.
    pub(crate) fn clear(&mut self) {
        self.scope = None;
        self.since = None;
        self.rows.clear();
        self.dirty = false;
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }

    /// A verified member answer that carried a relay offer.
    pub(crate) fn offered(&mut self, member: PublicKey, bucket: u64) {
        if !self.scope.as_ref().is_some_and(|s| s.contains(&member)) {
            return;
        }
        let row = self.rows.entry(member).or_default();
        let before = *row;
        row.mark(bucket);
        self.dirty |= *row != before;
    }

    /// `None` until the core sets a scope (and after sign-out).
    pub(crate) fn presence(&self, now: u64) -> Option<RelayPresence> {
        let scope = self.scope.as_ref()?;
        let covered = self.since.map_or(0, |since| (now.saturating_sub(since) + 1).min(BUCKETS));
        let mut relays: Vec<RelayStat> = self
            .rows
            .iter()
            .filter(|(member, _)| scope.contains(*member))
            .map(|(member, row)| RelayStat {
                member: *member,
                current: row.count(now, CURRENT) > 0,
                buckets_present: row.count(now, BUCKETS) as u16,
            })
            .filter(|stat| stat.buckets_present > 0)
            .collect();
        relays.sort_by_key(|stat| stat.member);
        Some(RelayPresence { relays, covered_ms: covered * BUCKET_SECS * 1000 })
    }

    /// Writes the file if anything changed (in practice at most once per
    /// bucket per member). Rows that slid out of the window are dropped.
    pub(crate) fn flush(&mut self, now: u64) {
        let before = self.rows.len();
        self.rows.retain(|_, row| now.saturating_sub(row.last) < BUCKETS);
        self.dirty |= self.rows.len() != before;
        if !self.dirty {
            return;
        }
        let Some(file) = &self.file else { return };
        let mut text = String::new();
        if let Some(since) = self.since {
            text.push_str(&format!("since {since}\n"));
        }
        for (member, row) in &self.rows {
            let [a, b, c] = row.bits;
            text.push_str(&format!("row {} {} {a} {b} {c}\n", hex(member.as_bytes()), row.last));
        }
        let tmp = file.with_extension("tmp");
        if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, file)).is_ok() {
            self.dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(n: u8) -> PublicKey {
        PublicKey::from_bytes([n; 32])
    }
    fn scope(ns: &[u8]) -> BTreeSet<PublicKey> {
        ns.iter().map(|n| m(*n)).collect()
    }
    fn stat(p: &RelayPresence, n: u8) -> Option<(bool, u16)> {
        p.relays.iter().find(|s| s.member == m(n)).map(|s| (s.current, s.buckets_present))
    }
    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sync-uptime-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("relay-uptime")
    }

    #[test]
    fn the_window_slides_and_counts() {
        let mut w = Window::default();
        for b in 1000..1144 {
            w.mark(b);
        }
        assert_eq!(w.count(1143, 144), 144);
        w.advance(1143 + 70);
        assert_eq!(w.count(1213, 144), 74, "70 buckets slid out");
        assert_eq!(w.count(1213, 2), 0);
        w.mark(1213);
        assert_eq!(w.count(1213, 2), 1);
        w.advance(1213 + 144);
        assert_eq!(w.bits, [0; 3]);
        // Every shift width keeps the right bits.
        for d in 1..150u64 {
            let mut w = Window::default();
            w.mark(500);
            w.mark(499);
            w.advance(500 + d);
            let want = u64::from(d < 144) + u64::from(d + 1 < 144);
            assert_eq!(w.count(500 + d, 144), want, "shift by {d}");
        }
    }

    #[test]
    fn nothing_is_collected_until_the_scope_is_set_and_only_within_it() {
        let mut u = RelayUptime::default();
        u.offered(m(1), 10);
        assert_eq!(u.presence(10), None, "collected before the core set a scope");
        assert!(u.rows.is_empty());
        u.set_scope(scope(&[1, 2]), 10);
        u.offered(m(1), 10);
        u.offered(m(3), 10); // not a member of a staff server
        let p = u.presence(10).unwrap();
        assert_eq!(stat(&p, 1), Some((true, 1)));
        assert_eq!(stat(&p, 3), None);
        assert_eq!(p.covered_ms, 600_000);
        // Two buckets later: no longer current, still counted.
        assert_eq!(stat(&u.presence(12).unwrap(), 1), Some((false, 1)));
    }

    #[test]
    fn leaving_the_scope_drops_at_once_and_an_empty_scope_drops_everything() {
        let mut u = RelayUptime::default();
        u.set_scope(scope(&[1, 2]), 0);
        u.offered(m(1), 0);
        u.offered(m(2), 0);
        // m(2) left (kicked, or I left their server, or lost staff there).
        u.set_scope(scope(&[1]), 1);
        assert!(!u.rows.contains_key(&m(2)));
        u.set_scope(scope(&[1, 2]), 1);
        assert_eq!(stat(&u.presence(1).unwrap(), 2), None, "came back with old bits");
        // Staff nowhere: nothing at all.
        u.set_scope(BTreeSet::new(), 2);
        assert!(u.rows.is_empty());
        assert_eq!(u.presence(2), Some(RelayPresence::default()));
    }

    #[test]
    fn a_full_day_counts_and_coverage_caps_at_24_h() {
        let mut u = RelayUptime::default();
        u.set_scope(scope(&[1, 2]), 0);
        for b in 0..300 {
            u.offered(m(1), b);
            if b % 10 != 0 {
                u.offered(m(2), b);
            }
        }
        let p = u.presence(299).unwrap();
        assert_eq!(stat(&p, 1), Some((true, 144)));
        assert_eq!(stat(&p, 2), Some((true, 130)), "14 of the last 144 missed");
        assert_eq!(p.covered_ms, 24 * 3600 * 1000);
    }

    #[test]
    fn kept_across_a_restart_and_an_unset_scope_never_purges() {
        let file = temp_file("restart");
        let mut u = RelayUptime::default();
        u.keep_in(file.clone());
        u.set_scope(scope(&[1]), 100);
        u.offered(m(1), 100);
        u.offered(m(1), 101);
        u.flush(101);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains('.') && !text.contains(':') && !text.contains('/'), "no addresses: {text}");

        // A restart: until the core sets the scope, nothing is read out,
        // collected or purged (TL).
        let mut again = RelayUptime::default();
        again.keep_in(file.clone());
        assert_eq!(again.presence(101), None);
        again.offered(m(1), 101);
        again.flush(101);
        assert!(std::fs::read_to_string(&file).unwrap().contains(&hex(m(1).as_bytes())), "purged without a scope");
        // The core's first tick: coverage continues from the first run.
        again.set_scope(scope(&[1]), 102);
        let p = again.presence(102).unwrap();
        assert_eq!(stat(&p, 1), Some((true, 2)), "seen in the previous bucket: current");
        assert_eq!(p.covered_ms, 3 * 600_000);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn sign_out_deletes_the_log() {
        let file = temp_file("signout");
        let mut u = RelayUptime::default();
        u.keep_in(file.clone());
        u.set_scope(scope(&[1]), 5);
        u.offered(m(1), 5);
        u.flush(5);
        assert!(file.exists());
        u.clear();
        assert!(!file.exists(), "the log outlived sign-out");
        assert_eq!(u.presence(5), None);
        u.offered(m(1), 5);
        assert!(u.rows.is_empty(), "collected after sign-out without a new scope");
        let mut again = RelayUptime::default();
        again.keep_in(file.clone());
        again.set_scope(scope(&[1]), 6);
        assert_eq!(again.presence(6).unwrap().relays, vec![], "a signed-out log came back");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
