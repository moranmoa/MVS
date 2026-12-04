#![cfg(feature = "test-hooks")]
//! T17: a kick rotates the server's sync secret (PO on #557). The remaining
//! members move to the new one; the removed can't open it (S2); a rotation
//! voided by a concurrent kick never counts (Tech Lead on #592); and rotations
//! are written by default from 0.7.0 (T17-W1).

mod common;

use std::sync::Arc;

use api::crypto::GroupKeysCipher;
use api::*;
use common::{Peer, World};
use identity::MemoryStore;
use records::{Kind, PublicKey, Record, ServerId};

fn person(world: &World, name: &str) -> (Peer, Arc<GroupKeysCipher>, String) {
    let cipher = Arc::new(GroupKeysCipher::locked());
    let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher.clone());
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = peer.core.create_identity(input).unwrap();
    let positions = peer.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(peer.core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    let id = peer.core.update_profile(profile).unwrap().id;
    (peer, cipher, id)
}

fn server_key(server: &ServerSummary) -> ServerId {
    ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap())
}

fn key(id: &str) -> PublicKey {
    PublicKey::from_bytes(hex::decode(id).unwrap().try_into().unwrap())
}

fn rotations(world: &World, server: &ServerSummary) -> Vec<Record> {
    world.network.fetch(server_key(server)).into_iter().filter(|r| r.kind() == Kind::SecretRotation).collect()
}

/// G-53r-2: the join's final answer (`joinServer` itself says "searching").
fn joined_as(peer: &Peer, link: &str) -> JoinStatus {
    peer.events.take();
    peer.core.join_server(link).unwrap();
    peer.events
        .take()
        .into_iter()
        .rev()
        .find_map(|e| match e {
            Event::JoinStatus(status) if !matches!(status, JoinStatus::Searching { .. }) => Some(status),
            _ => None,
        })
        .expect("a final join status")
}

fn link(peer: &Peer, server: &ServerSummary) -> String {
    peer.core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap().invite_link
}

/// The owner, Alice and Bob in one server, everyone synced.
fn team(world: &World) -> [(Peer, Arc<GroupKeysCipher>, String); 3] {
    let owner = person(world, "Owner");
    let alice = person(world, "Alice");
    let bob = person(world, "Bob");
    for (peer, _, _) in [&owner, &alice, &bob] {
        peer.core.enable_secret_rotation_writes();
    }
    [owner, alice, bob]
}

#[test]
fn a_kick_rotates_the_secret_for_the_members_who_stay() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, bob_cipher, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    for peer in [&owner, &alice, &bob] {
        peer.core.sync_now().unwrap();
    }
    let before = link(&owner, &server);
    assert!(rotations(&world, &server).is_empty());

    owner.core.kick_member(&server.id, &bob_id).unwrap();
    let parts = rotations(&world, &server);
    assert_eq!(parts.len(), 1, "one part for three members");
    let after = link(&owner, &server);
    assert_ne!(after, before, "the invite link carries the new secret");

    // Alice moves to it on her next round; Bob can't open it.
    alice.core.sync_now().unwrap();
    assert_eq!(link(&alice, &server), after);
    let opened = bob_cipher.open_secret(server_key(&server), &parts).unwrap();
    assert!(opened.secret.is_none());
    assert!(!opened.recipients.contains(&key(&bob_id)));

    // Nothing more to rotate: another round writes nothing.
    owner.core.sync_now().unwrap();
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
}

/// T17-W1: writing is on in this release, with no test hook.
#[test]
fn a_kick_rotates_without_any_test_hook() {
    let world = World::new();
    let (owner, _, _) = person(&world, "Owner");
    let (bob, _, bob_id) = person(&world, "Bob");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
}

/// Tech Lead on #592: a rotation voided by a concurrent kick of its author
/// never counts; the owner's own rotation replaces it.
#[test]
fn a_rotation_voided_by_a_concurrent_kick_never_counts() {
    let world = World::new();
    let [(owner, _, _), (alice, alice_cipher, alice_id), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &alice_id, Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();

    // Alice kicks Bob and rotates; the owner, not synced yet, kicks Alice.
    alice.core.kick_member(&server.id, &bob_id).unwrap();
    let alices: Vec<Record> = rotations(&world, &server);
    assert_eq!(alices.len(), 1);
    assert_eq!(alices[0].author(), key(&alice_id));
    owner.core.kick_member(&server.id, &alice_id).unwrap();
    owner.core.sync_now().unwrap();

    // Alice's rotation is voided; the owner's counts, and Alice can't open it.
    let all = world.network.fetch(server_key(&server));
    let state = authority::resolve(server_key(&server), &all);
    assert!(!state.accepted.contains(&alices[0].id()));
    let owners: Vec<Record> = rotations(&world, &server).into_iter().filter(|r| r.author() != key(&alice_id)).collect();
    assert_eq!(owners.len(), 1);
    assert!(state.secret_rotations.contains(&owners[0].id()));
    let opened = alice_cipher.open_secret(server_key(&server), &owners).unwrap();
    assert!(opened.secret.is_none() && !opened.recipients.contains(&key(&alice_id)));
    // Bob's kick was voided with it, so Bob stays and moves to the owner's.
    bob.core.sync_now().unwrap();
    assert_eq!(link(&bob, &server), link(&owner, &server));
}

/// Tech Lead and Security Lead on #609: a moderator who signs a part under
/// the owner's rotation ID can't spoil it: parts group by (author,
/// rotation), so the owner's rotation stays current.
#[test]
fn a_part_replaying_the_owners_rotation_id_spoils_nothing() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    // A moderator on a modified client.
    let mallory = records::SigningKey::from_bytes(&[66; 32]);
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        records::RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let control = |world: &World| -> Vec<records::RecordId> {
        let all = world.network.fetch(id);
        let state = authority::resolve(id, &all);
        let referenced: std::collections::BTreeSet<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id())).flat_map(|r| r.deps().to_vec()).collect();
        let mut heads: Vec<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id()) && !referenced.contains(&r.id())).map(Record::id).collect();
        heads.sort();
        heads
    };
    let mut deps = control(&world);
    deps.push(invite);
    deps.sort();
    deps.dedup();
    let join = authority::sign_control(&mallory, id, 1, deps, 1, &authority::Action::Join { invite }).unwrap();
    world.network.publish(&join);
    owner.core.sync_now().unwrap();
    let mallory_id = hex::encode(mallory.verifying_key().to_bytes());
    owner.core.grant_role(&server.id, &mallory_id, Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();

    owner.core.kick_member(&server.id, &bob_id).unwrap();
    let owners = rotations(&world, &server);
    assert_eq!(owners.len(), 1);
    let Some(authority::Action::SecretRotation { rotation, replaces, .. }) = authority::Action::from_record(&owners[0]) else {
        panic!("a rotation part")
    };
    let forged = authority::Action::SecretRotation { rotation, part: 0, parts: 1, sealed: vec![7; 200], replaces };
    let forged = authority::sign_control(&mallory, id, 2, control(&world), 2, &forged).unwrap();
    world.network.publish(&forged);
    let state = authority::resolve(id, &world.network.fetch(id));
    assert!(state.secret_rotations.contains(&forged.id()), "authority keeps the boxes opaque");

    let link_before = link(&owner, &server);
    owner.core.sync_now().unwrap();
    alice.core.sync_now().unwrap();
    assert_eq!(link(&owner, &server), link_before, "the owner's rotation stays current");
    assert_eq!(link(&alice, &server), link_before);
    let by_owner = rotations(&world, &server).into_iter().filter(|r| r.author() == owners[0].author()).count();
    assert_eq!(by_owner, 1, "nothing to re-rotate");
}

/// Tech Lead on #609: a join through an invite made after the rotation
/// rotates nothing (its link carries the new secret); one through an
/// older invite does (S2 `Add`).
#[test]
fn only_a_join_through_an_older_invite_rotates() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);

    // Carol joins through an invite made after the rotation: no rotation.
    let fresh = owner.core.create_invite(&server.id, None, None).unwrap();
    let (carol, _, _) = person(&world, "Carol");
    carol.core.join_server(&fresh.link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
    carol.core.sync_now().unwrap();
    assert_eq!(link(&carol, &server), link(&owner, &server));

    // Dave holds the server's first link, from before the rotation: its
    // secret was rotated away, so it no longer works (T17 Q3, G-53r-2).
    let (dave, _, _) = person(&world, "Dave");
    let old = joined_as(&dave, &server.invite_link);
    assert!(matches!(old, JoinStatus::Invalid { .. }), "{old:?}");
    assert!(dave.core.list_servers().unwrap().is_empty());
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);

    // The same first invite, re-issued with the new secret, is made before
    // the rotation: the owner rotates to include him.
    dave.core.join_server(&link(&owner, &server)).unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 2);
    dave.core.sync_now().unwrap();
    assert_eq!(link(&dave, &server), link(&owner, &server));
}

/// T17 S5 and S3/S4 (step 2c): after a rotation, the old short links stop,
/// the owner and admins are told to re-share, a plain member isn't, and
/// sync gets the replaced secret to read the old frozen prefix with.
#[test]
fn a_rotation_reissues_invites_and_hands_sync_the_old_secret() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    for peer in [&owner, &alice, &bob] {
        peer.core.sync_now().unwrap();
    }
    let short = owner.core.create_invite(&server.id, None, None).unwrap().short_link;
    let handle = match api::invite_link::parse(&short).unwrap() {
        api::invite_link::InviteLink::V1 { key, .. } => api::crypto::invite::handle(&key),
        _ => panic!("a short link"),
    };
    assert!(!world.network.fetch_invite(handle).is_empty(), "served before");
    let old_link = link(&owner, &server);
    assert!(world.network.previous_secrets(server_key(&server)).is_empty());

    owner.events.take();
    alice.events.take();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    assert!(world.network.fetch_invite(handle).is_empty(), "the old short link stopped");
    let told = |peer: &Peer| peer.events.take().iter().any(|e| matches!(e, Event::Notice { kind: NoticeKind::InvitesReissued, .. }));
    assert!(told(&owner), "the owner re-shares");
    // The old full link carried the old secret: sync keeps it to read with.
    let old_secret: [u8; 32] = hex::decode(old_link.rsplit('/').next().unwrap()).unwrap().try_into().unwrap();
    assert_eq!(world.network.previous_secrets(server_key(&server)), [old_secret]);
    alice.core.sync_now().unwrap();
    assert!(!told(&alice), "a plain member isn't asked to");
}

/// SL Q1 on #609: with the owner away, an admin rotates for a leave once
/// it is a day old (plus its own jitter of up to 6 h), not before.
#[test]
fn an_admin_rotates_for_a_leave_after_a_day() {
    let world = World::new();
    let [(owner, _, _), (alice, _, alice_id), (bob, _, _)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &alice_id, Role::Admin).unwrap();
    // A first rotation, so the leave is measured against it.
    let (carol, _, carol_id) = person(&world, "Carol");
    carol.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &carol_id).unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
    alice.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();

    // The owner goes away; Bob leaves.
    bob.core.leave_server(&server.id).unwrap();
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1, "not at once");
    *world.clock.0.lock().unwrap() += api::ADMIN_LEAVE_ROTATE_MS - 60_000;
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1, "not before a day");
    *world.clock.0.lock().unwrap() += 60_000 + api::ADMIN_LEAVE_JITTER_MS;
    alice.core.sync_now().unwrap();
    let all = rotations(&world, &server);
    assert_eq!(all.len(), 2);
    assert_eq!(hex::encode(all.iter().max_by_key(|r| r.ts()).unwrap().author().as_bytes()), alice_id);
}

/// Tech Lead and Security Lead on #630: the admin's day counts from when
/// its core first saw the Leave, kept across a restart, never from the
/// leaver's own `ts`: a Leave dated years ahead still gets the rotation a
/// day after it arrived.
#[test]
fn a_future_dated_leave_still_rotates_a_day_after_it_arrives() {
    let world = World::new();
    let [(owner, _, _), _, _] = team(&world);
    // The admin keeps its database on disk, to restart in between.
    let dir = std::env::temp_dir().join(format!("mvs-api-leave-seen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.db");
    let _ = std::fs::remove_file(&db);
    let secrets = Arc::new(MemoryStore::new());
    let open = |world: &World| {
        let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(GroupKeysCipher::locked()));
        peer.core.enable_secret_rotation_writes();
        peer
    };
    let alice = open(&world);
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = alice.core.create_identity(input).unwrap();
    let positions = alice.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(alice.core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: "Alice".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    let alice_id = alice.core.update_profile(profile).unwrap().id;
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    // Mallory, on a modified client.
    let mallory = records::SigningKey::from_bytes(&[67; 32]);
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        records::RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let control = |world: &World| -> Vec<records::RecordId> {
        let ids: std::collections::BTreeSet<_> =
            world.network.fetch(id).iter().filter(|r| r.scope() == records::Scope::Control).map(Record::id).collect();
        ids.into_iter().collect()
    };
    let mut deps = control(&world);
    deps.push(invite);
    deps.sort();
    deps.dedup();
    world.network.publish(&authority::sign_control(&mallory, id, 1, deps, 1, &authority::Action::Join { invite }).unwrap());
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &alice_id, Role::Admin).unwrap();
    // A first rotation, sealed for Mallory too.
    let (carol, _, carol_id) = person(&world, "Carol");
    carol.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &carol_id).unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
    alice.core.sync_now().unwrap();

    // Mallory leaves with a Leave dated a year ahead.
    let year = 365 * 24 * 3600 * 1000;
    let future = *world.clock.0.lock().unwrap() + year;
    let leave = authority::Action::Leave { cut: authority::Cut::default() };
    world.network.publish(&authority::sign_control(&mallory, id, 2, control(&world), future, &leave).unwrap());
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1, "not at once");

    // Alice's core restarts; when it first saw the Leave stays.
    drop(alice);
    *world.clock.0.lock().unwrap() += api::ADMIN_LEAVE_ROTATE_MS / 2;
    let alice = open(&world);
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 1, "half a day: not yet");
    *world.clock.0.lock().unwrap() += api::ADMIN_LEAVE_ROTATE_MS / 2 + api::ADMIN_LEAVE_JITTER_MS;
    alice.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server).len(), 2, "a day after it arrived, whatever it says");
}

/// G-53r-2 (TL decision, SL and PO sign-off): after a kick rotated the
/// secret, the kicked member's old link answers the plain `invalid`, never
/// `removed`, whether the kick was kept or undone: only a log under the
/// current secret judges the kick. With the current link, a kept kick says
/// `removed` and an undone one lets them back. A fresh joiner with the
/// current link, right after the kick with nothing posted since, joins.
#[test]
fn an_old_link_after_a_rotation_is_invalid_and_only_the_current_link_judges_the_kick() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    joined_as(&alice, &server.invite_link);
    joined_as(&bob, &server.invite_link);
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    assert_eq!(rotations(&world, &server).len(), 1);
    bob.core.sync_now().unwrap();
    assert!(bob.core.list_servers().unwrap().is_empty());
    let current = link(&owner, &server);
    assert_ne!(current, server.invite_link);

    // A fresh joiner with the current link, nothing written since the
    // rotation: the kick logic runs as usual, and they're in.
    let (carol, _, _) = person(&world, "Carol");
    let joined = joined_as(&carol, &current);
    assert!(matches!(joined, JoinStatus::Joined { .. }), "{joined:?}");

    // The kick stands. Old link: invalid, not removed. Current: removed.
    let old = joined_as(&bob, &server.invite_link);
    assert!(matches!(old, JoinStatus::Invalid { .. }), "{old:?}");
    let now = joined_as(&bob, &current);
    assert!(matches!(now, JoinStatus::Removed { .. }), "{now:?}");
    assert!(bob.core.list_servers().unwrap().is_empty());

    // Undone. Old link: still invalid, never removed. Current: back in.
    owner.core.undo_kick(&server.id, &bob_id).unwrap();
    let old = joined_as(&bob, &server.invite_link);
    assert!(matches!(old, JoinStatus::Invalid { .. }), "{old:?}");
    assert!(bob.core.list_servers().unwrap().is_empty());
    let current = link(&owner, &server);
    let back = joined_as(&bob, &current);
    assert!(matches!(back, JoinStatus::Joined { .. }), "{back:?}");
    assert_eq!(bob.core.list_servers().unwrap().len(), 1);
}

/// G-53r-2 (TL): two rotations, S0 -> R1 -> R2. Links on S0 and on S1 both
/// answer `invalid` (each was replaced by a verified rotation); the current
/// one joins.
#[test]
fn every_link_a_rotation_chain_replaced_is_invalid() {
    let world = World::new();
    let [(owner, _, _), (alice, _, alice_id), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    joined_as(&alice, &server.invite_link);
    joined_as(&bob, &server.invite_link);
    owner.core.sync_now().unwrap();
    let s0 = server.invite_link.clone();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    let s1 = link(&owner, &server);
    alice.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &alice_id).unwrap();
    let s2 = link(&owner, &server);
    assert_eq!(rotations(&world, &server).len(), 2);
    assert!(s0 != s1 && s1 != s2);

    let (dave, _, _) = person(&world, "Dave");
    for old in [&s0, &s1] {
        let status = joined_as(&dave, old);
        assert!(matches!(status, JoinStatus::Invalid { .. }), "{status:?}");
        assert!(dave.core.list_servers().unwrap().is_empty());
    }
    let status = joined_as(&dave, &s2);
    assert!(matches!(status, JoinStatus::Joined { .. }), "{status:?}");
}

/// G-53r-2, SL condition 4: a holder serves the old secret's prefix but
/// withholds the rotation. With no evidence of it, the kick in the prefix
/// still blocks: the old link never reaches `Joined`, for a kept kick or an
/// undone one (the undo is under the new secret only).
#[test]
fn a_withheld_rotation_never_lets_the_old_link_in() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, _, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    joined_as(&alice, &server.invite_link);
    joined_as(&bob, &server.invite_link);
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &bob_id).unwrap();
    // The old secret's prefix, as a holder hands it out minus the rotation.
    let holder = Arc::new(LoopbackNetwork::new());
    for record in world.network.fetch(server_key(&server)) {
        if record.kind() != Kind::SecretRotation {
            holder.publish(&record);
        }
    }
    owner.core.undo_kick(&server.id, &bob_id).unwrap();

    let bob_there = world.peer_on(holder.clone(), bob.secrets.clone(), None, Arc::new(GroupKeysCipher::locked()));
    assert_eq!(bob_there.core.get_identity().unwrap().unwrap().id, bob_id);
    let status = joined_as(&bob_there, &server.invite_link);
    assert!(!matches!(status, JoinStatus::Joined { .. }), "the old link got in: {status:?}");
    assert!(bob_there.core.list_servers().unwrap().is_empty());
}

/// G-53r-2 (TL and SL): authority can't check `replaces` (it holds no
/// secrets), so members do. A moderator on a modified client signs a
/// well-sealed rotation whose `replaces` names a handle nobody held (here,
/// its own new secret's). Authority accepts it, but no member moves to it,
/// each counts it once in `exportDiagnostics`, and the joiner's verdict is
/// unchanged: the current link still joins.
#[test]
fn a_rotation_naming_a_secret_nobody_held_moves_nobody() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), _] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    let mallory = records::SigningKey::from_bytes(&[66; 32]);
    let mallory_key = PublicKey::from_bytes(mallory.verifying_key().to_bytes());
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        records::RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let control = |world: &World| -> Vec<records::RecordId> {
        let all = world.network.fetch(id);
        let state = authority::resolve(id, &all);
        let referenced: std::collections::BTreeSet<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id())).flat_map(|r| r.deps().to_vec()).collect();
        let mut heads: Vec<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id()) && !referenced.contains(&r.id())).map(Record::id).collect();
        heads.sort();
        heads
    };
    let mut deps = control(&world);
    deps.push(invite);
    deps.sort();
    deps.dedup();
    let join = authority::sign_control(&mallory, id, 1, deps, 1, &authority::Action::Join { invite }).unwrap();
    world.network.publish(&join);
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &hex::encode(mallory_key.as_bytes()), Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();
    let before = link(&owner, &server);

    let members = authority::resolve(id, &world.network.fetch(id)).members;
    let (bodies, secret) =
        groupkeys::Rotation::create_secret(id, mallory_key, 0, None, &members, &mut rand_core::OsRng).unwrap();
    let own_handle = *sync::ServerSecret::from_bytes(*secret.as_bytes()).handle(sync::Scope::Control).as_bytes();
    for (seq, body) in bodies.iter().enumerate() {
        let (rotation, rest) = body.split_at(32);
        let action = authority::Action::SecretRotation {
            rotation: records::RecordId::from_bytes(rotation.try_into().unwrap()),
            part: rest[0],
            parts: rest[1],
            sealed: rest[2..].to_vec(),
            replaces: own_handle,
        };
        let part = authority::sign_control(&mallory, id, 2 + seq as u64, control(&world), 2, &action).unwrap();
        world.network.publish(&part);
    }
    let state = authority::resolve(id, &world.network.fetch(id));
    assert_eq!(state.secret_rotations.len(), bodies.len(), "authority accepts it: it can't check replaces");

    for peer in [&owner, &alice] {
        peer.core.sync_now().unwrap();
        peer.core.sync_now().unwrap();
        assert_eq!(link(peer, &server), before, "a member moved to a rotation naming a secret nobody held");
        let report: serde_json::Value = serde_json::from_str(&peer.core.export_diagnostics().unwrap()).unwrap();
        assert_eq!(report["secretRotationsIgnored"], 1);
    }
    let (carol, _, _) = person(&world, "Carol");
    let joined = joined_as(&carol, &before);
    assert!(matches!(joined, JoinStatus::Joined { .. }), "{joined:?}");
}

/// G-53r-2 (SL and TL on #742): a rotation members skip for its `replaces`
/// never stands in for the real one. A moderator on a modified client kicks
/// Bob, then signs a complete rotation that leaves him out but names a
/// secret nobody held. Nobody moves to it, and it doesn't count for the
/// rotate-again decision either: the owner still rotates for the kick,
/// Alice moves with the owner, and Bob opens nothing current.
#[test]
fn a_skipped_rotation_never_stops_the_real_one_after_a_kick() {
    let world = World::new();
    let [(owner, _, _), (alice, _, _), (bob, bob_cipher, bob_id)] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    bob.core.join_server(&server.invite_link).unwrap();
    let mallory = records::SigningKey::from_bytes(&[67; 32]);
    let mallory_key = PublicKey::from_bytes(mallory.verifying_key().to_bytes());
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        records::RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let control = |world: &World| -> Vec<records::RecordId> {
        let all = world.network.fetch(id);
        let state = authority::resolve(id, &all);
        let referenced: std::collections::BTreeSet<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id())).flat_map(|r| r.deps().to_vec()).collect();
        let mut heads: Vec<_> =
            all.iter().filter(|r| state.accepted.contains(&r.id()) && !referenced.contains(&r.id())).map(Record::id).collect();
        heads.sort();
        heads
    };
    let mut deps = control(&world);
    deps.push(invite);
    deps.sort();
    deps.dedup();
    let join = authority::sign_control(&mallory, id, 1, deps, 1, &authority::Action::Join { invite }).unwrap();
    world.network.publish(&join);
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &hex::encode(mallory_key.as_bytes()), Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();
    let before = link(&owner, &server);
    assert!(rotations(&world, &server).is_empty());

    // Mallory kicks Bob, then signs a junk-`replaces` rotation without him.
    let kick = authority::sign_control(&mallory, id, 2, control(&world), 2, &authority::Action::kick(key(&bob_id))).unwrap();
    world.network.publish(&kick);
    let members = authority::resolve(id, &world.network.fetch(id)).members;
    assert!(!members.contains(&key(&bob_id)));
    let (bodies, _) =
        groupkeys::Rotation::create_secret(id, mallory_key, 0, None, &members, &mut rand_core::OsRng).unwrap();
    for (seq, body) in bodies.iter().enumerate() {
        let (rotation, rest) = body.split_at(32);
        let action = authority::Action::SecretRotation {
            rotation: records::RecordId::from_bytes(rotation.try_into().unwrap()),
            part: rest[0],
            parts: rest[1],
            sealed: rest[2..].to_vec(),
            replaces: [0x5A; 32],
        };
        let part = authority::sign_control(&mallory, id, 3 + seq as u64, control(&world), 3, &action).unwrap();
        world.network.publish(&part);
    }

    let state = authority::resolve(id, &world.network.fetch(id));
    assert_eq!(state.secret_rotations.len(), bodies.len(), "authority accepts the forged rotation");
    // Both meet the forged rotation first: Alice (no rotator) stays put;
    // the owner stays put too, and rotates for the kick all the same.
    alice.core.sync_now().unwrap();
    assert_eq!(link(&alice, &server), before, "Alice moved to the forged rotation");
    owner.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();
    alice.core.sync_now().unwrap();
    let owner_key = key(&owner.core.get_identity().unwrap().unwrap().id);
    let real: Vec<Record> = rotations(&world, &server).into_iter().filter(|r| r.author() == owner_key).collect();
    assert!(!real.is_empty(), "the forged rotation stopped the owner's");
    let after = link(&owner, &server);
    assert_ne!(after, before, "the owner moved to its own rotation");
    assert_eq!(link(&alice, &server), after, "Alice moved with the owner, not to the forged one");
    let opened = bob_cipher.open_secret(id, &real).unwrap();
    assert!(opened.secret.is_none() && !opened.recipients.contains(&key(&bob_id)), "Bob opens nothing current");
    for peer in [&owner, &alice] {
        let report: serde_json::Value = serde_json::from_str(&peer.core.export_diagnostics().unwrap()).unwrap();
        assert_eq!(report["secretRotationsIgnored"], 1);
    }
}

/// 0.7.x follow-up (TL on #742): the accepted control heads of `id`.
fn control_heads(world: &World, id: ServerId) -> Vec<records::RecordId> {
    let all = world.network.fetch(id);
    let state = authority::resolve(id, &all);
    let referenced: std::collections::BTreeSet<_> =
        all.iter().filter(|r| state.accepted.contains(&r.id())).flat_map(|r| r.deps().to_vec()).collect();
    let mut heads: Vec<_> =
        all.iter().filter(|r| state.accepted.contains(&r.id()) && !referenced.contains(&r.id())).map(Record::id).collect();
    heads.sort();
    heads
}

/// A raw key (a modified client) joins `server` through its first invite.
fn raw_member(world: &World, owner: &Peer, server: &ServerSummary, seed: u8) -> (records::SigningKey, PublicKey) {
    let id = server_key(server);
    let signer = records::SigningKey::from_bytes(&[seed; 32]);
    let public = PublicKey::from_bytes(signer.verifying_key().to_bytes());
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        records::RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let mut deps = control_heads(world, id);
    deps.push(invite);
    deps.sort();
    deps.dedup();
    let join = authority::sign_control(&signer, id, 1, deps, 1, &authority::Action::Join { invite }).unwrap();
    world.network.publish(&join);
    owner.core.sync_now().unwrap();
    (signer, public)
}

/// Signs a complete epoch-0 rotation by `signer` for `recipients`, naming
/// `replaces`; returns its parts and the secret it seals.
fn signed_rotation(
    world: &World,
    id: ServerId,
    signer: &records::SigningKey,
    first_seq: u64,
    recipients: &std::collections::BTreeSet<PublicKey>,
    replaces: [u8; 32],
) -> (Vec<Record>, [u8; 32]) {
    let author = PublicKey::from_bytes(signer.verifying_key().to_bytes());
    let (bodies, secret) =
        groupkeys::Rotation::create_secret(id, author, 0, None, recipients, &mut rand_core::OsRng).unwrap();
    let mut parts = Vec::new();
    for (n, body) in bodies.iter().enumerate() {
        let (rotation, rest) = body.split_at(32);
        let action = authority::Action::SecretRotation {
            rotation: records::RecordId::from_bytes(rotation.try_into().unwrap()),
            part: rest[0],
            parts: rest[1],
            sealed: rest[2..].to_vec(),
            replaces,
        };
        let seq = first_seq + n as u64;
        let part = authority::sign_control(signer, id, seq, control_heads(world, id), seq, &action).unwrap();
        world.network.publish(&part);
        parts.push(part);
    }
    (parts, *secret.as_bytes())
}

fn link_secret(link: &str) -> [u8; 32] {
    hex::decode(link.trim_start_matches("mvs://join/").split('/').nth(2).unwrap()).unwrap().try_into().unwrap()
}

fn ignored_count(peer: &Peer) -> serde_json::Value {
    let report: serde_json::Value = serde_json::from_str(&peer.core.export_diagnostics().unwrap()).unwrap();
    report["secretRotationsIgnored"].clone()
}

/// 0.7.x follow-up (TL on #742, manager): a rotation that leaves out the
/// owner, signed by a plain member or by a moderator demoted before it, is
/// refused by authority. Nobody moves, nothing is counted as skipped (it
/// never counted at all), and the owner keeps the current secret.
#[test]
fn a_rotation_leaving_out_the_owner_by_a_member_or_a_demoted_moderator_counts_for_nothing() {
    let world = World::new();
    let [(owner, _, owner_id), (alice, _, _), _] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    let (member, _) = raw_member(&world, &owner, &server, 70);
    let (demoted, demoted_key) = raw_member(&world, &owner, &server, 71);
    owner.core.grant_role(&server.id, &hex::encode(demoted_key.as_bytes()), Role::Moderator).unwrap();
    owner.core.revoke_role(&server.id, &hex::encode(demoted_key.as_bytes())).unwrap();
    alice.core.sync_now().unwrap();
    let before = link(&owner, &server);
    // The right `replaces` even: only who signs is wrong.
    let replaces = *sync::ServerSecret::from_bytes(link_secret(&before)).handle(sync::Scope::Control).as_bytes();
    let mut without_owner = authority::resolve(id, &world.network.fetch(id)).members;
    assert!(without_owner.remove(&key(&owner_id)));

    let (by_member, _) = signed_rotation(&world, id, &member, 2, &without_owner, replaces);
    let (by_demoted, _) = signed_rotation(&world, id, &demoted, 2, &without_owner, replaces);
    let state = authority::resolve(id, &world.network.fetch(id));
    for part in by_member.iter().chain(&by_demoted) {
        assert!(!state.secret_rotations.contains(&part.id()), "authority took a part from a non-rotator");
    }

    for _ in 0..2 {
        owner.core.sync_now().unwrap();
        alice.core.sync_now().unwrap();
    }
    assert_eq!(link(&owner, &server), before, "the owner left the current secret");
    assert_eq!(link(&alice, &server), before, "Alice left the current secret");
    assert!(rotations(&world, &server).iter().all(|r| r.author() != key(&owner_id)), "nothing to rotate for");
    assert_eq!(ignored_count(&owner), 0);
    assert_eq!(ignored_count(&alice), 0);
}

/// 0.7.x follow-up (TL on #742, manager): a moderator's complete rotation
/// that leaves out the owner and names a secret nobody held. Alice skips it
/// and counts it; the owner (not sealed in, so nothing to judge) rotates for
/// the member it leaves out (S2 `Add`); both end on the owner's secret,
/// never the forged one.
#[test]
fn a_moderators_rotation_leaving_out_the_owner_with_a_junk_replaces_moves_nobody_to_it() {
    let world = World::new();
    let [(owner, _, owner_id), (alice, _, _), _] = team(&world);
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    alice.core.join_server(&server.invite_link).unwrap();
    let (mallory, mallory_key) = raw_member(&world, &owner, &server, 72);
    owner.core.grant_role(&server.id, &hex::encode(mallory_key.as_bytes()), Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();
    let before = link(&owner, &server);
    let mut without_owner = authority::resolve(id, &world.network.fetch(id)).members;
    assert!(without_owner.remove(&key(&owner_id)));

    let (parts, forged) = signed_rotation(&world, id, &mallory, 2, &without_owner, [0x5B; 32]);
    let state = authority::resolve(id, &world.network.fetch(id));
    assert!(parts.iter().all(|p| state.secret_rotations.contains(&p.id())), "a moderator's parts are accepted");

    alice.core.sync_now().unwrap();
    assert_eq!(link(&alice, &server), before, "Alice moved to the forged rotation");
    for _ in 0..3 {
        owner.core.sync_now().unwrap();
        alice.core.sync_now().unwrap();
    }
    let owners = link(&owner, &server);
    assert_ne!(link_secret(&owners), forged, "the owner is on the forged secret");
    // The owner rotated again (S2 Add) and didn't just stay where it was.
    assert_ne!(link_secret(&owners), link_secret(&before), "the owner never rotated again");
    assert_eq!(link(&alice, &server), owners, "Alice and the owner part ways");
    assert_ne!(link_secret(&link(&alice, &server)), forged);
    assert_eq!(ignored_count(&alice), 1);
}
