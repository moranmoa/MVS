//! Signed public-relay list (Q8): what our relays will serve on
//! `/mvs/relays/1`, so a client can learn relays beyond its bootstrap.
//!
//! Signed offline with the **relay-list key**: its own key, not the update
//! root. Only its public half ships in the build (pinned), so a hostile
//! bootstrap or relay cannot inject relays, and a leaked relay-list key cannot
//! sign updates (nor an update key a relay list). The signing context
//! (`mvs/relay-list/v1`) differs from the manifest's and the flags', so a
//! signature never crosses between them either.
//!
//! Same envelope and key format as the update chain (hex Ed25519 from
//! `updater keygen`), see `docs/security/relay-list-key.md`.
//!
//! ```json
//! { "signed": "{\"v\":1,\"issuedAt\":1800000000,\"expiresAt\":1802592000,
//!               \"relays\":[{\"peer\":\"12D3KooW…\",\"addrs\":[\"/dns4/relay.example.org/tcp/4001\"]}]}",
//!   "signatures": [ { "key": "<hex>", "sig": "<hex>" } ] }
//! ```
//!
//! The body refuses unknown fields: a field added later needs `v: 2` and a
//! security review, because a relay list can only *add* places a client
//! connects to. Unlike the flags file it expires, so a stale list (a relay
//! that has moved or been handed to someone else) stops being trusted.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::manifest::{add_signature, valid_signers, SignatureEntry};
use crate::{Error, SigningKey, TrustRoot, VerifyingKey, MAX_CLOCK_SKEW_SECS};

/// Signing context: never the manifest's, the root's or the flags'.
pub const RELAYS_SIGNING_CONTEXT: &[u8] = b"mvs/relay-list/v1\0";
/// The only relay-list format this code understands.
pub const RELAYS_FORMAT: u32 = 1;
/// Anything bigger is refused before parsing.
pub const MAX_RELAYS_BYTES: usize = 32 * 1024;
/// Entries in one list. Clients still use at most 4 relays at a time.
pub const MAX_RELAYS: usize = 32;
/// Addresses per relay.
pub const MAX_ADDRS: usize = 8;
const MAX_ADDR_LEN: usize = 256;
const MAX_PEER_LEN: usize = 128;
/// The longest a list may be valid: the owner re-signs at least this often,
/// and a list that leaked stale stops working by itself.
pub const MAX_RELAYS_VALIDITY_SECS: u64 = 90 * 86_400;

/// The relay-list public keys this build trusts (`trust/relay-list-keys.json`):
/// the owner's current key, plus the next one during a rotation. Empty until
/// the owner pastes the key from `new-relay-list-key.ps1`; while it is empty,
/// no list verifies.
pub const PINNED_RELAY_LIST_KEYS_JSON: &str = include_str!("../trust/relay-list-keys.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinnedKeysFile {
    keys: Vec<String>,
}

/// [`PINNED_RELAY_LIST_KEYS_JSON`], parsed. Its validity is a test, so this
/// cannot fail in a built release.
pub fn pinned_relay_list_keys() -> Vec<VerifyingKey> {
    parse_pinned_keys(PINNED_RELAY_LIST_KEYS_JSON).expect("trust/relay-list-keys.json is valid (tested)")
}

fn parse_pinned_keys(json: &str) -> Result<Vec<VerifyingKey>, Error> {
    let file: PinnedKeysFile = serde_json::from_str(json).map_err(|e| Error::InvalidTrustRoot(e.to_string()))?;
    let keys = file
        .keys
        .iter()
        .map(|h| crate::parse_public_key(h).ok_or_else(|| Error::InvalidTrustRoot(format!("bad key {h:?}"))))
        .collect::<Result<Vec<_>, _>>()?;
    if keys.len() > 2 {
        return Err(Error::InvalidTrustRoot("at most 2 relay-list keys (current and next)".into()));
    }
    if !keys.is_empty() {
        // Same checks as any trust root: distinct, not weak.
        TrustRoot::new(keys.clone(), 1)?;
    }
    Ok(keys)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayEntry {
    /// The relay's libp2p peer ID (base58), so a client can tell it is
    /// talking to the relay the owner listed.
    pub peer: String,
    /// Multiaddrs without the `/p2p/<peer>` suffix (the client adds it).
    pub addrs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RelayListBody {
    pub v: u32,
    /// Unix seconds. Newer lists replace older ones.
    pub issued_at: u64,
    /// Unix seconds; the list is refused from then on.
    pub expires_at: u64,
    pub relays: Vec<RelayEntry>,
}

impl RelayListBody {
    /// The rules for any list we sign or accept.
    pub fn check(&self) -> Result<(), Error> {
        let bad = |why: String| Err(Error::Malformed(why));
        if self.v != RELAYS_FORMAT {
            return bad(format!("unsupported relay-list format {}", self.v));
        }
        if self.expires_at <= self.issued_at {
            return bad("expiresAt must be after issuedAt".into());
        }
        if self.expires_at - self.issued_at > MAX_RELAYS_VALIDITY_SECS {
            return bad(format!("valid for more than {} days", MAX_RELAYS_VALIDITY_SECS / 86_400));
        }
        if self.relays.is_empty() || self.relays.len() > MAX_RELAYS {
            return bad(format!("needs 1 to {MAX_RELAYS} relays"));
        }
        let mut peers = BTreeSet::new();
        for r in &self.relays {
            let base58 = |c: char| c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l');
            if r.peer.is_empty() || r.peer.len() > MAX_PEER_LEN || !r.peer.chars().all(base58) {
                return bad(format!("bad peer id {:?}", r.peer));
            }
            if !peers.insert(r.peer.as_str()) {
                return bad(format!("relay {} listed twice", r.peer));
            }
            if r.addrs.is_empty() || r.addrs.len() > MAX_ADDRS {
                return bad(format!("relay {} needs 1 to {MAX_ADDRS} addresses", r.peer));
            }
            for a in &r.addrs {
                let printable = a.chars().all(|c| c.is_ascii_graphic());
                if !a.starts_with('/') || a.len() > MAX_ADDR_LEN || !printable || a.contains("/p2p/") {
                    return bad(format!("bad address {a:?} for relay {}: a multiaddr without /p2p/", r.peer));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedRelayList {
    pub signed: String,
    pub signatures: Vec<SignatureEntry>,
}

/// A list whose signature, format and dates were checked. Only
/// [`SignedRelayList::verify`] makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRelayList {
    body: RelayListBody,
}

impl VerifiedRelayList {
    pub fn issued_at(&self) -> u64 {
        self.body.issued_at
    }
    pub fn expires_at(&self) -> u64 {
        self.body.expires_at
    }
    pub fn relays(&self) -> &[RelayEntry] {
        &self.body.relays
    }
}

impl SignedRelayList {
    pub fn new(body: &RelayListBody) -> Result<Self, Error> {
        body.check()?;
        let signed = serde_json::to_string(body).map_err(|e| Error::Malformed(e.to_string()))?;
        Ok(SignedRelayList { signed, signatures: Vec::new() })
    }

    pub fn sign(&mut self, key: &SigningKey) {
        add_signature(RELAYS_SIGNING_CONTEXT, &self.signed, &mut self.signatures, key);
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_RELAYS_BYTES {
            return Err(Error::Malformed(format!("relay list larger than {MAX_RELAYS_BYTES} bytes")));
        }
        serde_json::from_slice(bytes).map_err(|e| Error::Malformed(e.to_string()))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("relay list always serialises")
    }

    /// The body as signed, without checking anything. For showing a list
    /// before signing it; trust only [`SignedRelayList::verify`].
    pub fn unverified_body(&self) -> Result<RelayListBody, Error> {
        serde_json::from_str(&self.signed).map_err(|e| Error::Malformed(e.to_string()))
    }

    /// One valid signature by any of the `pinned` keys (the build ships the
    /// current key, and the next one during a rotation), then the body
    /// rules, then the dates: not issued more than `MAX_CLOCK_SKEW_SECS`
    /// ahead of `now`, and not expired.
    pub fn verify(&self, pinned: &[VerifyingKey], now: u64) -> Result<VerifiedRelayList, Error> {
        let keys = TrustRoot::new(pinned.to_vec(), 1)?;
        let valid = valid_signers(RELAYS_SIGNING_CONTEXT, &self.signed, &self.signatures, &keys)?;
        if valid < 1 {
            return Err(Error::InsufficientSignatures { valid, required: 1 });
        }
        let body = self.unverified_body()?;
        body.check()?;
        if body.issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS) {
            return Err(Error::IssuedInFuture { issued_at: body.issued_at, now });
        }
        if now >= body.expires_at {
            return Err(Error::Expired { expires_at: body.expires_at, now });
        }
        Ok(VerifiedRelayList { body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags::{FlagsBody, SignedFlags};
    use crate::manifest::tests::{body, key, signed_by, NOW};
    use crate::SignedManifest;

    const PEER: &str = "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";

    fn list(issued_at: u64, days: u64) -> RelayListBody {
        RelayListBody {
            v: 1,
            issued_at,
            expires_at: issued_at + days * 86_400,
            relays: vec![RelayEntry { peer: PEER.into(), addrs: vec!["/dns4/relay.example.org/tcp/4001".into()] }],
        }
    }

    fn signed(b: &RelayListBody, k: &SigningKey) -> SignedRelayList {
        let mut l = SignedRelayList::new(b).unwrap();
        l.sign(k);
        l
    }

    #[test]
    fn verifies_with_a_pinned_key_only() {
        let k = key();
        let l = signed(&list(NOW, 30), &k);
        let v = l.verify(&[k.verifying_key()], NOW).unwrap();
        assert_eq!(v.relays()[0].peer, PEER);
        // Round-trips through JSON.
        let back = SignedRelayList::from_json(l.to_json().as_bytes()).unwrap();
        assert!(back.verify(&[k.verifying_key()], NOW).is_ok());
        // Another key: refused, also when it is the only signature.
        let other = key();
        assert!(matches!(l.verify(&[other.verifying_key()], NOW), Err(Error::InsufficientSignatures { .. })));
        assert!(matches!(signed(&list(NOW, 30), &other).verify(&[k.verifying_key()], NOW), Err(Error::InsufficientSignatures { .. })));
    }

    #[test]
    fn rotation_accepts_either_pinned_key() {
        let (old, new) = (key(), key());
        let pinned = [old.verifying_key(), new.verifying_key()];
        assert!(signed(&list(NOW, 30), &old).verify(&pinned, NOW).is_ok());
        assert!(signed(&list(NOW, 30), &new).verify(&pinned, NOW).is_ok());
        // After the old key is dropped from the build, its lists stop working.
        assert!(signed(&list(NOW, 30), &old).verify(&[new.verifying_key()], NOW).is_err());
    }

    #[test]
    fn expired_or_future_lists_are_refused() {
        let k = key();
        let pinned = [k.verifying_key()];
        let l = signed(&list(NOW, 30), &k);
        let end = NOW + 30 * 86_400;
        assert!(l.verify(&pinned, end - 1).is_ok());
        assert!(matches!(l.verify(&pinned, end), Err(Error::Expired { .. })));
        let future = signed(&list(NOW + MAX_CLOCK_SKEW_SECS + 1, 30), &k);
        assert!(matches!(future.verify(&pinned, NOW), Err(Error::IssuedInFuture { .. })));
    }

    #[test]
    fn signatures_do_not_cross_with_manifest_or_flags() {
        let k = key();
        let pinned = [k.verifying_key()];
        let root = TrustRoot::single(k.verifying_key()).unwrap();
        // A relay-list signature presented as a manifest or as flags...
        let l = signed(&list(NOW, 30), &k);
        let as_manifest = SignedManifest { signed: l.signed.clone(), signatures: l.signatures.clone() };
        assert!(as_manifest.verify(&root, NOW).is_err());
        let as_flags = SignedFlags { signed: l.signed.clone(), signatures: l.signatures.clone() };
        assert!(as_flags.verify(&root, NOW).is_err());
        // ...and theirs presented as a relay list.
        let m = signed_by(&body("1.0.0"), &[&k]);
        let m_as_list = SignedRelayList { signed: m.signed.clone(), signatures: m.signatures.clone() };
        assert!(m_as_list.verify(&pinned, NOW).is_err());
        let mut f = SignedFlags::new(&FlagsBody { v: 1, issued_at: NOW, member_relay_off: true }).unwrap();
        f.sign(&k);
        let f_as_list = SignedRelayList { signed: f.signed.clone(), signatures: f.signatures.clone() };
        assert!(f_as_list.verify(&pinned, NOW).is_err());
        // The list's own body under the manifest context: still not a list.
        let mut sigs = Vec::new();
        add_signature(crate::SIGNING_CONTEXT, &l.signed, &mut sigs, &k);
        let wrong_context = SignedRelayList { signed: l.signed.clone(), signatures: sigs };
        assert!(matches!(wrong_context.verify(&pinned, NOW), Err(Error::InsufficientSignatures { .. })));
    }

    #[test]
    fn tampered_body_is_refused() {
        let k = key();
        let mut l = signed(&list(NOW, 30), &k);
        l.signed = l.signed.replace("relay.example.org", "evil.example.net");
        assert!(matches!(l.verify(&[k.verifying_key()], NOW), Err(Error::InsufficientSignatures { .. })));
    }

    #[test]
    fn body_rules() {
        let ok = list(NOW, 30);
        assert!(ok.check().is_ok());
        let with = |f: &dyn Fn(&mut RelayListBody)| {
            let mut b = ok.clone();
            f(&mut b);
            b.check()
        };
        assert!(with(&|b| b.v = 2).is_err(), "unknown format");
        assert!(with(&|b| b.expires_at = b.issued_at).is_err(), "no validity");
        assert!(with(&|b| b.expires_at = b.issued_at + MAX_RELAYS_VALIDITY_SECS + 1).is_err(), "too long");
        assert!(with(&|b| b.relays.clear()).is_err(), "empty");
        assert!(with(&|b| b.relays = vec![b.relays[0].clone(); MAX_RELAYS + 1]).is_err(), "too many");
        assert!(with(&|b| b.relays.push(b.relays[0].clone())).is_err(), "duplicate peer");
        assert!(with(&|b| b.relays[0].peer = "not a peer id".into()).is_err(), "peer charset");
        assert!(with(&|b| b.relays[0].peer = "0OIl".into()).is_err(), "not base58");
        assert!(with(&|b| b.relays[0].addrs.clear()).is_err(), "no address");
        assert!(with(&|b| b.relays[0].addrs = vec!["/ip4/192.0.2.1/tcp/1".into(); MAX_ADDRS + 1]).is_err(), "too many addrs");
        assert!(with(&|b| b.relays[0].addrs[0] = "relay.example.org:4001".into()).is_err(), "not a multiaddr");
        assert!(with(&|b| b.relays[0].addrs[0] = format!("/dns4/relay.example.org/tcp/4001/p2p/{PEER}")).is_err(), "/p2p/ suffix");
        assert!(with(&|b| b.relays[0].addrs[0] = "/dns4/a b/tcp/1".into()).is_err(), "whitespace");
        // Signing refuses a bad body too, so the owner never ships one.
        assert!(SignedRelayList::new(&RelayListBody { v: 1, ..list(NOW, 0) }).is_err());
    }

    #[test]
    fn pinned_keys_file_is_valid() {
        // Empty until the owner's key is pasted in; then one or two keys.
        let keys = pinned_relay_list_keys();
        assert!(keys.len() <= 2);
        if keys.is_empty() {
            let l = signed(&list(NOW, 30), &key());
            assert!(l.verify(&keys, NOW).is_err(), "no pinned key: nothing verifies");
        }
        let hex = |k: &SigningKey| hex::encode(k.verifying_key().to_bytes());
        let (a, b, c) = (key(), key(), key());
        assert_eq!(parse_pinned_keys(&format!(r#"{{"keys":["{}","{}"]}}"#, hex(&a), hex(&b))).unwrap().len(), 2);
        assert!(parse_pinned_keys(&format!(r#"{{"keys":["{}","{}","{}"]}}"#, hex(&a), hex(&b), hex(&c))).is_err());
        assert!(parse_pinned_keys(&format!(r#"{{"keys":["{}","{}"]}}"#, hex(&a), hex(&a))).is_err(), "duplicate");
        assert!(parse_pinned_keys(r#"{"keys":["nothex"]}"#).is_err());
        assert!(parse_pinned_keys(r#"{"keys":[],"extra":1}"#).is_err());
    }

    #[test]
    fn unknown_fields_and_oversize_are_refused() {
        let k = key();
        let pinned = [k.verifying_key()];
        let mut l = signed(&list(NOW, 30), &k);
        // A signed body with an extra field: refused (needs v: 2).
        l.signed = l.signed.replacen('{', "{\"extra\":true,", 1);
        l.signatures.clear();
        l.sign(&k);
        assert!(matches!(l.verify(&pinned, NOW), Err(Error::Malformed(_))));
        assert!(SignedRelayList::from_json(&vec![b' '; MAX_RELAYS_BYTES + 1]).is_err());
    }
}
