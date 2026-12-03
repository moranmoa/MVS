//! Relay health (#663): `relayHealth(serverId)` and `relayHealth.changed`,
//! for the owner and admins only, from sync's relay presence, on the fixed
//! 10-minute tick (SL).

mod common;

use std::collections::BTreeSet;

use api::relay_health::{RelayColour, TICK_MS};
use api::*;
use common::{Peer, World};
use records::{PublicKey, RecordId, Scope, ServerId, SigningKey};

fn sign_up(peer: &Peer, name: &str) -> String {
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = peer.core.create_identity(input).unwrap();
    let positions = peer.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(peer.core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    peer.core.update_profile(profile).unwrap().id
}

/// `n` members joined straight through the network (relays, here).
fn relays(world: &World, server: &ServerSummary, n: u8) -> Vec<PublicKey> {
    let id = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    (0..n)
        .map(|i| {
            let key = SigningKey::from_bytes(&[100 + i; 32]);
            let mut deps: BTreeSet<RecordId> =
                world.network.fetch(id).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
            deps.insert(invite);
            let join =
                authority::sign_control(&key, id, 1, deps.into_iter().collect(), 1, &authority::Action::Join { invite })
                    .unwrap();
            world.network.publish(&join);
            PublicKey::from_bytes(key.verifying_key().to_bytes())
        })
        .collect()
}

/// One server's presence (#686): every relay current, present in
/// `present` of `observed` buckets.
fn presence(server: &ServerSummary, members: &[PublicKey], present: u16, observed: u16) -> RelayPresence {
    let stats = members.iter().map(|m| RelayStat { member: *m, current: true, present_observed: present }).collect();
    RelayPresence::from([(sid(server), ServerPresence { observed_buckets: observed, relays: stats })])
}

fn sid(server: &ServerSummary) -> ServerId {
    ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap())
}


fn changes(peer: &Peer, server: &ServerSummary) -> Vec<Option<RelayHealth>> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::RelayHealthChanged { server_id, health } if server_id == server.id => Some(health),
            _ => None,
        })
        .collect()
}

fn advance(world: &World, ms: u64) {
    *world.clock.0.lock().unwrap() += ms;
}

use api::relay_health::RelayHealth;

#[test]
fn staff_see_the_last_tick_and_members_see_nothing() {
    let world = World::new();
    let (owner, member) = (world.peer(), world.peer());
    sign_up(&owner, "Owner");
    let member_id = sign_up(&member, "Member");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    member.core.join_server(&server.invite_link).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    owner.core.sync_now().unwrap();
    member.core.sync_now().unwrap();

    // The owner: good, 6+, from the first tick; and the event.
    let health = owner.core.relay_health(&server.id).unwrap().unwrap();
    assert_eq!((health.colour, health.measuring), (RelayColour::Good, false));
    assert_eq!(serde_json::to_value(health).unwrap()["countBucket"], "6+");
    assert_eq!(changes(&owner, &server), [Some(health)]);
    // A member: null, and no event with data.
    assert_eq!(member.core.relay_health(&server.id).unwrap(), None);
    assert!(changes(&member, &server).is_empty());

    // Relays drop to 2 within the tick: nothing moves until the next one.
    world.network.set_relay_presence(Some(presence(&server, &six[..2], 144, 144)));
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.relay_health(&server.id).unwrap(), Some(health), "the last tick's value");
    assert!(changes(&owner, &server).is_empty(), "no event between ticks");
    advance(&world, TICK_MS);
    owner.core.sync_now().unwrap();
    let low = owner.core.relay_health(&server.id).unwrap().unwrap();
    assert_eq!(low.colour, RelayColour::Low, "low on the next tick");
    assert_eq!(changes(&owner, &server), [Some(low)]);

    // The member becomes an admin: on its next round it sees its snapshot
    // (a new tick is due for it here, so that is taken now).
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    owner.core.grant_role(&server.id, &member_id, Role::Admin).unwrap();
    member.core.sync_now().unwrap();
    let theirs = member.core.relay_health(&server.id).unwrap().unwrap();
    assert_eq!(changes(&member, &server), [Some(theirs)]);
    assert_eq!(theirs.colour, RelayColour::Good);
}

#[test]
fn measuring_blocks_good_and_no_data_removes_the_chip() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 35, 35)));
    owner.core.sync_now().unwrap();
    let health = owner.core.relay_health(&server.id).unwrap().unwrap();
    assert_eq!((health.colour, health.measuring), (RelayColour::Fair, true), "never good while measuring");
    owner.events.take();

    // R1 off (no relay data): the chip goes on the next tick.
    world.network.set_relay_presence(None);
    advance(&world, TICK_MS);
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.relay_health(&server.id).unwrap(), None);
    assert_eq!(changes(&owner, &server), [None]);
    // And no more events while there's nothing.
    advance(&world, TICK_MS);
    owner.core.sync_now().unwrap();
    assert!(changes(&owner, &server).is_empty());
}

/// TL on #667: a kicked member's offer doesn't count, though sync still
/// holds it.
#[test]
fn a_kicked_relay_does_not_count() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.relay_health(&server.id).unwrap().unwrap().colour, RelayColour::Good);
    // SL on #667: sync may keep data on exactly the staff servers' members.
    assert_eq!(world.network.relay_scope()[&sid(&server)], six.iter().copied().collect::<BTreeSet<_>>());
    owner.core.kick_member(&server.id, &hex::encode(six[0].as_bytes())).unwrap();
    advance(&world, TICK_MS);
    owner.core.sync_now().unwrap();
    let health = owner.core.relay_health(&server.id).unwrap().unwrap();
    assert_eq!(serde_json::to_value(health).unwrap()["countBucket"], 5);
    assert_eq!(health.colour, RelayColour::Fair);
    assert!(!world.network.relay_scope()[&sid(&server)].contains(&six[0]), "the kicked member leaves the scope");
}

/// TL on #667: when a server closes, a chip that was showing goes at once
/// (one `null`), not at the next reload.
#[test]
fn a_closed_server_drops_its_chip_at_once() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    owner.core.sync_now().unwrap();
    assert!(owner.core.relay_health(&server.id).unwrap().is_some());
    // The relays post a profile with the caps, so the close isn't held back.
    let id = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    for i in 0..6u8 {
        let key = SigningKey::from_bytes(&[100 + i; 32]);
        let deps: Vec<RecordId> =
            world.network.fetch(id).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
        let text = r#"{"mvs":"mvs/profile/v1","displayName":"Relay","caps":["server-lifecycle-v1","reactions-v1","channel-topic-v1","adult-keys-v1","server-meta-v1","lv:1"]}"#;
        let post = authority::sign_control(&key, id, 2, deps, 2, &authority::Action::Post { text: text.into() }).unwrap();
        world.network.publish(&post);
    }
    owner.core.sync_now().unwrap();
    owner.events.take();
    owner.core.close_server(&server.id).unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(changes(&owner, &server), [None], "one null, before the next tick");
    owner.core.sync_now().unwrap();
    assert!(changes(&owner, &server).is_empty(), "once");
}

/// GAP-27 (TL on #719): a closed server leaves sync's relay presence scope
/// at once, not at the next 10-minute tick.
#[test]
fn a_closed_server_leaves_the_presence_scope_at_once() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    // No other member: the close needs nobody to have updated, and I am
    // still staff, so the server is in the scope (with nobody to watch).
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    owner.core.sync_now().unwrap();
    assert!(world.network.relay_scope().contains_key(&sid(&server)));
    owner.core.close_server(&server.id).unwrap();
    assert!(!world.network.relay_scope().contains_key(&sid(&server)), "still in the scope after the close");
}

/// SL condition 3 (dev-sync's #684): signing out clears sync's presence
/// log, memory included.
#[test]
fn signing_out_clears_the_presence_log() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    owner.core.sync_now().unwrap();
    assert_eq!(world.network.relay_presence_cleared(), 0);
    owner.core.sign_out(None, true).unwrap();
    assert_eq!(world.network.relay_presence_cleared(), 1);
}

/// SL on #684: restoring an identity on this device clears whatever
/// presence data was there before.
#[test]
fn restoring_an_identity_clears_the_presence_log() {
    let world = World::new();
    let peer = world.peer();
    let words = identity::RecoveryPhrase::generate().words().join(" ");
    let before = world.network.relay_presence_cleared();
    peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
    assert_eq!(world.network.relay_presence_cleared(), before + 1);
}

/// SL on #686: the scope is set before the read, so a server I just lost
/// staff on isn't read that tick: no snapshot, and the chip goes.
#[test]
fn a_server_where_i_lost_staff_is_not_read() {
    let world = World::new();
    let (owner, admin) = (world.peer(), world.peer());
    sign_up(&owner, "Owner");
    let admin_id = sign_up(&admin, "Admin");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    admin.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &admin_id, Role::Admin).unwrap();
    let six = relays(&world, &server, 6);
    world.network.set_relay_presence(Some(presence(&server, &six, 144, 144)));
    admin.core.sync_now().unwrap();
    assert!(admin.core.relay_health(&server.id).unwrap().is_some());
    admin.events.take();
    owner.core.revoke_role(&server.id, &admin_id).unwrap();
    advance(&world, TICK_MS);
    admin.core.sync_now().unwrap();
    assert!(!world.network.relay_scope().contains_key(&sid(&server)), "out of the scope");
    assert_eq!(admin.core.relay_health(&server.id).unwrap(), None);
    assert_eq!(changes(&admin, &server), [None]);
}
