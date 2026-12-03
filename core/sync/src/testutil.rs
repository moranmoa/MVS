//! Records for tests, signed with fixed-seed test keys (not secret, never
//! used outside tests).

use records::{
    ChannelId, Draft, Kind, PublicKey, Record, RecordId, Scope, ServerId, SigningKey, GENESIS_NONCE_LEN,
};

const NONCE: [u8; GENESIS_NONCE_LEN] = [7; GENESIS_NONCE_LEN];

/// Fixed-seed test key number `n`. Key 0 owns the test server.
pub fn test_key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n.wrapping_add(1); 32])
}

pub fn public(key: &SigningKey) -> PublicKey {
    PublicKey::from_bytes(key.verifying_key().to_bytes())
}

pub fn server() -> ServerId {
    ServerId::derive(&public(&test_key(0)), &NONCE)
}

pub fn channel() -> ChannelId {
    ChannelId::from_bytes([3; 32])
}

fn sign(scope: Scope, seq: u64, deps: &[RecordId], auth_deps: &[RecordId], kind: Kind, body: Vec<u8>, key: u8) -> Record {
    Draft { server: server(), scope, seq, deps: deps.to_vec(), auth_deps: auth_deps.to_vec(), ts: 0, kind, body }
        .sign(&test_key(key))
        .expect("test record is valid")
}

pub fn genesis() -> Record {
    sign(Scope::Control, 0, &[], &[], Kind::Genesis, [&NONCE[..], b"test server"].concat(), 0)
}

/// The genesis of test key `key`'s own server, named `name`.
pub fn genesis_of(key: u8, name: &[u8]) -> Record {
    let server = ServerId::derive(&public(&test_key(key)), &NONCE);
    let body = [&NONCE[..], name].concat();
    Draft { server, scope: Scope::Control, seq: 0, deps: vec![], auth_deps: vec![], ts: 0, kind: Kind::Genesis, body }
        .sign(&test_key(key))
        .expect("test record is valid")
}

/// A control-log post by the owner whose body is `body`.
pub fn post_saying(seq: u64, deps: &[RecordId], body: &[u8]) -> Record {
    sign(Scope::Control, seq, deps, &[], Kind::Post, body.to_vec(), 0)
}

/// A control-log post by the owner.
pub fn post(seq: u64, deps: &[RecordId]) -> Record {
    sign(Scope::Control, seq, deps, &[], Kind::Post, seq.to_le_bytes().to_vec(), 0)
}

/// A channel message by test key 1, with `size` extra body bytes.
pub fn message(seq: u64, deps: &[RecordId], size: usize) -> Record {
    message_with_auth(seq, deps, &[], size)
}

pub fn message_with_auth(seq: u64, deps: &[RecordId], auth_deps: &[RecordId], size: usize) -> Record {
    let body = [seq.to_le_bytes().to_vec(), vec![0; size]].concat();
    sign(Scope::Channel(channel()), seq, deps, auth_deps, Kind::Message, body, 1)
}

/// A first message by test key 1 in `channel` of the test server.
pub fn message_in(channel: ChannelId) -> Record {
    sign(Scope::Channel(channel), 0, &[], &[], Kind::Message, vec![0], 1)
}

/// `n` messages, each on top of the previous one.
pub fn message_chain(n: usize, size: usize) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for i in 0..n {
        let deps: Vec<RecordId> = out.last().map(|r| vec![r.id()]).unwrap_or_default();
        out.push(message(i as u64, &deps, size));
    }
    out
}

/// A control-log record of any kind by test key `key`.
pub fn control_by(kind: Kind, seq: u64, deps: &[RecordId], key: u8) -> Record {
    sign(Scope::Control, seq, deps, &[], kind, vec![key, seq as u8], key)
}

/// A control record by the owner naming test key `target` (body: the
/// target's public key, then a role byte), e.g. a `Grant` or a `Kick`.
pub fn naming(kind: Kind, seq: u64, deps: &[RecordId], target: u8) -> Record {
    let body = [public(&test_key(target)).as_bytes().to_vec(), vec![1]].concat();
    sign(Scope::Control, seq, deps, &[], kind, body, 0)
}

/// A delete of `target` by test key 1 (the author of `message`).
pub fn delete(seq: u64, target: &Record) -> Record {
    sign(Scope::Channel(channel()), seq, &[target.id()], &[], Kind::MessageDelete, target.id().as_bytes().to_vec(), 1)
}

/// A stub gate like authority's rule, simplified: a stub counts once a held
/// `MessageDelete` names it; until then it is pending.
pub struct DeletedOnly;

impl crate::StubGate for DeletedOnly {
    fn check(&self, stub: &records::Stub, channel: &crate::ChannelLog<'_>) -> crate::StubVerdict {
        let replaced = channel.children(&stub.id()).unwrap_or_default().iter().any(|child| match child {
            crate::Held::Full(r) => r.kind() == Kind::MessageDelete && r.body() == stub.id().as_bytes(),
            crate::Held::Stub(_) => false,
        });
        if replaced { crate::StubVerdict::Accept } else { crate::StubVerdict::Pending }
    }
}

/// T17 marker: a record of kind `code` (one this build doesn't know) by
/// test key `key` in `scope` of the test server, as a newer version would
/// write it: the envelope, signed over the context, the envelope, the body's
/// length and its hash. `forge` flips a signature bit.
pub fn newer_record(key: u8, scope: Scope, code: u16, forge: bool) -> Vec<u8> {
    let key = test_key(key);
    let body = b"from the future";
    let mut envelope = vec![records::VERSION];
    envelope.extend_from_slice(server().as_bytes());
    match scope {
        Scope::Control => envelope.push(0),
        Scope::Channel(channel) => {
            envelope.push(1);
            envelope.extend_from_slice(channel.as_bytes());
        }
    }
    envelope.extend_from_slice(&key.verifying_key().to_bytes());
    envelope.extend_from_slice(&9u64.to_le_bytes()); // seq
    envelope.extend_from_slice(&0u16.to_le_bytes()); // no deps
    envelope.extend_from_slice(&0u16.to_le_bytes()); // no auth deps
    envelope.extend_from_slice(&1_700_000_000_000u64.to_le_bytes()); // ts
    envelope.extend_from_slice(&code.to_le_bytes());
    let mut message = b"mvs/record/v2\0".to_vec();
    message.extend_from_slice(&envelope);
    message.extend_from_slice(&(body.len() as u32).to_le_bytes());
    message.extend_from_slice(&records::body_hash(body));
    let mut sig = ed25519_dalek::Signer::sign(&key, &message).to_bytes();
    if forge {
        sig[0] ^= 1;
    }
    let mut out = envelope;
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(&sig);
    out
}
