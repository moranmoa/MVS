#![cfg(feature = "test-hooks")]
//! T17 marker on the real network (QA on the update-needed fix; TL+SL
//! conditions): the same detector as `unknown_record.rs`, but over two real
//! `SyncNetwork` nodes on loopback, not the in-memory network. A current
//! member's record of an unknown kind, pushed or only served on pull, flags
//! the server `updateNeeded` once; a stranger's or a forged one never does.
//! No relay is needed: the member's node dials the owner's directly.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::syncnet::SyncNetwork;
use api::*;
use identity::MemoryStore;
use records::{body_hash, RecordId, Scope, ServerId, SigningKey};

/// A relay address nothing listens on: these nodes reach each other directly.
const NO_RELAY: &str = "/ip4/127.0.0.1/tcp/9/p2p/12D3KooWBVzkbuxE3TA4LU7zEeMBM87G4Ns1KQoPdAc4MR8R3GTc";

/// A kind code no version uses yet.
const NEWER: u16 = 0x7fff;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mvs-unknown-net-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A record of kind `code` in `server`'s control log as a newer version
/// would write it (as in `unknown_record.rs`); `forge` breaks the signature.
fn newer_record(key: &SigningKey, server: ServerId, code: u16, forge: bool) -> Vec<u8> {
    let body = b"from the future";
    let mut envelope = vec![records::VERSION];
    envelope.extend_from_slice(server.as_bytes());
    envelope.push(0); // control scope
    envelope.extend_from_slice(&key.verifying_key().to_bytes());
    envelope.extend_from_slice(&9u64.to_le_bytes()); // seq
    envelope.extend_from_slice(&0u16.to_le_bytes()); // no deps
    envelope.extend_from_slice(&0u16.to_le_bytes()); // no auth deps
    envelope.extend_from_slice(&1_700_000_000_000u64.to_le_bytes()); // ts
    envelope.extend_from_slice(&code.to_le_bytes());
    let mut message = b"mvs/record/v2\0".to_vec();
    message.extend_from_slice(&envelope);
    message.extend_from_slice(&(body.len() as u32).to_le_bytes());
    message.extend_from_slice(&body_hash(body));
    let mut sig = ed25519_dalek::Signer::sign(key, &message).to_bytes();
    if forge {
        sig[0] ^= 1;
    }
    let mut out = envelope;
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(&sig);
    out
}

fn link_parts(server: &ServerSummary) -> (ServerId, RecordId, [u8; 32]) {
    let parts: Vec<&str> = server.invite_link.trim_start_matches("mvs://join/").split('/').collect();
    let bytes = |s: &str| -> [u8; 32] { hex::decode(s).unwrap().try_into().unwrap() };
    (ServerId::from_bytes(bytes(parts[0])), RecordId::from_bytes(bytes(parts[1])), bytes(parts[2]))
}

fn flagged(core: &Core, server: &ServerSummary) -> bool {
    core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap().update_needed
}

fn update_events(events: &CollectingSink, server: &ServerSummary) -> usize {
    events
        .take()
        .into_iter()
        .filter(|e| matches!(e, Event::ServerUpdated(s) if s.id == server.id && s.update_needed))
        .count()
}

/// Runs the owner's sync rounds until `done`, or fails after `secs`.
fn rounds_until(core: &Core, what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        core.sync_now().unwrap();
        if done() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
fn a_members_unknown_kind_flags_the_server_over_real_sync_by_push_and_by_pull() {
    // The owner: a real core over a real sync node.
    let owner_dir = temp_dir("owner");
    let owner_net =
        Arc::new(SyncNetwork::start(vec![NO_RELAY.parse().unwrap()], &owner_dir, Arc::new(MemberGate::new())).unwrap());
    let events = Arc::new(CollectingSink::new());
    let core = Core::open(
        Config { db_path: Some(owner_dir.join("core.db")), app_version: "test".into() },
        Ports {
            secrets: Arc::new(MemoryStore::new()),
            network: owner_net.clone(),
            events: events.clone(),
            clock: Arc::new(SystemClock),
            cipher: Arc::new(PendingGroupKeys),
        },
    )
    .unwrap();
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = core.create_identity(input).unwrap();
    let positions = core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    core.update_profile(profile).unwrap();
    let pushed = core.create_server("Pushed", AgeRestriction::None).unwrap();
    let pulled = core.create_server("Pulled", AgeRestriction::None).unwrap();
    core.sync_now().unwrap();

    // A member on a newer version: a bare sync node that dials the owner's.
    let member_dir = temp_dir("member");
    let member_net = SyncNetwork::start_with_bootstrap(
        vec![NO_RELAY.parse().unwrap()],
        vec![owner_net.test_direct_addr()],
        false,
        &member_dir,
        Arc::new(MemberGate::new()),
    )
    .unwrap();
    let member = SigningKey::from_bytes(&[71; 32]);
    let stranger = SigningKey::from_bytes(&[72; 32]);
    member_net.unlock(&member);
    for server in [&pushed, &pulled] {
        let (id, invite, secret) = link_parts(server);
        member_net.open_server(id, &secret, &BTreeSet::new());
        let deadline = Instant::now() + Duration::from_secs(30);
        let control = loop {
            let control: Vec<RecordId> =
                member_net.fetch(id).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
            if !control.is_empty() {
                break control;
            }
            assert!(Instant::now() < deadline, "the member never got the control log");
            std::thread::sleep(Duration::from_millis(200));
        };
        let mut deps: BTreeSet<RecordId> = control.into_iter().collect();
        deps.insert(invite);
        let join = authority::sign_control(&member, id, 1, deps.into_iter().collect(), 1, &authority::Action::Join { invite })
            .unwrap();
        member_net.publish(&join);
        rounds_until(&core, "the member's join", 30, || owner_net.fetch(id).iter().any(|r| r.id() == join.id()));
    }
    core.sync_now().unwrap();
    events.take();

    // A forged record and a stranger's, pushed and served: never a flag.
    let (pushed_id, _, _) = link_parts(&pushed);
    member_net.test_raw(pushed_id, newer_record(&member, pushed_id, NEWER, true), true);
    member_net.test_raw(pushed_id, newer_record(&stranger, pushed_id, NEWER, false), true);
    let quiet_until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < quiet_until {
        core.sync_now().unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(!flagged(&core, &pushed), "a forged or stranger's record flagged the server");
    assert_eq!(update_events(&events, &pushed), 0);

    // The member's, pushed: flagged, with one `server.updated`.
    member_net.test_raw(pushed_id, newer_record(&member, pushed_id, NEWER, false), true);
    rounds_until(&core, "the pushed record's flag", 30, || flagged(&core, &pushed));
    // Pull answers keep carrying it: still one event.
    let settle = Instant::now() + Duration::from_secs(12);
    while Instant::now() < settle {
        core.sync_now().unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(update_events(&events, &pushed), 1, "one server.updated for the flag");
    assert!(!flagged(&core, &pulled), "only that server");

    // The member's, only served on pull (never pushed): flagged too.
    let (pulled_id, _, _) = link_parts(&pulled);
    member_net.test_raw(pulled_id, newer_record(&member, pulled_id, NEWER, false), false);
    rounds_until(&core, "the pulled record's flag", 30, || flagged(&core, &pulled));
    drop(core);
    let _ = std::fs::remove_dir_all(&owner_dir);
    let _ = std::fs::remove_dir_all(&member_dir);
}
