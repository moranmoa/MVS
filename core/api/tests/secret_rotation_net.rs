#![cfg(feature = "test-hooks")]
//! T17-W1 on the real network (TL B1 on #717): every other rotation test
//! runs on the in-memory network. Here four real cores over real
//! `SyncNetwork` nodes on loopback (the owner's node dialled directly, no
//! relay, as `unknown_record_net.rs`):
//! - the owner kicks Bob: the secret rotates, and Alice, online, moves to the
//!   new one and reads what the owner wrote after;
//! - Carol was offline for all of it: back with only the old secret, she
//!   catches up through its frozen prefix and reads it too;
//! - Bob's node, still holding the old secret, gets nothing written after
//!   the rotation.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::crypto::GroupKeysCipher;
use api::syncnet::SyncNetwork;
use api::*;
use identity::MemoryStore;
use libp2p::Multiaddr;
use records::{Kind, ServerId};

/// A relay address nothing listens on: these nodes reach each other directly.
const NO_RELAY: &str = "/ip4/127.0.0.1/tcp/9/p2p/12D3KooWBVzkbuxE3TA4LU7zEeMBM87G4Ns1KQoPdAc4MR8R3GTc";

/// BIP-39 test vectors: fixed identities.
const OWNER: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const ALICE: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";
const BOB: &str = "letter advice cage absurd amount doctor acoustic avoid letter advice cage above";
const CAROL: &str = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";

struct Peer {
    core: Core,
    net: Arc<SyncNetwork>,
    secrets: Arc<MemoryStore>,
    dir: PathBuf,
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mvs-rotation-net-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A core over its own sync node in `dir`, dialling `bootstrap` directly.
/// With `secrets` from an earlier run, the same identity, reopened.
fn open(dir: PathBuf, secrets: Arc<MemoryStore>, bootstrap: Vec<Multiaddr>) -> Peer {
    let net = Arc::new(
        SyncNetwork::start_with_bootstrap(
            vec![NO_RELAY.parse().unwrap()],
            bootstrap,
            false,
            &dir,
            Arc::new(MemberGate::new()),
        )
        .unwrap(),
    );
    let core = Core::open(
        Config { db_path: Some(dir.join("core.db")), app_version: "test".into() },
        Ports {
            secrets: secrets.clone(),
            network: net.clone(),
            events: Arc::new(CollectingSink::new()),
            clock: Arc::new(SystemClock),
            cipher: Arc::new(GroupKeysCipher::locked()),
        },
    )
    .unwrap();
    Peer { core, net, secrets, dir }
}

fn person(name: &str, words: &str, bootstrap: Vec<Multiaddr>) -> Peer {
    let peer = open(temp_dir(name), Arc::new(MemoryStore::new()), bootstrap);
    peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    peer.core.update_profile(profile).unwrap();
    peer
}

/// Runs everyone's sync rounds until `done`, or fails after 90 s.
fn rounds_until(peers: &[&Peer], what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        for peer in peers {
            let _ = peer.core.sync_now();
        }
        if done() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn link(peer: &Peer, server: &str) -> Option<String> {
    peer.core.list_servers().unwrap().into_iter().find(|s| s.id == server).map(|s| s.invite_link)
}

fn bodies(peer: &Peer, channel: &str) -> Vec<String> {
    peer.core
        .get_messages(channel, 0, 20)
        .map(|page| page.messages.into_iter().map(|m| m.body).collect())
        .unwrap_or_default()
}

/// The server and its sync secret, from an invite link.
fn link_secret(link: &str) -> (ServerId, [u8; 32]) {
    let parts: Vec<&str> = link.trim_start_matches("mvs://join/").split('/').collect();
    let bytes = |s: &str| -> [u8; 32] { hex::decode(s).unwrap().try_into().unwrap() };
    (ServerId::from_bytes(bytes(parts[0])), bytes(parts[2]))
}

#[test]
fn a_kick_rotates_over_real_sync_members_move_or_catch_up_and_the_kicked_gets_nothing_after() {
    let owner = person("owner", OWNER, Vec::new());
    let direct = vec![owner.net.test_direct_addr()];
    let alice = person("alice", ALICE, direct.clone());
    let bob = person("bob", BOB, direct.clone());
    let carol = person("carol", CAROL, direct.clone());

    let server = owner.core.create_server("Rotation", AgeRestriction::None).unwrap();
    let (server_id, old_secret) = link_secret(&server.invite_link);
    for peer in [&alice, &bob, &carol] {
        rounds_until(&[&owner], "a member's join", || {
            peer.core.join_server(&server.invite_link).unwrap();
            link(peer, &server.id).is_some()
        });
    }
    rounds_until(&[&owner, &alice, &bob, &carol], "the owner to see four members", || {
        owner.core.list_members(&server.id).unwrap().len() == 4
    });
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    owner.core.send_message(&channel, "before", None).unwrap();
    rounds_until(&[&owner, &alice, &bob, &carol], "everyone to read the first message", || {
        [&alice, &bob, &carol].iter().all(|p| bodies(p, &channel) == ["before"])
    });

    // Carol goes offline with only the old secret.
    let Peer { core, net, secrets: carol_secrets, dir: carol_dir } = carol;
    drop(core);
    drop(net);

    // The kick rotates; the owner writes under the new secret.
    let bob_id = bob.core.get_identity().unwrap().unwrap().id;
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    owner.core.sync_now().unwrap();
    let new_link = link(&owner, &server.id).unwrap();
    assert_ne!(new_link, server.invite_link, "the kick rotated the secret");
    let rotation = owner
        .net
        .fetch(server_id)
        .into_iter()
        .find(|r| r.kind() == Kind::SecretRotation)
        .expect("the rotation is on the owner's node");
    let after = owner.core.send_message(&channel, "after", None).unwrap();

    // Alice, online, moves to the new secret and reads it.
    rounds_until(&[&owner, &alice], "Alice to move and read", || {
        link(&alice, &server.id).as_deref() == Some(new_link.as_str())
            && bodies(&alice, &channel) == ["before", "after"]
    });

    // Bob's node keeps the old secret open (his core dropped the server):
    // what was written after the rotation never reaches it.
    bob.net.open_server(server_id, &old_secret, &BTreeSet::new());
    let quiet_until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < quiet_until {
        for peer in [&owner, &alice, &bob] {
            let _ = peer.core.sync_now();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let bob_has: Vec<String> =
        bob.net.fetch(server_id).iter().map(|r| hex::encode(r.id().as_bytes())).collect();
    assert!(!bob_has.contains(&after.id), "the kicked member's node got a record written after the rotation");
    assert!(bodies(&bob, &channel).iter().all(|b| b != "after"));
    assert!(link(&bob, &server.id).is_none(), "the kick removed the server from Bob's core");

    // Carol comes back with the old secret only: the frozen prefix carries
    // the rotation sealed for her; she moves and reads what came after.
    let carol = open(carol_dir, carol_secrets, direct);
    assert_ne!(link(&carol, &server.id).as_deref(), Some(new_link.as_str()), "Carol came back on the old secret");
    rounds_until(&[&owner, &alice, &carol], "Carol to catch up through the frozen prefix", || {
        link(&carol, &server.id).as_deref() == Some(new_link.as_str())
            && bodies(&carol, &channel) == ["before", "after"]
    });
    assert!(carol.net.fetch(server_id).iter().any(|r| r.id() == rotation.id()));

    for peer in [owner, alice, bob, carol] {
        let dir = peer.dir.clone();
        drop(peer);
        let _ = std::fs::remove_dir_all(dir);
    }
}
