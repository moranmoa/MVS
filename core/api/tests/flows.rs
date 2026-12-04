//! End-to-end flows through the typed API.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use api::*;
use common::{Peer, World};
use identity::MemoryStore;
use records::{Draft, Kind, PublicKey, RecordId, Scope, ServerId, SigningKey};

const LEGAL: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

fn adult() -> NewIdentityInput {
    NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() }
}

/// Answers the current challenge, with "zzzz" at the indexes (into its
/// positions) listed in `wrong`. Returns the positions and the result.
fn answer(
    peer: &Peer,
    words: &[String],
    wrong: &[usize],
) -> (Vec<usize>, CoreResult<RecoveryCheckResult>) {
    let positions = peer.core.get_recovery_challenge().unwrap().positions;
    let answers: BTreeMap<usize, String> = positions
        .iter()
        .enumerate()
        .map(|(i, p)| (*p, if wrong.contains(&i) { "zzzz".into() } else { words[p - 1].clone() }))
        .collect();
    (positions, peer.core.check_recovery_words(answers))
}

/// Creates an identity and passes the recovery check.
fn sign_up(peer: &Peer, name: &str) -> Identity {
    let created = peer.core.create_identity(adult()).unwrap();
    assert!(answer(peer, &created.words, &[]).1.unwrap().ok);
    peer.core
        .update_profile(ProfileInput {
            display_name: name.into(),
            bio: None,
            avatar_data_url: None,
            avatar_small: None,
            color: None,
        })
        .unwrap()
}

fn names(events: &[Event]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            Event::IdentityProgress { .. } => "identity.progress",
            Event::IdentityChanged(_) => "identity.changed",
            Event::ServerAdded(_) => "server.added",
            Event::ServerUpdated(_) => "server.updated",
            Event::ServerRemoved { .. } => "server.removed",
            Event::ServerClosed { .. } => "server.closed",
            Event::ChannelUpdated(_) => "channel.updated",
            Event::ChannelAdded(_) => "channel.added",
            Event::ChannelRemoved { .. } => "channel.removed",
            Event::MembersChanged { .. } => "members.changed",
            Event::JoinStatus(_) => "join.status",
            Event::BlocksChanged { .. } => "blocks.changed",
            Event::UpdateReady(_) => "update.ready",
            Event::UpdateProgress { .. } => "update.progress",
            Event::UpdateRequired(_) => "update.required",
            Event::UpdateHold { .. } => "update.hold",
            Event::UpdateInstalled { .. } => "update.installed",
            Event::UpdateRolledBack { .. } => "update.rolledBack",
            Event::Notice { .. } => "notice",
            Event::MessageAdded(_) => "message.added",
            Event::MessageUpdated(_) => "message.updated",
            Event::CallState(_) => "call.state",
            Event::CallSignal { .. } => "call.signal",
            Event::VoiceFrame { .. } => "voice.frame",
            Event::VoiceRooms { .. } => "voice.rooms",
            Event::Typing { .. } => "typing",
            Event::ReportReceived { .. } => "report.received",
            Event::ReportStatus { .. } => "report.status",
            Event::MemberRelayChanged(_) => "memberRelay.changed",
            Event::ServerRestoreChanged(_) => "serverRestore.changed",
            Event::DeviceLinkState(_) => "deviceLink.state",
            Event::DeviceAdded { .. } => "account.deviceAdded",
            Event::RelayHealthChanged { .. } => "relayHealth.changed",
        })
        .collect()
}

/// Says "renewed" on every change, to check the notice is wired.
struct RenewingCipher(std::sync::Mutex<Vec<BTreeSet<PublicKey>>>);

impl GroupCipher for RenewingCipher {
    fn membership_changed(&self, _: ServerId, members: &BTreeSet<PublicKey>) -> CipherOutcome {
        self.0.lock().unwrap().push(members.clone());
        CipherOutcome::Renewed
    }
}

#[test]
fn create_identity_server_grant_kick() {
    let world = World::new();
    let cipher = Arc::new(RenewingCipher(Default::default()));
    let owner = world.peer_with(Arc::new(MemoryStore::new()), None, cipher.clone());
    let alice = world.peer();
    let bob = world.peer();

    // Sign-up: progress events, then the gate.
    let created = owner.core.create_identity(adult()).unwrap();
    assert_eq!(created.words.len(), 12);
    assert!(!created.identity.recovery_checked);
    assert_eq!(names(&owner.events.take()), ["identity.progress"; 4]);
    assert_eq!(
        owner.core.create_server("Team", AgeRestriction::None).unwrap_err().code,
        ErrorCode::RecoveryCheckRequired
    );
    assert_eq!(answer(&owner, &created.words, &[]).1.unwrap(), RecoveryCheckResult::passed());
    assert!(owner.core.get_identity().unwrap().unwrap().recovery_checked);

    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    assert_eq!(server.owner_id, created.identity.id);
    assert!(server.invite_link.starts_with("mvs://join/"));
    // Named in the creator's language (Hebrew here), as stored (UX-04).
    assert_eq!(owner.core.list_channels(&server.id).unwrap()[0].name, "כללי");

    let alice_id = sign_up(&alice, "Alice").id;
    let bob_id = sign_up(&bob, "Bob").id;
    for peer in [&alice, &bob] {
        peer.events.take();
        let first = peer.core.join_server(&server.invite_link).unwrap();
        assert!(matches!(first, JoinStatus::Searching { .. }));
        let events = peer.events.take();
        assert_eq!(names(&events), ["join.status", "server.added", "join.status"]);
        assert!(
            matches!(&events[2], Event::JoinStatus(JoinStatus::Joined { server_id, .. }) if *server_id == server.id)
        );
    }

    owner.core.sync_now().unwrap();
    let members = owner.core.list_members(&server.id).unwrap();
    assert_eq!(members.len(), 3);
    assert_eq!(members[0].role, Role::Owner);
    assert!(members.iter().any(|m| m.id == bob_id && m.display_name == "Bob"));

    // A member can't kick; a moderator can kick a member, not the owner.
    // A refused action is never sent.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let sent = world.network.fetch(server_key).len();
    assert_eq!(
        alice.core.kick_member(&server.id, &bob_id).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(world.network.fetch(server_key).len(), sent);
    assert_eq!(
        alice.core.grant_role(&server.id, &bob_id, Role::Moderator).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    owner.core.grant_role(&server.id, &alice_id, Role::Moderator).unwrap();
    alice.core.sync_now().unwrap();
    assert_eq!(
        alice.core.kick_member(&server.id, &server.owner_id).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    alice.core.kick_member(&server.id, &bob_id).unwrap();

    // Bob learns he was removed; the owner sees two members.
    bob.events.take();
    bob.core.sync_now().unwrap();
    assert_eq!(names(&bob.events.take()), ["server.removed"]);
    assert!(bob.core.list_servers().unwrap().is_empty());
    assert_eq!(bob.core.list_members(&server.id).unwrap_err().code, ErrorCode::NotFound);
    assert!(matches!(
        bob.core.join_server(&server.invite_link).unwrap(),
        JoinStatus::Searching { .. }
    ));
    assert!(matches!(
        bob.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Removed { .. }))
    ));
    assert!(bob.core.list_servers().unwrap().is_empty(), "removed: nothing joined");

    owner.core.sync_now().unwrap();
    let ids: Vec<String> =
        owner.core.list_members(&server.id).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, [server.owner_id.clone(), alice_id.clone()]);

    // The owner's own kick reaches the group cipher, and the UI gets a notice.
    owner.core.sync_now().unwrap();
    owner.events.take();
    let dave = world.peer();
    let dave_id = sign_up(&dave, "Dave").id;
    dave.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.events.take();
    owner.core.kick_member(&server.id, &dave_id).unwrap();
    // This stand-in cipher never says a key is held, so no rotation and no
    // notice here; the real re-key is in `a_kick_re_keys_the_channel`.
    assert_eq!(names(&owner.events.take()), ["members.changed"]);
    let last = cipher.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.len(), 2);
}

#[test]
fn a_genesis_must_belong_to_its_server_id() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let real = owner.core.create_server("Real", AgeRestriction::None).unwrap();

    // Someone else can't even sign a genesis for the real server's ID
    // (`records` binds the ID to the owner's key).
    let mallory = SigningKey::from_bytes(&[5; 32]);
    let real_id = ServerId::from_bytes(hex::decode(&real.id).unwrap().try_into().unwrap());
    let stolen = Draft {
        server: real_id,
        scope: Scope::Control,
        seq: 0,
        deps: vec![],
        auth_deps: vec![],
        ts: 1,
        kind: Kind::Genesis,
        body: [[0u8; 16].as_slice(), br#"{"v":1,"name":"Fake","ageRestriction":"none"}"#].concat(),
    }
    .sign(&mallory);
    assert!(stolen.is_err());

    // Records for a server ID nobody wrote a genesis for.
    let forged_id = ServerId::from_bytes([9; 32]);
    let orphan = authority::sign_control(
        &mallory,
        forged_id,
        0,
        vec![],
        1,
        &authority::Action::Post { text: "hi".into() },
    )
    .unwrap();
    world.network.publish(&orphan);

    let joiner = world.peer();
    sign_up(&joiner, "Joiner");
    let link = format!(
        "mvs://join/{}/{}/{}",
        hex::encode(forged_id.as_bytes()),
        "00".repeat(32),
        "00".repeat(32)
    );
    joiner.core.join_server(&link).unwrap();
    assert!(matches!(
        joiner.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Invalid { .. }))
    ));
    assert_eq!(joiner.core.list_servers().unwrap().len(), 0);

    // Unknown server, and a link that isn't one.
    joiner
        .core
        .join_server(&format!(
            "mvs://join/{}/{}/{}",
            "ab".repeat(32),
            "00".repeat(32),
            "00".repeat(32)
        ))
        .unwrap();
    assert!(matches!(
        joiner.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::NobodyOnline { .. }))
    ));
    assert!(matches!(
        joiner.core.join_server("https://example.com").unwrap(),
        JoinStatus::Invalid { .. }
    ));
    assert_eq!(real.name, "Real");
}

#[test]
fn hostile_server_records_are_refused() {
    let world = World::new();
    let joiner = world.peer();
    sign_up(&joiner, "Joiner");
    let mallory = SigningKey::from_bytes(&[6; 32]);

    // A real genesis whose metadata isn't ours: garbage, wrong version, huge seq.
    for metadata in [&b"\xff\xfe"[..], br#"{"v":2,"name":"x","ageRestriction":"none"}"#, b""] {
        let genesis =
            authority::sign_genesis(&mallory, [metadata.len() as u8; 16], 1, metadata).unwrap();
        world.network.publish(&genesis);
        let link = format!(
            "mvs://join/{}/{}/{}",
            hex::encode(genesis.server().as_bytes()),
            "00".repeat(32),
            "00".repeat(32)
        );
        joiner.core.join_server(&link).unwrap();
        assert!(matches!(
            joiner.events.take().last(),
            Some(Event::JoinStatus(JoinStatus::Invalid { .. }))
        ));
    }

    // A stranger's post with the largest seq and a body that isn't a join:
    // stored, harmless, and not a member.
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("S", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let heads: Vec<_> = world.network.fetch(server_key).iter().map(|r| r.id()).collect();
    let me = SigningKey::from_bytes(&[7; 32]);
    let post = authority::sign_control(
        &me,
        server_key,
        u64::MAX,
        heads,
        1,
        &authority::Action::Post { text: "{not json".into() },
    )
    .unwrap();
    world.network.publish(&post);
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.list_members(&server.id).unwrap().len(), 1);

    // A real server with an invite ID it never issued: the join is refused,
    // nothing is stored or sent.
    let sent = world.network.fetch(server_key).len();
    let bogus = format!("mvs://join/{}/{}/{}", server.id, "11".repeat(32), "00".repeat(32));
    joiner.core.join_server(&bogus).unwrap();
    assert!(matches!(
        joiner.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Invalid { .. }))
    ));
    assert_eq!(world.network.fetch(server_key).len(), sent);
    assert!(joiner.core.list_servers().unwrap().is_empty());

    // Names: empty and too long are refused.
    for name in ["   ".to_owned(), "x".repeat(101)] {
        assert_eq!(
            owner.core.create_server(&name, AgeRestriction::None).unwrap_err().code,
            ErrorCode::BadRequest
        );
    }
}

/// A record whose deps never arrive is neither a head nor stored, so it
/// can't freeze our own control actions (review of #18).
#[test]
fn an_orphan_does_not_block_control_actions() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let member = world.peer();
    let member_id = sign_up(&member, "Member").id;
    let server = owner.core.create_server("S", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());

    // Orphans in the network before a join and after it.
    let mallory = SigningKey::from_bytes(&[8; 32]);
    let orphan = |seq: u64| {
        authority::sign_control(
            &mallory,
            server_key,
            seq,
            vec![records::RecordId::from_bytes([seq as u8 + 1; 32])],
            1,
            &authority::Action::Post { text: "x".into() },
        )
        .unwrap()
    };
    world.network.publish(&orphan(0));
    member.core.join_server(&server.invite_link).unwrap();
    assert_eq!(member.core.list_servers().unwrap().len(), 1);
    world.network.publish(&orphan(1));
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.list_members(&server.id).unwrap().len(), 2);

    owner.core.grant_role(&server.id, &member_id, Role::Moderator).unwrap();
    owner.core.kick_member(&server.id, &member_id).unwrap();
    assert_eq!(owner.core.list_members(&server.id).unwrap().len(), 1);
}

/// The words leave the core only until the check passes, then never again,
/// not even after a restart (security review of #18).
#[test]
fn recovery_words_only_until_the_check_passes() {
    let world = World::new();
    let secrets = Arc::new(MemoryStore::new());
    let dir = std::env::temp_dir().join(format!("mvs-api-words-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.db");
    let _ = std::fs::remove_file(&db);
    let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));

    let created = peer.core.create_identity(adult()).unwrap();
    assert_eq!(peer.core.get_recovery_words().unwrap(), created.words);
    let (_, result) = answer(&peer, &created.words, &[0]);
    assert!(!result.unwrap().ok);
    assert_eq!(peer.core.get_recovery_words().unwrap(), created.words);

    // Before the check, a restart still hands them out.
    drop(peer);
    let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
    assert_eq!(peer.core.get_recovery_words().unwrap(), created.words);

    let (positions, result) = answer(&peer, &created.words, &[]);
    assert!(result.unwrap().ok);
    assert_eq!(peer.core.get_recovery_words().unwrap_err().code, ErrorCode::NotAllowed);
    assert_eq!(peer.core.get_recovery_challenge().unwrap_err().code, ErrorCode::NotAllowed);
    let again: BTreeMap<usize, String> =
        positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert_eq!(peer.core.check_recovery_words(again).unwrap_err().code, ErrorCode::NotAllowed);

    drop(peer);
    let peer = world.peer_with(secrets, Some(db), Arc::new(PendingGroupKeys));
    assert!(peer.core.get_identity().unwrap().unwrap().recovery_checked);
    assert_eq!(peer.core.get_recovery_words().unwrap_err().code, ErrorCode::NotAllowed);
    drop(peer);
    let _ = std::fs::remove_dir_all(&dir);
}

/// B19 §6 / #31: a stable challenge of 3 positions, only its positions
/// accepted, the wrong ones reported, burned on the 5th failure (which
/// itself rejects), across a restart, until getRecoveryWords lifts it.
#[test]
fn the_recovery_challenge_burns_after_five_failures() {
    let world = World::new();
    let secrets = Arc::new(MemoryStore::new());
    let dir = std::env::temp_dir().join(format!("mvs-api-challenge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.db");
    let _ = std::fs::remove_file(&db);
    let open = || world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
    let peer = open();
    assert_eq!(peer.core.get_recovery_challenge().unwrap_err().code, ErrorCode::NotFound);
    let words = peer.core.create_identity(adult()).unwrap().words;

    let first = peer.core.get_recovery_challenge().unwrap().positions;
    assert_eq!(first.len(), CHALLENGE_POSITIONS);
    assert!(first.windows(2).all(|w| w[0] < w[1]) && first.iter().all(|p| (1..=12).contains(p)));
    assert_eq!(peer.core.get_recovery_challenge().unwrap().positions, first);

    // Other positions (or some missing): not-allowed, and not a failure.
    let other: BTreeMap<usize, String> = (1..=12)
        .filter(|p| !first.contains(p))
        .take(3)
        .map(|p| (p, words[p - 1].clone()))
        .collect();
    let fewer: BTreeMap<usize, String> = [(first[0], words[first[0] - 1].clone())].into();
    for answers in [other, fewer, BTreeMap::new()] {
        assert_eq!(
            peer.core.check_recovery_words(answers).unwrap_err().code,
            ErrorCode::NotAllowed
        );
    }

    // Four failures report the wrong positions; a restart keeps the count.
    for _ in 1..MAX_CHECK_FAILURES {
        let (positions, result) = answer(&peer, &words, &[0, 2]);
        assert_eq!(positions, first);
        assert_eq!(result.unwrap(), RecoveryCheckResult::wrong(vec![first[0], first[2]]));
    }
    drop(peer);
    let peer = open();
    assert_eq!(peer.core.get_recovery_challenge().unwrap().positions, first);
    // The fifth burns it and itself rejects; so does everything after.
    let (_, result) = answer(&peer, &words, &[1]);
    assert_eq!(result.unwrap_err().code, ErrorCode::TooManyAttempts);
    assert_eq!(peer.core.get_recovery_challenge().unwrap_err().code, ErrorCode::TooManyAttempts);
    let right: BTreeMap<usize, String> = first.iter().map(|p| (*p, words[p - 1].clone())).collect();
    assert_eq!(peer.core.check_recovery_words(right).unwrap_err().code, ErrorCode::TooManyAttempts);
    assert!(!peer.core.get_identity().unwrap().unwrap().recovery_checked);

    // Still burned after a restart, until the words are shown again.
    drop(peer);
    let peer = open();
    assert_eq!(peer.core.get_recovery_challenge().unwrap_err().code, ErrorCode::TooManyAttempts);
    assert_eq!(peer.core.get_recovery_words().unwrap(), words);
    let (_, result) = answer(&peer, &words, &[]);
    assert_eq!(result.unwrap(), RecoveryCheckResult::passed());
    assert!(peer.core.get_identity().unwrap().unwrap().recovery_checked);
    drop(peer);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_fields_are_capped() {
    let world = World::new();
    let peer = world.peer();
    sign_up(&peer, "Me");
    let input = |name: &str, bio: Option<String>, avatar: Option<&str>| ProfileInput {
        display_name: name.into(),
        bio,
        avatar_data_url: avatar.map(String::from),
        avatar_small: None,
        color: None,
    };
    let ok = [
        input("נועה", Some("שורה\nשורה".into()), Some("data:image/png;base64,iVBORw0KGgo=")),
        input("x", None, Some("data:image/webp;base64,UklGRg==")),
    ];
    for profile in ok {
        peer.core.update_profile(profile).unwrap();
    }
    let svg = "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=";
    let bad = [
        input("   ", None, None),
        input(&"x".repeat(129), None, None),
        input("x", Some("y".repeat(1501)), None),
        input("x", Some("\n".repeat(9)), None),
        input("x", None, Some(svg)),
        input("x", None, Some("data:image/png,raw")),
        input("x", None, Some("data:image/png;base64,<script>")),
        input("x", None, Some("https://example.com/a.png")),
        input("x", None, Some(&format!("data:image/png;base64,{}", "A".repeat(700_000)))),
    ];
    for profile in bad {
        assert_eq!(peer.core.update_profile(profile).unwrap_err().code, ErrorCode::BadRequest);
    }
    assert_eq!(peer.core.get_identity().unwrap().unwrap().display_name, "x");
}

#[test]
fn age_restricted_server_blocks_minors() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Adults", AgeRestriction::Eighteen).unwrap();

    let teen = world.peer();
    teen.core
        .create_identity(NewIdentityInput {
            locale: Locale::He,
            country: "IL".into(),
            // 17 on 2026-11-03.
            birth_date: "2008-11-04".into(),
        })
        .unwrap();
    teen.events.take();
    teen.core.join_server(&server.invite_link).unwrap();
    assert!(matches!(
        teen.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::AgeBlocked { required: AgeRestriction::Eighteen, .. }))
    ));
    assert!(teen.core.list_servers().unwrap().is_empty());
}

#[test]
fn state_survives_a_restart_and_the_profile_is_sealed() {
    let dir = std::env::temp_dir().join(format!("mvs-api-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.sqlite");
    let _ = std::fs::remove_file(&db);
    let secrets = Arc::new(MemoryStore::new());
    let world = World::new();

    let (me, server) = {
        let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
        let me = sign_up(&peer, "Persistent");
        (me, peer.core.create_server("Kept", AgeRestriction::None).unwrap())
    };

    let peer = world.peer_with(secrets, Some(db.clone()), Arc::new(PendingGroupKeys));
    let again = peer.core.get_identity().unwrap().unwrap();
    assert_eq!(again, me);
    assert_eq!(again.birth_date, "1990-05-01");
    assert_eq!(peer.core.list_servers().unwrap(), [server]);
    drop(peer);

    let bytes = std::fs::read(&db).unwrap();
    // The birth date never leaves the sealed profile. (The display name is
    // in the clear on purpose: it is in the join post members read.)
    assert!(!contains(&bytes, b"1990-05-01"), "birth date stored in the clear");
    assert!(contains(&bytes, b"Persistent"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn restore_and_identity_rules() {
    let world = World::new();
    let peer = world.peer();
    let err = peer.core.restore_identity(vec!["legal".into(); 11]).unwrap_err();
    assert_eq!(err, CoreError { code: ErrorCode::InvalidWords, positions: Some(vec![]), servers: None });
    let words: Vec<String> = LEGAL.split(' ').map(String::from).collect();
    let restored = peer.core.restore_identity(words.clone()).unwrap();
    assert!(restored.recovery_checked);
    // Restoring passes the check, so the words are never handed out again.
    assert_eq!(peer.core.get_recovery_words().unwrap_err().code, ErrorCode::NotAllowed);
    assert_eq!(peer.core.create_identity(adult()).unwrap_err().code, ErrorCode::NotAllowed);
    assert_eq!(peer.core.restore_identity(words).unwrap_err().code, ErrorCode::NotAllowed);
    // A restored identity may create a server straight away.
    peer.core.create_server("Mine", AgeRestriction::None).unwrap();
}

#[test]
fn dispatcher_errors() {
    let world = World::new();
    let peer = world.peer();
    let error = |request: &str| -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&peer.core.handle(request)).unwrap()["error"]
            ["code"]
            .clone()
    };
    assert_eq!(error("not json"), "bad-request");
    assert_eq!(error(r#"{"cmd":"nope"}"#), "bad-request");
    assert_eq!(error(r#"{"cmd":"listChannels","args":{}}"#), "bad-request");
    assert_eq!(error(r#"{"cmd":"listChannels","args":{"serverId":"zz"}}"#), "not-found");
    for cmd in NOT_YET {
        assert_eq!(error(&format!(r#"{{"cmd":"{cmd}","args":{{}}}}"#)), "not-implemented");
    }
    assert_eq!(peer.core.handle(r#"{"cmd":"getIdentity"}"#), r#"{"ok":null}"#);
    let info: serde_json::Value =
        serde_json::from_str(&peer.core.handle(r#"{"cmd":"getAppInfo"}"#)).unwrap();
    assert_eq!(
        info["ok"],
        // `updateRequired` is always present: `null` unless a required
        // update is pending (the contract #586 reads); `updateHold` too,
        // `null` unless the launch gate holds.
        serde_json::json!({ "version": "0.1.0-alpha", "updateChannel": "stable", "relayOnly": false, "updateRequired": null, "updateHold": null, "updateLastVerifiedAt": null })
    );
    // A bad argument is a bad request, not a change.
    assert_eq!(error(r#"{"cmd":"setRelayOnly","args":{"on":"yes"}}"#), "bad-request");
    assert!(!peer.core.get_app_info().unwrap().relay_only);
    peer.core.handle(r#"{"cmd":"setUpdateChannel","args":{"channel":"beta"}}"#);
    assert_eq!(peer.core.get_app_info().unwrap().update_channel, UpdateChannel::Beta);
}

#[test]
fn diagnostics_hold_no_secrets() {
    let world = World::new();
    let peer = world.peer();
    // A fixed phrase: a random one could hold "alpha", which the version has.
    let words: Vec<String> = LEGAL.split(' ').map(String::from).collect();
    peer.core.restore_identity(words.clone()).unwrap();
    peer.core
        .update_profile(ProfileInput {
            display_name: "Secret Name".into(),
            bio: None,
            avatar_data_url: None,
            avatar_small: None,
            color: None,
        })
        .unwrap();
    let report = peer.core.export_diagnostics().unwrap();
    assert!(!report.contains("Secret Name"));
    for word in words {
        assert!(!report.split(|c: char| !c.is_ascii_alphabetic()).any(|t| t == word), "{word}");
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Encrypted chat in process (the relay version is tests/two_peers.rs).
#[test]
fn members_chat_through_the_group_cipher() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    // Locked ciphers: the core unlocks them when the identity is restored.
    let spy = Arc::new(Spy::new());
    let open = |words: &str, name: &str, cipher: Arc<dyn GroupCipher>| {
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner", spy.clone());
    let guest = open(LEGAL, "Guest", Arc::new(GroupKeysCipher::locked()));
    let server = owner.core.create_server("Chat", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;

    // The owner's sync saw the join and keyed the channel for both (a plain
    // member writing first: `a_joiner_can_write_first_once_the_owner_syncs`).
    guest.core.sync_now().unwrap();
    // Bad input, and replies (not yet).
    assert_eq!(
        owner.core.send_message(&channel, "  ", None).unwrap_err().code,
        ErrorCode::BadRequest
    );
    assert_eq!(
        owner.core.send_message(&channel, "x", Some("ab")).unwrap_err().code,
        ErrorCode::NotImplemented
    );
    assert_eq!(owner.core.get_message_count("nope").unwrap_err().code, ErrorCode::NotFound);

    owner.events.take();
    let sent = owner.core.send_message(&channel, "שלום", None).unwrap();
    assert_eq!((sent.index, sent.send_state), (0, Some(SendState::Sent)));
    assert_eq!(names(&owner.events.take()), ["message.added"]);

    guest.core.sync_now().unwrap();
    let got = guest.core.get_messages(&channel, 0, 10).unwrap();
    assert_eq!(got.messages.len(), 1);
    assert_eq!((got.messages[0].body.as_str(), got.messages[0].send_state), ("שלום", None));
    guest.core.send_message(&channel, "hi", None).unwrap();

    owner.core.sync_now().unwrap();
    let bodies: Vec<String> = owner
        .core
        .get_messages(&channel, 0, 10)
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(bodies, ["שלום", "hi"]);
    let page = owner.core.get_messages(&channel, 1, 99).unwrap();
    assert_eq!((page.start, page.messages.len(), page.messages[0].index), (1, 1, 1));

    // App lock: nothing opens; after unlock the stored rotations are
    // replayed and the old messages open again.
    owner.core.lock_keys();
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 0);
    owner.core.unlock_keys();
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 2);

    // A valid rotation and message for a channel authority doesn't know:
    // stored, never handed to the cipher, never shown.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let key = identity::RecoveryPhrase::parse(OWNER_WORDS).unwrap().identity();
    let control: Vec<_> = world
        .network
        .fetch(server_key)
        .iter()
        .filter(|r| r.scope() == Scope::Control)
        .map(|r| r.id())
        .collect();
    let unknown = records::ChannelId::from_bytes([0xee; 32]);
    // A real rotation part's body, so the record itself is valid.
    let part = world
        .network
        .fetch(server_key)
        .into_iter()
        .find(|r| r.kind() == Kind::KeyRotation)
        .expect("the owner rotated")
        .body()
        .to_vec();
    for (seq, kind, body) in [(0, Kind::KeyRotation, part), (1, Kind::Message, vec![1; 40])] {
        let record = Draft {
            server: server_key,
            scope: Scope::Channel(unknown),
            seq,
            deps: vec![],
            auth_deps: vec![*control.iter().max().unwrap()],
            ts: 1,
            kind,
            body,
        }
        .sign(key.signing_key())
        .unwrap_or_else(|e| panic!("{kind:?}: {e:?}"));
        world.network.publish(&record);
    }
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 2);
    assert!(
        !spy.channels.lock().unwrap().contains(&unknown),
        "an unknown channel reached the cipher"
    );
    assert!(spy.channels.lock().unwrap().contains(&records::ChannelId::from_bytes(
        hex::decode(&channel).unwrap().try_into().unwrap()
    )));
}

const OWNER_WORDS: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

/// The real cipher, recording every channel it is asked about.
struct Spy {
    inner: api::crypto::GroupKeysCipher,
    channels: std::sync::Mutex<BTreeSet<records::ChannelId>>,
    /// When set, `rotate` fails (a re-key that can't happen).
    fail_rotate: std::sync::atomic::AtomicBool,
    /// When set, what opens opens as untrusted (a rotation authority
    /// doesn't accept, #21).
    distrust: std::sync::atomic::AtomicBool,
}

impl Spy {
    fn new() -> Spy {
        Spy {
            inner: api::crypto::GroupKeysCipher::locked(),
            channels: Default::default(),
            fail_rotate: Default::default(),
            distrust: Default::default(),
        }
    }

    fn saw(&self, channel: records::ChannelId) {
        self.channels.lock().unwrap().insert(channel);
    }
}

impl GroupCipher for Spy {
    fn membership_changed(&self, server: ServerId, members: &BTreeSet<PublicKey>) -> CipherOutcome {
        self.inner.membership_changed(server, members)
    }
    fn encrypt(
        &self,
        s: ServerId,
        c: records::ChannelId,
        p: &[u8],
    ) -> Result<Vec<u8>, CipherError> {
        self.saw(c);
        self.inner.encrypt(s, c, p)
    }
    fn decrypt(
        &self,
        s: ServerId,
        c: records::ChannelId,
        a: PublicKey,
        b: &[u8],
    ) -> Result<Opened, CipherError> {
        self.saw(c);
        let opened = self.inner.decrypt(s, c, a, b)?;
        let distrust = self.distrust.load(std::sync::atomic::Ordering::SeqCst);
        Ok(Opened { accepted: opened.accepted && !distrust, ..opened })
    }
    fn apply_rotation(&self, r: &records::Record) -> Result<Vec<records::RecordId>, CipherError> {
        if let Scope::Channel(c) = r.scope() {
            self.saw(c);
        }
        self.inner.apply_rotation(r)
    }
    fn set_accepted(&self, s: ServerId, ids: &BTreeSet<records::RecordId>) {
        self.inner.set_accepted(s, ids)
    }
    fn set_channels(&self, s: ServerId, channels: &BTreeSet<records::ChannelId>) {
        channels.iter().for_each(|c| self.saw(*c));
        self.inner.set_channels(s, channels)
    }
    fn unlock(&self, secret: Arc<groupkeys::MemberSecret>) {
        self.inner.unlock(secret)
    }
    fn lock(&self) {
        self.inner.lock()
    }
    fn rotate(
        &self,
        s: ServerId,
        c: records::ChannelId,
        m: &BTreeSet<PublicKey>,
    ) -> Result<Vec<Vec<u8>>, CipherError> {
        self.saw(c);
        if self.fail_rotate.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CipherError::Rejected);
        }
        self.inner.rotate(s, c, m)
    }
}

fn notices(peer: &Peer) -> Vec<NoticeKind> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::Notice { kind, .. } => Some(kind),
            _ => None,
        })
        .collect()
}

/// The notices as a set (TL N1 on #717): their order within one command
/// or round is not part of the contract.
fn notice_set(peer: &Peer) -> Vec<String> {
    notice_set_of(&notices(peer))
}

fn notice_set_of(kinds: &[NoticeKind]) -> Vec<String> {
    let mut set: Vec<String> = kinds.iter().map(|k| format!("{k:?}")).collect();
    set.sort();
    set
}

/// M2: a kick re-keys the channel, so the kicked member can't read what
/// comes next and the others can still write. A kick nobody re-keyed for
/// is re-keyed by the next moderator who reads it; a plain member is told
/// it waits for one.
#[test]
fn a_kick_re_keys_the_channel() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let open = |words: &str, name: &str, cipher: Arc<GroupKeysCipher>| {
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner", Arc::new(GroupKeysCipher::locked()));
    let guest = open(LEGAL, "Guest", Arc::new(GroupKeysCipher::locked()));
    let carol_cipher = Arc::new(GroupKeysCipher::locked());
    let carol = open(
        "letter advice cage absurd amount doctor acoustic avoid letter advice cage above",
        "Carol",
        carol_cipher.clone(),
    );
    let dan = open(
        "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong",
        "Dan",
        Arc::new(GroupKeysCipher::locked()),
    );
    // A moderator whose build has no group encryption: its kick re-keys nothing.
    let moderator = world.peer();
    let moderator_id = sign_up(&moderator, "Mod").id;

    let server = owner.core.create_server("Kicks", AgeRestriction::None).unwrap();
    for peer in [&guest, &carol, &dan, &moderator] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &moderator_id, Role::Moderator).unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    owner.core.send_message(&channel, "before", None).unwrap();
    for peer in [&guest, &carol, &dan] {
        peer.core.sync_now().unwrap();
        assert_eq!(peer.core.get_message_count(&channel).unwrap(), 1);
    }

    // Our own kick: a fresh key at once.
    let carol_id = carol.core.get_identity().unwrap().unwrap().id;
    owner.events.take();
    owner.core.kick_member(&server.id, &carol_id).unwrap();
    // T17-W1: the kick also rotates the sync secret, so new invite links.
    assert_eq!(notice_set(&owner), notice_set_of(&[NoticeKind::EncryptionRenewed, NoticeKind::InvitesReissued]));
    let after = owner.core.send_message(&channel, "after", None).unwrap();

    guest.core.sync_now().unwrap();
    assert_eq!(guest.core.get_message_count(&channel).unwrap(), 2);
    guest.core.send_message(&channel, "still here", None).unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 3);

    // Carol holds every record but nothing after her kick opens for her.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let held = world.network.fetch(server_key);
    for record in held.iter().filter(|r| r.kind() == Kind::KeyRotation) {
        let _ = carol_cipher.apply_rotation(record);
    }
    let rotations = held.iter().filter(|r| r.kind() == Kind::KeyRotation).map(|r| r.id()).collect();
    carol_cipher.set_accepted(server_key, &rotations);
    let after_record =
        held.iter().find(|r| hex::encode(r.id().as_bytes()) == after.id).expect("published");
    let Scope::Channel(ch) = after_record.scope() else { panic!("a channel record") };
    assert!(carol_cipher
        .decrypt(server_key, ch, after_record.author(), after_record.body())
        .is_err());
    carol.core.sync_now().unwrap();
    assert!(carol.core.list_servers().unwrap().is_empty());

    // A kick nobody re-keyed for (the moderator's build can't).
    let dan_id = dan.core.get_identity().unwrap().unwrap().id;
    moderator.core.sync_now().unwrap();
    moderator.core.kick_member(&server.id, &dan_id).unwrap();
    guest.events.take();
    guest.core.sync_now().unwrap();
    assert_eq!(notices(&guest), [NoticeKind::RekeyWaiting]);
    // No key until a moderator re-keys: held, not refused (sent below).
    let held = guest.core.send_message(&channel, "anyone?", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    assert!(held.id.starts_with(api::KEY_PENDING_PREFIX));
    // The owner reads the kick and re-keys; then the guest can write again.
    owner.events.take();
    owner.core.sync_now().unwrap();
    // T17-W1: as a rotator the owner also rotates the sync secret for it.
    assert_eq!(notice_set(&owner), notice_set_of(&[NoticeKind::InvitesReissued, NoticeKind::EncryptionRenewed]));
    guest.core.sync_now().unwrap();
    guest.core.send_message(&channel, "back", None).unwrap();
    owner.core.sync_now().unwrap();
    let bodies: Vec<String> = owner
        .core
        .get_messages(&channel, 0, 10)
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(bodies, ["before", "after", "still here", "anyone?", "back"]);
}

/// Edits (author only), deletes (author, or a higher rank) as tombstones that
/// keep their place, and retry (same record, mine only), all judged by
/// authority before anything is stored or sent.
#[test]
fn edit_delete_and_retry_messages() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let open = |words: &str, name: &str| {
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner");
    let guest = open(LEGAL, "Guest");
    let server = owner.core.create_server("Edits", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    let one = owner.core.send_message(&channel, "one", None).unwrap();
    guest.core.sync_now().unwrap();
    let two = guest.core.send_message(&channel, "two", None).unwrap();
    let sent = world
        .network
        .fetch(ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap()))
        .len();

    // The author edits; everyone sees the new text and when.
    guest.events.take();
    guest.core.edit_message(&two.id, "two, edited").unwrap();
    assert_eq!(names(&guest.events.take()), ["message.updated"]);
    owner.core.sync_now().unwrap();
    let got = owner.core.get_messages(&channel, 0, 10).unwrap().messages;
    assert_eq!(got[1].body, "two, edited");
    assert!(got[1].edited_at.is_some() && got[1].deleted.is_none());

    // Refused before anything is stored or sent: someone else's message, a
    // higher rank's message, bad input, an unknown ID.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let before = world.network.fetch(server_key).len();
    assert_eq!(before, sent + 1);
    assert_eq!(
        guest.core.edit_message(&one.id, "mine now").unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(guest.core.delete_message(&one.id).unwrap_err().code, ErrorCode::NotAllowed);
    assert_eq!(guest.core.edit_message(&two.id, " ").unwrap_err().code, ErrorCode::BadRequest);
    assert_eq!(guest.core.delete_message(&"ab".repeat(32)).unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(world.network.fetch(server_key).len(), before);

    // The owner outranks the guest: deleting leaves a tombstone in place.
    owner.core.delete_message(&two.id).unwrap();
    guest.core.sync_now().unwrap();
    assert_eq!(guest.core.get_message_count(&channel).unwrap(), 2);
    let got = guest.core.get_messages(&channel, 0, 10).unwrap().messages;
    assert_eq!((got[1].index, got[1].body.as_str(), got[1].deleted), (1, "", Some(true)));
    assert_eq!(got[0].body, "one");

    // Retry: my own message, the same record again; nobody else's; and
    // not a deleted one, pruned to its stub (B6-p), with nothing to send.
    assert_eq!(guest.core.retry_message(&two.id).unwrap_err().code, ErrorCode::NotAllowed);
    let three = guest.core.send_message(&channel, "three", None).unwrap();
    let held = world.network.fetch(server_key).len();
    guest.core.retry_message(&three.id).unwrap();
    assert_eq!(world.network.fetch(server_key).len(), held, "the same record, nothing new signed");
    assert_eq!(guest.core.retry_message(&one.id).unwrap_err().code, ErrorCode::NotAllowed);
    assert_eq!(guest.core.retry_message("nope").unwrap_err().code, ErrorCode::NotFound);
}

/// A re-key that fails after a kick fails closed: the kick still stands
/// (Ok), no `encryption-renewed` is claimed, sending stays blocked, and
/// sync carries on; the next send after the cause is gone re-keys.
#[test]
fn a_failed_re_key_fails_closed() {
    use api::crypto::GroupKeysCipher;
    use std::sync::atomic::Ordering;

    let world = World::new();
    let open = |words: &str, name: &str, cipher: Arc<dyn GroupCipher>| {
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let spy = Arc::new(Spy::new());
    let owner = open(OWNER_WORDS, "Owner", spy.clone());
    let guest = open(LEGAL, "Guest", Arc::new(GroupKeysCipher::locked()));
    let carol = open(
        "letter advice cage absurd amount doctor acoustic avoid letter advice cage above",
        "Carol",
        Arc::new(GroupKeysCipher::locked()),
    );
    let server = owner.core.create_server("Fails", AgeRestriction::None).unwrap();
    for peer in [&guest, &carol] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    owner.core.sync_now().unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    owner.core.send_message(&channel, "before", None).unwrap();

    spy.fail_rotate.store(true, Ordering::SeqCst);
    let carol_id = carol.core.get_identity().unwrap().unwrap().id;
    owner.events.take();
    owner.core.kick_member(&server.id, &carol_id).unwrap();
    let after_kick = notices(&owner);
    assert_eq!(after_kick, [NoticeKind::RekeyWaiting]);
    assert!(!after_kick.contains(&NoticeKind::EncryptionRenewed));
    assert_eq!(
        owner.core.send_message(&channel, "too soon", None).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    // Sync doesn't fail either.
    guest.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();

    // The cause gone, the next send re-keys and the guest reads it.
    spy.fail_rotate.store(false, Ordering::SeqCst);
    owner.core.send_message(&channel, "after", None).unwrap();
    guest.core.sync_now().unwrap();
    let bodies: Vec<String> = guest
        .core
        .get_messages(&channel, 0, 10)
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert_eq!(bodies, ["before", "after"]);
}

/// Sync announces what is new: `message.added` once per message,
/// `message.updated` when an edit or delete changes it; history already
/// there at the first sync isn't announced again.
#[test]
fn sync_announces_new_and_changed_messages_once() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let open = |words: &str, name: &str| {
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner");
    let guest = open(LEGAL, "Guest");
    let server = owner.core.create_server("News", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    let first = owner.core.send_message(&channel, "first", None).unwrap();
    guest.core.sync_now().unwrap();
    guest.events.take();

    let second = owner.core.send_message(&channel, "second", None).unwrap();
    guest.core.sync_now().unwrap();
    let added = |events: Vec<Event>| -> Vec<(String, String)> {
        events
            .into_iter()
            .filter_map(|e| match e {
                Event::MessageAdded(m) => Some(("added".into(), m.id)),
                Event::MessageUpdated(m) => Some(("updated".into(), m.id)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(added(guest.events.take()), [("added".into(), second.id.clone())]);
    guest.core.sync_now().unwrap();
    assert!(added(guest.events.take()).is_empty(), "nothing new, nothing announced");

    owner.core.edit_message(&first.id, "first!").unwrap();
    guest.core.sync_now().unwrap();
    assert_eq!(added(guest.events.take()), [("updated".into(), first.id.clone())]);

    // The owner's own send was announced by the command, not again by sync.
    owner.events.take();
    owner.core.sync_now().unwrap();
    assert!(added(owner.events.take()).is_empty());
}

/// Channels are authority's (`State.channels`, #113): #general from
/// `sign_new_server`, one the owner creates, and not one a member tries to.
#[test]
fn channels_come_from_channel_create_records() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let open = |words: &str, name: &str| {
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner");
    let guest = open(LEGAL, "Guest");
    let server = owner.core.create_server("Rooms", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let names = |peer: &Peer| -> Vec<String> {
        peer.core.list_channels(&server.id).unwrap().into_iter().map(|c| c.name).collect()
    };
    assert_eq!(names(&owner), ["general"]);

    // A ChannelCreate each: the owner's is accepted, the guest's isn't.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let heads = |w: &World| -> Vec<records::RecordId> {
        let mut ids: Vec<_> = w
            .network
            .fetch(server_key)
            .iter()
            .filter(|r| r.scope() == Scope::Control)
            .map(|r| r.id())
            .collect();
        ids.sort();
        ids
    };
    let create = |words: &str, seq: u64, id: u8, name: &str| {
        let key = identity::RecoveryPhrase::parse(words).unwrap().identity();
        let action = authority::Action::ChannelCreate {
            channel: records::ChannelId::from_bytes([id; 32]),
            adult: false,
            name: name.into(),
        };
        let mut deps = heads(&world);
        deps.truncate(records::MAX_DEPS);
        let record =
            authority::sign_control(key.signing_key(), server_key, seq, deps, 5, &action).unwrap();
        world.network.publish(&record);
    };
    create(OWNER_WORDS, 10, 0x51, "random");
    create(LEGAL, 10, 0x52, "guests-only");
    for peer in [&owner, &guest] {
        peer.core.sync_now().unwrap();
    }
    let mut got = names(&guest);
    got.sort();
    assert_eq!(got, ["general", "random"]);

    // The new channel works end to end; the refused one isn't a channel.
    let random = hex::encode([0x51; 32]);
    owner.core.send_message(&random, "in random", None).unwrap();
    guest.core.sync_now().unwrap();
    assert_eq!(guest.core.get_messages(&random, 0, 9).unwrap().messages[0].body, "in random");
    assert_eq!(
        guest.core.get_message_count(&hex::encode([0x52; 32])).unwrap_err().code,
        ErrorCode::NotFound
    );
}

/// #general is named in the creator's language when created, and keeps that
/// name for everyone after, whatever their own language.
#[test]
fn general_is_named_in_the_creators_language() {
    let world = World::new();
    let make = |locale: Locale| {
        let peer = world.peer();
        let input =
            NewIdentityInput { locale, country: "IL".into(), birth_date: "1990-05-01".into() };
        let words = peer.core.create_identity(input).unwrap().words;
        let positions = peer.core.get_recovery_challenge().unwrap().positions;
        let answers: BTreeMap<usize, String> =
            positions.iter().map(|p| (*p, words[p - 1].clone())).collect();
        assert!(peer.core.check_recovery_words(answers).unwrap().ok);
        let profile = ProfileInput { display_name: "X".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let hebrew = make(Locale::He);
    let english = make(Locale::En);
    let he_server = hebrew.core.create_server("א", AgeRestriction::None).unwrap();
    let en_server = english.core.create_server("A", AgeRestriction::None).unwrap();
    assert_eq!(hebrew.core.list_channels(&he_server.id).unwrap()[0].name, "כללי");
    assert_eq!(english.core.list_channels(&en_server.id).unwrap()[0].name, "general");
    // The English speaker joins the Hebrew server: the stored name stays.
    english.core.join_server(&he_server.invite_link).unwrap();
    assert_eq!(english.core.list_channels(&he_server.id).unwrap()[0].name, "כללי");
}

/// GAP-4: each server's sync secret is in its invite link, stored sealed
/// (never in the clear in the database), and the same after a restart.
#[test]
fn the_server_secret_is_sealed_and_kept() {
    let world = World::new();
    let secrets = Arc::new(MemoryStore::new());
    let dir = std::env::temp_dir().join(format!("mvs-api-secret-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.db");
    let _ = std::fs::remove_file(&db);
    let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
    sign_up(&peer, "Owner");
    let server = peer.core.create_server("Secret", AgeRestriction::None).unwrap();
    let parts: Vec<&str> =
        server.invite_link.trim_start_matches("mvs://join/").split('/').collect();
    assert_eq!(parts.len(), 3, "server, invite, secret");
    let secret = hex::decode(parts[2]).unwrap();
    assert_eq!(secret.len(), 32);
    drop(peer);

    let bytes = std::fs::read(&db).unwrap();
    assert!(!contains(&bytes, &secret), "the secret is in the db in the clear");
    assert!(!contains(&bytes, parts[2].as_bytes()), "the secret's hex is in the db");

    let peer = world.peer_with(secrets, Some(db), Arc::new(PendingGroupKeys));
    let again = peer.core.list_servers().unwrap().remove(0);
    assert_eq!(again.invite_link, server.invite_link);
    drop(peer);
    let _ = std::fs::remove_dir_all(&dir);
}

/// B6-p (the product lead's acceptance): after a delete or an edit, the
/// databases hold no ciphertext and no plaintext of the original or older
/// versions; what's shown is unchanged (edited text, tombstone).
#[test]
fn deletes_and_edits_prune_old_bodies_from_the_db() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let dir = std::env::temp_dir().join(format!("mvs-api-b6p-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = |words: &str, name: &str| {
        let db = dir.join(format!("{name}.db"));
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), Some(db.clone()), cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        (peer, db)
    };
    let (owner, owner_db) = open(OWNER_WORDS, "owner");
    let (guest, guest_db) = open(LEGAL, "guest");
    let server = owner.core.create_server("Prune", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let body_of = |id: &str| -> Vec<u8> {
        world
            .network
            .fetch(server_key)
            .into_iter()
            .find(|r| hex::encode(r.id().as_bytes()) == id)
            .expect("published")
            .body()
            .to_vec()
    };
    // Bodies to find later: the original and the first edit of `edited`,
    // the original of `gone`.
    let edited = owner.core.send_message(&channel, "PLAIN-original-edited", None).unwrap();
    let gone = owner.core.send_message(&channel, "PLAIN-original-gone", None).unwrap();
    owner.core.edit_message(&edited.id, "PLAIN-first-edit").unwrap();
    let first_edit = world
        .network
        .fetch(server_key)
        .into_iter()
        .filter(|r| r.kind() == Kind::MessageEdit)
        .map(|r| r.body().to_vec())
        .next()
        .unwrap();
    let mut old_bodies = vec![body_of(&edited.id), body_of(&gone.id), first_edit];
    owner.core.edit_message(&edited.id, "latest edit").unwrap();
    owner.core.delete_message(&gone.id).unwrap();
    for body in &mut old_bodies {
        body.truncate(64);
    }
    guest.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();

    // Shown: the latest edit, and a tombstone in place.
    for peer in [&owner, &guest] {
        let got = peer.core.get_messages(&channel, 0, 10).unwrap().messages;
        assert_eq!(got.len(), 2);
        let by_id = |id: &str| got.iter().find(|m| m.id == id).unwrap().clone();
        assert_eq!(by_id(&edited.id).body, "latest edit");
        assert!(by_id(&edited.id).edited_at.is_some());
        assert_eq!((by_id(&gone.id).body.as_str(), by_id(&gone.id).deleted), ("", Some(true)));
    }
    drop((owner, guest));

    for path in [&owner_db, &guest_db] {
        // The db and its WAL and rollback journal, if any.
        let mut bytes = std::fs::read(path).unwrap();
        for suffix in ["-wal", "-journal"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            bytes.extend(std::fs::read(side).unwrap_or_default());
        }
        let db = path;
        for body in &old_bodies {
            assert!(
                !contains(&bytes, body),
                "{}: an old ciphertext is still in the db",
                db.display()
            );
        }
        for text in ["PLAIN-original-edited", "PLAIN-original-gone", "PLAIN-first-edit"] {
            assert!(!contains(&bytes, text.as_bytes()), "{}: {text} is in the db", db.display());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #110, #116, #151: the owner's removed list and undoKick; 18+ channels
/// only for members whose age claim says 18+; names with bidi or zero-width
/// characters refused.
#[test]
fn removed_members_age_claims_and_clean_names() {
    let world = World::new();
    let born = |peer: &Peer, birth: &str, name: &str| -> String {
        let input =
            NewIdentityInput { locale: Locale::En, country: "IL".into(), birth_date: birth.into() };
        let words = peer.core.create_identity(input).unwrap().words;
        let positions = peer.core.get_recovery_challenge().unwrap().positions;
        let answers: BTreeMap<usize, String> =
            positions.iter().map(|p| (*p, words[p - 1].clone())).collect();
        assert!(peer.core.check_recovery_words(answers).unwrap().ok);
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap().id
    };
    let owner = world.peer();
    owner.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.core.update_profile(profile).unwrap();
    let adult = world.peer();
    let adult_id = born(&adult, "1990-05-01", "Adult");
    let minor = world.peer();
    born(&minor, "2014-01-01", "Minor");

    // B23: names others see are clean.
    let bidi = ProfileInput { display_name: "a\u{202E}b".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    assert_eq!(adult.core.update_profile(bidi).unwrap_err().code, ErrorCode::BadRequest);
    assert_eq!(
        owner.core.create_server("x\u{200B}y", AgeRestriction::None).unwrap_err().code,
        ErrorCode::BadRequest
    );

    let server = owner.core.create_server("Ages", AgeRestriction::None).unwrap();
    for peer in [&adult, &minor] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    // An 18+ channel by the owner.
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let mut deps: Vec<_> = world
        .network
        .fetch(server_key)
        .iter()
        .filter(|r| r.scope() == Scope::Control)
        .map(|r| r.id())
        .collect();
    deps.sort();
    let key = identity::RecoveryPhrase::parse(OWNER_WORDS).unwrap().identity();
    let night = records::ChannelId::from_bytes([0x18; 32]);
    let create =
        authority::Action::ChannelCreate { channel: night, adult: true, name: "night".into() };
    let record =
        authority::sign_control(key.signing_key(), server_key, 20, deps, 9, &create).unwrap();
    world.network.publish(&record);
    for peer in [&owner, &adult, &minor] {
        peer.core.sync_now().unwrap();
    }
    let names = |peer: &Peer| -> Vec<String> {
        let mut n: Vec<String> =
            peer.core.list_channels(&server.id).unwrap().into_iter().map(|c| c.name).collect();
        n.sort();
        n
    };
    assert_eq!(names(&adult), ["general", "night"]);
    assert_eq!(names(&minor), ["general"]);
    assert_eq!(
        minor.core.get_message_count(&hex::encode([0x18; 32])).unwrap_err().code,
        ErrorCode::NotFound
    );

    // Kick, the owner's removed list, undo, join again.
    owner.core.kick_member(&server.id, &adult_id).unwrap();
    let removed = owner.core.list_removed_members(&server.id).unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(
        (removed[0].id.as_str(), removed[0].display_name.as_str()),
        (adult_id.as_str(), "Adult")
    );
    assert!(removed[0].removed_at > 0);
    assert_eq!(
        minor.core.list_removed_members(&server.id).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(
        minor.core.undo_kick(&server.id, &adult_id).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    adult.core.sync_now().unwrap();
    assert!(adult.core.list_servers().unwrap().is_empty());
    // Joining again while removed: told so, nothing else, nothing joined.
    adult.events.take();
    adult.core.join_server(&server.invite_link).unwrap();
    let told: Vec<Event> = adult.events.take();
    assert!(matches!(told.last(), Some(Event::JoinStatus(JoinStatus::Removed { link })) if *link == server.invite_link));
    let wire = serde_json::to_value(told.last().unwrap()).unwrap();
    assert_eq!(wire["payload"], serde_json::json!({ "phase": "removed", "link": server.invite_link }));
    assert!(adult.core.list_servers().unwrap().is_empty());
    owner.core.undo_kick(&server.id, &adult_id).unwrap();
    assert!(owner.core.list_removed_members(&server.id).unwrap().is_empty());
    adult.core.join_server(&server.invite_link).unwrap();
    assert_eq!(adult.core.list_servers().unwrap().len(), 1);
}

/// A network that never reaches anyone: what it publishes stays `pending`,
/// or `received` once told so. For send states across a restart.
#[derive(Default)]
struct OfflineNet {
    states: std::sync::Mutex<BTreeMap<records::RecordId, SendState>>,
    received: std::sync::atomic::AtomicBool,
}

impl Network for OfflineNet {
    fn publish(&self, record: &records::Record) {
        self.states.lock().unwrap().entry(record.id()).or_insert(SendState::Pending);
    }

    fn fetch(&self, _: ServerId) -> Vec<records::Record> {
        Vec::new()
    }

    fn send_state(&self, id: records::RecordId) -> Option<SendState> {
        let state = *self.states.lock().unwrap().get(&id)?;
        Some(if self.received.load(std::sync::atomic::Ordering::SeqCst) {
            SendState::Received
        } else {
            state
        })
    }
}

/// The world as a joiner sees it: nothing, until the inviter comes online.
struct LateNet {
    world: Arc<LoopbackNetwork>,
    online: std::sync::atomic::AtomicBool,
}

impl Network for LateNet {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }

    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        if self.online.load(std::sync::atomic::Ordering::SeqCst) {
            self.world.fetch(server)
        } else {
            Vec::new()
        }
    }
}

/// v0.2.4 join hang (mitigation): a join that finds nobody online keeps
/// trying in the background, so it completes once the inviter comes
/// online, here 20 s later, without the user joining again.
#[test]
fn a_join_completes_when_the_inviter_comes_online_later() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Late", AgeRestriction::None).unwrap();
    let net = Arc::new(LateNet { world: world.network.clone(), online: Default::default() });
    let joiner =
        world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&joiner, "Joiner");
    joiner.events.take();

    let start = std::time::Instant::now();
    joiner.core.join_server(&server.invite_link).unwrap();
    assert!(matches!(
        joiner.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::NobodyOnline { .. }))
    ));
    let joined = |peer: &Peer| peer.core.list_servers().unwrap().iter().any(|s| s.id == server.id);
    let mut online = false;
    while !joined(&joiner) {
        assert!(start.elapsed() < std::time::Duration::from_secs(60), "the join never completed");
        if !online && start.elapsed() >= std::time::Duration::from_secs(20) {
            net.online.store(true, std::sync::atomic::Ordering::SeqCst);
            online = true;
        }
        // What the background sync loop does every `SYNC_EVERY`.
        joiner.core.sync_now().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(online, "joined before the inviter came online");
    assert!(joiner
        .events
        .take()
        .iter()
        .any(|e| matches!(e, Event::JoinStatus(JoinStatus::Joined { .. }))));

    // A cancelled join stops retrying: nothing more is announced.
    let other = owner.core.create_server("Other", AgeRestriction::None).unwrap();
    net.online.store(false, std::sync::atomic::Ordering::SeqCst);
    joiner.core.join_server(&other.invite_link).unwrap();
    joiner.core.cancel_join(&other.invite_link).unwrap();
    net.online.store(true, std::sync::atomic::Ordering::SeqCst);
    joiner.events.take();
    std::thread::sleep(api::JOIN_RETRY_FIRST + std::time::Duration::from_millis(200));
    joiner.core.sync_now().unwrap();
    assert!(!joined_other(&joiner, &other.id), "a cancelled join went on");
}

fn joined_other(peer: &Peer, id: &str) -> bool {
    peer.core.list_servers().unwrap().iter().any(|s| s.id == id)
}

/// B6: a message written offline is still `pending` after a restart (the
/// state is kept in the db), and a later `received` is kept too.
#[test]
fn send_states_survive_a_restart() {
    use api::crypto::GroupKeysCipher;

    let secrets = Arc::new(MemoryStore::new());
    let dir = std::env::temp_dir().join(format!("mvs-api-sendstate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = |net: Arc<OfflineNet>| {
        Core::open(
            Config { db_path: Some(dir.join("core.db")), app_version: "test".into() },
            Ports {
                secrets: secrets.clone(),
                network: net,
                events: Arc::new(CollectingSink::new()),
                clock: Arc::new(SystemClock),
                cipher: Arc::new(GroupKeysCipher::locked()),
            },
        )
        .unwrap()
    };
    let core = open(Arc::new(OfflineNet::default()));
    core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    core.update_profile(profile).unwrap();
    let server = core.create_server("Offline", AgeRestriction::None).unwrap();
    let channel = core.list_channels(&server.id).unwrap().remove(0).id;
    let sent = core.send_message(&channel, "written offline", None).unwrap();
    assert_eq!(sent.send_state, Some(SendState::Pending));
    drop(core);

    // A fresh network knows nothing of it: the db still says pending.
    let core = open(Arc::new(OfflineNet::default()));
    let got = core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(got[0].send_state, Some(SendState::Pending));
    drop(core);

    // A network that has it as received: stored, and kept after a restart.
    let net = Arc::new(OfflineNet::default());
    net.states.lock().unwrap().insert(
        records::RecordId::from_bytes(hex::decode(&sent.id).unwrap().try_into().unwrap()),
        SendState::Pending,
    );
    net.received.store(true, std::sync::atomic::Ordering::SeqCst);
    let core = open(net);
    assert_eq!(
        core.get_messages(&channel, 0, 9).unwrap().messages[0].send_state,
        Some(SendState::Received)
    );
    drop(core);
    let core = open(Arc::new(OfflineNet::default()));
    assert_eq!(
        core.get_messages(&channel, 0, 9).unwrap().messages[0].send_state,
        Some(SendState::Received)
    );
    drop(core);
    let _ = std::fs::remove_dir_all(&dir);
}

/// v0.3.0 smoke (QA): a joiner sends the moment the join resolves, before
/// the owner's re-key has reached it. The send waits for the key (the
/// owner's background sync makes it, the joiner's brings it in), and never
/// surfaces `not-allowed` to a legit member.
#[test]
fn a_joiners_first_send_right_after_the_join_succeeds() {
    use api::crypto::GroupKeysCipher;
    use std::sync::atomic::{AtomicBool, Ordering};

    let world = World::new();
    let open = |words: &str, name: &str| {
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner");
    let guest = open(LEGAL, "Guest");
    let server = owner.core.create_server("Instant", AgeRestriction::None).unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Both apps' background sync loops.
        for peer in [&owner, &guest] {
            let stop = &stop;
            scope.spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let _ = peer.core.sync_now();
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
        }
        guest.core.join_server(&server.invite_link).unwrap();
        assert!(guest.core.list_servers().unwrap().iter().any(|s| s.id == server.id));
        let channel = guest.core.list_channels(&server.id).unwrap().remove(0).id;
        let sent = guest.core.send_message(&channel, "typed at once", None);
        stop.store(true, Ordering::SeqCst);
        assert_eq!(sent.map(|m| m.body).map_err(|e| e.code), Ok("typed at once".to_owned()));
    });
}

/// #285 follow-up (tech lead): a send before the key comes returns at once
/// as `pending` with a provisional ID, is listed, and is sent by the sync
/// loop when the re-key arrives (`message.updated` with `replaces`).
#[test]
fn a_message_held_for_its_key_is_sent_when_the_key_comes() {
    let world = World::new();
    let owner = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    owner.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let guest = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    guest.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    let server = owner.core.create_server("Held", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    let channel = guest.core.list_channels(&server.id).unwrap().remove(0).id;

    // The owner hasn't read the join yet: no key. Held, not refused.
    guest.events.take();
    let held = guest.core.send_message(&channel, "before the key", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    assert!(held.id.starts_with(api::KEY_PENDING_PREFIX), "{}", held.id);
    assert!(guest.events.take().contains(&Event::MessageAdded(held.clone())));
    assert_eq!(guest.core.get_message_count(&channel).unwrap(), 1);
    assert_eq!(guest.core.get_messages(&channel, 0, 9).unwrap().messages, std::slice::from_ref(&held));
    // Still no key at the guest's next round: still held, nothing said.
    guest.core.sync_now().unwrap();
    assert!(!guest.events.take().iter().any(|e| matches!(e, Event::MessageUpdated(_))));

    // The owner's round re-keys; the guest's next round sends it.
    owner.core.sync_now().unwrap();
    guest.core.sync_now().unwrap();
    let sent: Vec<Message> = guest
        .events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::MessageUpdated(m) if m.replaces.is_some() => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "one replacement");
    assert_eq!(sent[0].replaces.as_deref(), Some(held.id.as_str()));
    assert_eq!((sent[0].body.as_str(), sent[0].send_state), ("before the key", Some(SendState::Sent)));
    assert!(!sent[0].id.starts_with(api::KEY_PENDING_PREFIX));
    let listed = guest.core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(listed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [sent[0].id.as_str()]);
    // The owner reads it.
    owner.core.sync_now().unwrap();
    let got = owner.core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(got.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["before the key"]);
}

/// A message held for its key that never gets it turns `failed` after
/// `KEY_PENDING_FOR` (`message.updated`, and `notice: rekey-waiting`).
#[test]
fn a_message_held_without_a_key_fails_after_two_minutes() {
    let world = World::new();
    let owner = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    owner.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let guest = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    guest.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    let server = owner.core.create_server("Silent", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    let channel = guest.core.list_channels(&server.id).unwrap().remove(0).id;
    let held = guest.core.send_message(&channel, "nobody keys me", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));

    // The owner never comes back. Two minutes pass.
    *world.clock.0.lock().unwrap() += api::KEY_PENDING_FOR.as_millis() as u64 + 1;
    guest.events.take();
    guest.core.sync_now().unwrap();
    let events = guest.events.take();
    let failed = Message { send_state: Some(SendState::Failed), ..held.clone() };
    assert!(events.contains(&Event::MessageUpdated(failed.clone())), "{events:?}");
    assert!(events.contains(&Event::Notice { kind: NoticeKind::RekeyWaiting, server_id: server.id.clone() }));
    assert_eq!(guest.core.get_messages(&channel, 0, 9).unwrap().messages, [failed]);
    // Said once, not every round.
    guest.core.sync_now().unwrap();
    assert!(!guest.events.take().iter().any(|e| matches!(e, Event::MessageUpdated(_))));

    // Discarded (sec-lead): gone from the list; its text with it.
    guest.core.discard_message(&held.id).unwrap();
    assert!(guest.core.get_messages(&channel, 0, 9).unwrap().messages.is_empty());
    assert_eq!(guest.core.discard_message(&held.id).unwrap_err().code, ErrorCode::NotFound);

    // Bounded: at most MAX_KEY_PENDING held at once per channel (the failed
    // one doesn't count); then the plain refusal.
    for i in 0..api::MAX_KEY_PENDING {
        let held = guest.core.send_message(&channel, &format!("held {i}"), None).unwrap();
        assert_eq!(held.send_state, Some(SendState::Pending));
    }
    assert_eq!(
        guest.core.send_message(&channel, "one too many", None).unwrap_err().code,
        ErrorCode::NotAllowed
    );

    // Failed ones are bounded too: they all fail; one more fails after
    // them; only the newest MAX_KEY_PENDING failed stay.
    *world.clock.0.lock().unwrap() += api::KEY_PENDING_FOR.as_millis() as u64 + 1;
    guest.core.sync_now().unwrap();
    let last = guest.core.send_message(&channel, "the newest", None).unwrap();
    *world.clock.0.lock().unwrap() += api::KEY_PENDING_FOR.as_millis() as u64 + 1;
    guest.core.sync_now().unwrap();
    let listed = guest.core.get_messages(&channel, 0, 999).unwrap().messages;
    assert_eq!(listed.len(), api::MAX_KEY_PENDING);
    assert!(listed.iter().all(|m| m.send_state == Some(SendState::Failed)));
    assert_eq!(listed.last().unwrap().id, last.id, "the newest kept");
    assert!(!listed.iter().any(|m| m.body == "held 0"), "the oldest dropped");
}

/// v0.2.0 smoke: a member who joins writes first, and the owner never
/// sends. The owner's sync sees the join and keys the channel for the new
/// member set, so the joiner can write (and the owner can read it).
#[test]
fn a_joiner_can_write_first_once_the_owner_syncs() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let open = |words: &str, name: &str| {
        let cipher = Arc::new(GroupKeysCipher::locked());
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = open(OWNER_WORDS, "Owner");
    let guest = open(LEGAL, "Guest");
    let server = owner.core.create_server("Smoke", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    guest.core.sync_now().unwrap();
    let channel = guest.core.list_channels(&server.id).unwrap().remove(0).id;
    guest.core.send_message(&channel, "hello from B", None).unwrap();
    owner.core.sync_now().unwrap();
    let got = owner.core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(got.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["hello from B"]);

    // A second joiner after a key exists gets it too.
    let third = open(
        "letter advice cage absurd amount doctor acoustic avoid letter advice cage above",
        "Third",
    );
    third.core.join_server(&server.invite_link).unwrap();
    // Join re-keys are batched (GAP-8): past the window, the next round keys C.
    *world.clock.0.lock().unwrap() += 31_000;
    owner.core.sync_now().unwrap();
    third.core.sync_now().unwrap();
    third.core.send_message(&channel, "hi from C", None).unwrap();
    guest.core.sync_now().unwrap();
    assert_eq!(guest.core.get_message_count(&channel).unwrap(), 2);
}

/// The join re-key fails closed too: a failed rotation gives
/// `rekey-waiting`, never `encryption-renewed`, and the joiner can't write.
#[test]
fn a_failed_join_re_key_fails_closed() {
    use api::crypto::GroupKeysCipher;
    use std::sync::atomic::Ordering;

    let world = World::new();
    let open = |words: &str, name: &str, cipher: Arc<dyn GroupCipher>| {
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, cipher);
        peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let spy = Arc::new(Spy::new());
    let owner = open(OWNER_WORDS, "Owner", spy.clone());
    let guest = open(LEGAL, "Guest", Arc::new(GroupKeysCipher::locked()));
    let server = owner.core.create_server("Closed", AgeRestriction::None).unwrap();
    spy.fail_rotate.store(true, Ordering::SeqCst);
    guest.core.join_server(&server.invite_link).unwrap();
    owner.events.take();
    owner.core.sync_now().unwrap();
    let got = notices(&owner);
    assert!(
        got.contains(&NoticeKind::RekeyWaiting) && !got.contains(&NoticeKind::EncryptionRenewed)
    );
    guest.core.sync_now().unwrap();
    let channel = guest.core.list_channels(&server.id).unwrap().remove(0).id;
    // Fails closed: nothing sealed or sent without the key; only held.
    let held = guest.core.send_message(&channel, "x", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    assert!(held.id.starts_with(api::KEY_PENDING_PREFIX));
}

/// A server, its owner (real cipher), and a counter of rotations (one
/// rotation's parts share their deps).
fn keyed_server(world: &World, name: &str) -> (Peer, ServerSummary, String) {
    use api::crypto::GroupKeysCipher;
    let owner =
        world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
    owner.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.core.update_profile(profile).unwrap();
    let server = owner.core.create_server(name, AgeRestriction::None).unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    (owner, server, channel)
}

fn rotations(world: &World, server: &ServerSummary) -> usize {
    let key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let mut seen = BTreeSet::new();
    for r in world.network.fetch(key).iter().filter(|r| r.kind() == Kind::KeyRotation) {
        seen.insert(r.deps().to_vec());
    }
    seen.len()
}

/// A member with the real cipher who joined `server` (the owner hasn't
/// synced yet).
fn joiner(world: &World, server: &ServerSummary, name: &str) -> Peer {
    use api::crypto::GroupKeysCipher;
    let peer =
        world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
    sign_up(&peer, name);
    peer.core.join_server(&server.invite_link).unwrap();
    peer
}

fn advance(world: &World, ms: u64) {
    *world.clock.0.lock().unwrap() += ms;
}

/// The security lead's token bucket for join re-keys (GAP-8): a burst of 3
/// re-keys at once; a 4th waits for the next token (due 15 s after the
/// first was spent) and shares that re-key with everyone who joined
/// meanwhile. The new key only: a joiner can't open what came before.
#[test]
fn join_re_keys_spend_a_token_bucket() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Bucket");
    owner.core.send_message(&channel, "before anyone joined", None).unwrap();
    // Over LM-2's 60 s slack: never re-sealed for a joiner.
    advance(&world, 61_000);

    // A burst of 3: each re-keyed at once, each can write at once.
    let mut first = Vec::new();
    for i in 0..3 {
        let before = rotations(&world, &server);
        let peer = joiner(&world, &server, &format!("J{i}"));
        advance(&world, 100);
        owner.core.sync_now().unwrap();
        assert_eq!(rotations(&world, &server), before + 1, "join {i} waited");
        peer.core.sync_now().unwrap();
        peer.core.send_message(&channel, &format!("J{i} here"), None).unwrap();
        first.push(peer);
    }
    assert!(owner.core.next_rekey_in().is_none());

    // The 4th and 5th: the bucket is empty, so they wait, together.
    let after_burst = rotations(&world, &server);
    let fourth = joiner(&world, &server, "J3");
    let fifth = joiner(&world, &server, "J4");
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server), after_burst, "a 4th re-key without a token");
    for peer in [&fourth, &fifth] {
        peer.core.sync_now().unwrap();
        // No key yet: held (sent once the shared re-key reaches them).
        let held = peer.core.send_message(&channel, "too soon", None).unwrap();
        assert_eq!(held.send_state, Some(SendState::Pending));
    }
    // Due one refill after the first token was spent (a few hundred ms of
    // test clock ago); the loop wakes exactly then.
    let due = owner.core.next_rekey_in().expect("a waiting re-key");
    let refill = std::time::Duration::from_millis(JOIN_REKEY_REFILL_MS);
    assert!(due < refill && due > refill - std::time::Duration::from_secs(1), "{due:?}");
    // The test clock moves 1 ms per read, so check within 50 ms either way.
    advance(&world, due.as_millis() as u64 - 50);
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server), after_burst, "re-keyed before the token");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server), after_burst + 1, "one shared re-key");
    assert!(owner.core.next_rekey_in().is_none());
    for peer in [&fourth, &fifth] {
        peer.core.sync_now().unwrap();
        peer.core.send_message(&channel, "now", None).unwrap();
    }
    owner.core.sync_now().unwrap();
    // 1 from before, 3 from the burst, 2 held then sent, 2 shared.
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 8);
    // Nobody who joined opens the message from before they joined.
    first[0].core.sync_now().unwrap();
    let bodies: Vec<String> = first[0]
        .core
        .get_messages(&channel, 0, 9)
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.body)
        .collect();
    assert!(!bodies.iter().any(|b| b == "before anyone joined"), "{bodies:?}");
}

/// Latency (TL plan): a fresh server always has a token for its first
/// joiner, whatever the owner did before anyone joined (more channels,
/// messages, a rename, many rounds). The owner's first round after the join
/// re-keys at once, and the joiner's send held for that key goes out in its
/// own first round after it: one round each, nothing waits on a timer.
#[test]
fn a_fresh_servers_first_joiner_is_keyed_in_one_round_each() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Fresh");
    // Server setup: nothing here may spend a join token.
    owner.core.create_channel(&server.id, "second", false).unwrap();
    owner.core.create_channel(&server.id, "third", false).unwrap();
    owner.core.rename_server(&server.id, "Fresh!").unwrap();
    for i in 0..5 {
        owner.core.send_message(&channel, &format!("setup {i}"), None).unwrap();
        owner.core.sync_now().unwrap();
        advance(&world, 1_000);
    }
    assert!(owner.core.next_rekey_in().is_none());
    advance(&world, 61_000);

    // The joiner writes right after its join: held, as no key reached it yet.
    let before = rotations(&world, &server);
    let peer = joiner(&world, &server, "First");
    peer.core.sync_now().unwrap();
    let held = peer.core.send_message(&channel, "first words", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    assert!(held.id.starts_with(KEY_PENDING_PREFIX));

    // One owner round: re-keyed now, for a token, with nothing left waiting.
    owner.core.sync_now().unwrap();
    assert!(rotations(&world, &server) > before, "the first joiner waited for a token");
    assert!(owner.core.next_rekey_in().is_none());

    // One joiner round: the held message goes out, replacing its pending ID.
    peer.events.take();
    peer.core.sync_now().unwrap();
    let sent: Vec<Message> = peer
        .events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::MessageUpdated(m) if m.replaces.as_deref() == Some(held.id.as_str()) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "the held send didn't go out in the joiner's first round after the key");
    owner.core.sync_now().unwrap();
    let bodies: Vec<String> =
        owner.core.get_messages(&channel, 0, 20).unwrap().messages.into_iter().map(|m| m.body).collect();
    assert!(bodies.iter().any(|b| b == "first words"), "{bodies:?}");
}

/// Latency (TL plan): a join that went through asks for a sync round at
/// once, so the join re-key is fetched without waiting for the next tick.
#[test]
fn a_join_asks_for_a_sync_round_at_once() {
    let world = World::new();
    let (_owner, server, _channel) = keyed_server(&world, "Wake");
    let peer = {
        use api::crypto::GroupKeysCipher;
        world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()))
    };
    sign_up(&peer, "Joiner");
    let before = world.network.wakes();
    peer.core.join_server(&server.invite_link).unwrap();
    assert_eq!(world.network.wakes(), before + 1);
    // A link that doesn't join anything asks for nothing.
    let before = world.network.wakes();
    peer.core.join_server("mvs://join/nonsense").unwrap();
    assert_eq!(world.network.wakes(), before);
}

/// QA's lost-message P1: a member who just joined never saw a message that
/// another member sent between the join and the join re-key reaching the
/// sender. The sender already saw the joiner in the control log, but its
/// key predated the join (`RotationNeed::Add` doesn't stop `encrypt`), so
/// the message was sealed under a key the joiner never gets. Now it waits
/// for the re-key ([`JOIN_KEY_WAIT`] at most).
#[test]
fn a_message_sent_while_the_join_re_key_is_in_flight_reaches_the_joiner() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Window");
    let a = joiner(&world, &server, "A");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();
    a.core.send_message(&channel, "a is keyed", None).unwrap();

    // B joins; A sees the join before the owner has re-keyed for B.
    let b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    a.core.send_message(&channel, "pre a", None).unwrap();

    // Then everyone catches up: the owner re-keys for B, and A's held
    // message goes out under the new key.
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();
    b.core.sync_now().unwrap();
    let bodies: Vec<String> =
        b.core.get_messages(&channel, 0, 9).unwrap().messages.into_iter().map(|m| m.body).collect();
    assert!(bodies.iter().any(|m| m == "pre a"), "B misses A's message: {bodies:?}");
}

fn shown_messages(peer: &Peer, channel: &str) -> Vec<Message> {
    peer.core.sync_now().unwrap();
    peer.core.get_messages(channel, 0, 200).unwrap().messages
}

fn edits_in(world: &World, server: &ServerSummary) -> usize {
    world.network.fetch(server_key(server)).iter().filter(|r| r.kind() == Kind::MessageEdit).count()
}

/// LM-2 (QA's LAN first-message P1): two join at once and the owner writes
/// before either Join reached it, so the message is sealed without them,
/// and no hold (#517) fires. Once the owner applies the Joins, it re-seals
/// that message for them: same text, the original's `ts`, no "edited",
/// unread once. One re-seal covers both. The owner sees no change.
#[test]
fn a_message_sent_before_a_join_arrived_is_re_sealed_for_the_joiner() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Reseal");
    owner.core.send_message(&channel, "before anyone joined", None).unwrap();
    advance(&world, 120_000);
    let a = joiner(&world, &server, "A");
    let b = joiner(&world, &server, "B");
    // The owner writes before it has seen either Join.
    owner.core.send_message(&channel, "pre o", None).unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 1, "one re-seal, for both joiners");
    for peer in [&a, &b] {
        let shown = shown_messages(peer, &channel);
        let pre = shown.iter().find(|m| m.body == "pre o").expect("the joiner never got it");
        assert_eq!(pre.edited_at, None, "a re-seal shows no \"edited\"");
        // Pre-join history stays closed (D30).
        assert!(!shown.iter().any(|m| m.body == "before anyone joined"));
        let general = peer.core.list_channels(&server.id).unwrap().remove(0);
        assert_eq!(general.unread_count, Some(1), "unread once");
    }
    // The owner sees its own message as before: not "edited".
    let mine = shown_messages(&owner, &channel);
    assert_eq!(mine.iter().find(|m| m.body == "pre o").unwrap().edited_at, None);
    // Nothing more on the next rounds.
    advance(&world, 1000);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 1);
}

/// LM-2 × B7-k (Tech Lead, child safety): an 18+ channel turned plain
/// re-seals nothing from its 18+ time to a minor who joins just after,
/// though it is inside the 60 s window; what was written after it turned
/// plain is re-sealed as usual. Real cipher.
#[test]
fn an_adult_channel_turned_plain_re_seals_nothing_from_its_18_time_to_a_minor() {
    use api::crypto::GroupKeysCipher;
    let world = World::new();
    let person = |name: &str, birth_date: &str| {
        let peer = world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
        let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: birth_date.into() };
        let created = peer.core.create_identity(input).unwrap();
        let positions = peer.core.get_recovery_challenge().unwrap().positions;
        let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
        assert!(peer.core.check_recovery_words(answers).unwrap().ok);
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        peer
    };
    let owner = person("Owner", "1990-05-01");
    let server = owner.core.create_server("Den", AgeRestriction::None).unwrap();
    let den = owner.core.create_channel(&server.id, "den", true).unwrap().id;
    owner.core.sync_now().unwrap();
    owner.core.send_message(&den, "late, 18+ time", None).unwrap();
    owner.core.update_channel(&den, None, Some(false)).unwrap();
    owner.core.send_message(&den, "plain now", None).unwrap();
    advance(&world, 100);
    // A 17-year-old joins right after; the owner hasn't seen the Join yet.
    let minor = person("Minor", "2009-06-01");
    minor.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    let shown: Vec<String> = shown_messages(&minor, &den).into_iter().map(|m| m.body).collect();
    assert!(shown.iter().any(|b| b == "plain now"), "re-sealed as usual: {shown:?}");
    assert!(!shown.iter().any(|b| b == "late, 18+ time"), "nothing from the 18+ time: {shown:?}");
}

/// The same with a modified minor client that backdates its `Join.ts` to
/// widen LM-2's window to about 10 min (Security Lead): the rule follows
/// where the message sits in the log, not the clock, so the 18+ time's
/// message is never re-sealed; one written after the channel turned plain
/// is.
#[test]
fn a_backdated_join_gets_nothing_from_an_18_time_either() {
    use api::crypto::GroupKeysCipher;
    let world = World::new();
    let owner = world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = owner.core.create_identity(input).unwrap();
    let positions = owner.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(owner.core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.core.update_profile(profile).unwrap();
    let server = owner.core.create_server("Den", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    let den = owner.core.create_channel(&server.id, "den", true).unwrap().id;
    owner.core.sync_now().unwrap();
    let late_at = *world.clock.0.lock().unwrap();
    owner.core.send_message(&den, "late, 18+ time", None).unwrap();
    advance(&world, 5 * 60_000);
    owner.core.update_channel(&den, None, Some(false)).unwrap();
    owner.core.send_message(&den, "plain now", None).unwrap();
    let message = |body_ts_after: u64| -> RecordId {
        world
            .network
            .fetch(id)
            .into_iter()
            .filter(|r| r.kind() == Kind::Message && r.ts() >= body_ts_after)
            .min_by_key(|r| r.ts())
            .unwrap()
            .id()
    };
    let late = message(late_at);
    // A minor's modified client: no 18+ claim, and a Join dated 4 min
    // before the 18+ message, so its ts is well inside the window.
    let minor = records::SigningKey::from_bytes(&[91; 32]);
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let mut deps: BTreeSet<RecordId> =
        world.network.fetch(id).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
    deps.insert(invite);
    let backdated = late_at.saturating_sub(4 * 60_000);
    let join = authority::sign_control(&minor, id, 1, deps.into_iter().collect(), backdated, &authority::Action::Join { invite })
        .unwrap();
    world.network.publish(&join);
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    let resealed: Vec<RecordId> = world
        .network
        .fetch(id)
        .into_iter()
        .filter(|r| r.kind() == Kind::MessageEdit)
        .filter_map(|r| r.body().get(..32).map(|t| RecordId::from_bytes(t.try_into().unwrap())))
        .collect();
    assert!(!resealed.is_empty(), "the message from after it turned plain is re-sealed");
    assert!(!resealed.contains(&late), "never the one from the 18+ time");
}

/// Security Lead: when no single edit back to plain has every other one in
/// its past (two concurrent ones, here from two of the owner's devices),
/// which came last can't be told, so a minor joiner gets no re-seal from
/// that channel at all.
#[test]
fn concurrent_edits_to_plain_re_seal_nothing_to_a_minor() {
    use api::crypto::GroupKeysCipher;
    let world = World::new();
    // An adult owner, whose key the test signs with too.
    let owner = world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = owner.core.create_identity(input).unwrap();
    let positions = owner.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(owner.core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.core.update_profile(profile).unwrap();
    let server = owner.core.create_server("Twice", AgeRestriction::None).unwrap();
    let id = server_key(&server);
    let den = owner.core.create_channel(&server.id, "den", true).unwrap().id;
    let den_id = records::ChannelId::from_bytes(hex::decode(&den).unwrap().try_into().unwrap());
    owner.core.sync_now().unwrap();
    // Two edits back to plain on the same heads, signed apart.
    let key = identity::RecoveryPhrase::parse(&created.words.join(" ")).unwrap().identity();
    let heads: Vec<RecordId> = {
        let control: Vec<records::Record> =
            world.network.fetch(id).into_iter().filter(|r| r.scope() == Scope::Control).collect();
        let referenced: BTreeSet<RecordId> = control.iter().flat_map(|r| r.deps().to_vec()).collect();
        let mut heads: Vec<RecordId> = control.iter().map(|r| r.id()).filter(|r| !referenced.contains(r)).collect();
        heads.sort();
        heads
    };
    for (seq, name) in [(10_000, "den"), (10_001, "lounge")] {
        let edit = authority::Action::ChannelEdit { channel: den_id, adult: false, name: name.into() };
        world.network.publish(&authority::sign_control(key.signing_key(), id, seq, heads.clone(), 1, &edit).unwrap());
    }
    owner.core.sync_now().unwrap();
    assert!(!owner.core.list_channels(&server.id).unwrap().iter().find(|c| c.id == den).unwrap().adult);
    // The owner writes after both, before it sees the minor's Join.
    owner.core.send_message(&den, "after both", None).unwrap();
    let minor = world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(GroupKeysCipher::locked()));
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "2009-06-01".into() };
    let created = minor.core.create_identity(input).unwrap();
    let positions = minor.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(minor.core.check_recovery_words(answers).unwrap().ok);
    minor.core.join_server(&server.invite_link).unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 0, "fail closed: nothing re-sealed from that channel");
}

/// The messages `author` re-sealed (the targets of its `MessageEdit`s).
fn resealed_by(world: &World, server: ServerId, author: PublicKey) -> Vec<RecordId> {
    world
        .network
        .fetch(server)
        .into_iter()
        .filter(|r| r.kind() == Kind::MessageEdit && r.author() == author)
        .filter_map(|r| r.body().get(..32).map(|t| RecordId::from_bytes(t.try_into().unwrap())))
        .collect()
}

/// The first message `author` sent at or after `at` (the test clock).
fn message_from(world: &World, server: ServerId, author: PublicKey, at: u64) -> RecordId {
    world
        .network
        .fetch(server)
        .into_iter()
        .filter(|r| r.kind() == Kind::Message && r.author() == author && r.ts() >= at)
        .min_by_key(|r| r.ts())
        .expect("a message")
        .id()
}

/// A hand-signed `Join` of `server` by `key` through its own link, with
/// every control record so far in its deps.
fn signed_join(world: &World, server: &ServerSummary, key: &records::SigningKey, seq: u64, ts: u64) -> records::Record {
    let id = server_key(server);
    let invite = {
        let link = server.invite_link.trim_start_matches("mvs://join/");
        RecordId::from_bytes(hex::decode(link.split('/').nth(1).unwrap()).unwrap().try_into().unwrap())
    };
    let mut deps: BTreeSet<RecordId> =
        world.network.fetch(id).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
    deps.insert(invite);
    authority::sign_control(key, id, seq, deps.into_iter().collect(), ts, &authority::Action::Join { invite }).unwrap()
}

fn now(world: &World) -> u64 {
    *world.clock.0.lock().unwrap()
}

/// GAP-29 RA-7 (Security Lead, #755): a returner (kicked, let back with
/// `undoKick`, joined again) never gets the LM-2 re-seal of a message from
/// its kicked window, though it sits inside LM-2's window; a message the
/// owner sent after the undo still is re-sealed for it. `backdate`: a
/// modified client dates its re-join 4 min before the kicked-window message
/// to widen the window; the rule follows the log, not `Join.ts`.
fn a_returner_gets_no_re_seal_from_its_kicked_window(backdate: bool) {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Back");
    let id = server_key(&server);
    let owner_key = PublicKey::from_bytes(hex::decode(&server.owner_id).unwrap().try_into().unwrap());
    let returner = records::SigningKey::from_bytes(&[93; 32]);
    let returner_id = hex::encode(returner.verifying_key().to_bytes());
    world.network.publish(&signed_join(&world, &server, &returner, 1, now(&world)));
    owner.core.sync_now().unwrap();
    advance(&world, 120_000);

    owner.core.kick_member(&server.id, &returner_id).unwrap();
    let out_at = now(&world);
    owner.core.send_message(&channel, "said while you were out", None).unwrap();
    advance(&world, 100);
    owner.core.undo_kick(&server.id, &returner_id).unwrap();
    let back_at = now(&world);
    owner.core.send_message(&channel, "after the undo", None).unwrap();
    let ts = if backdate {
        advance(&world, 5 * 60_000);
        out_at - 4 * 60_000
    } else {
        advance(&world, 100);
        now(&world)
    };
    // The re-join, before the owner has seen it.
    world.network.publish(&signed_join(&world, &server, &returner, 2, ts));
    for _ in 0..2 {
        advance(&world, 100);
        owner.core.sync_now().unwrap();
    }
    let resealed = resealed_by(&world, id, owner_key);
    assert!(resealed.contains(&message_from(&world, id, owner_key, back_at)), "LM-2 still re-seals what came after the undo");
    assert!(!resealed.contains(&message_from(&world, id, owner_key, out_at)), "never the kicked window");
}

#[test]
fn a_returner_gets_no_re_seal_from_its_kicked_window_through_lm2() {
    a_returner_gets_no_re_seal_from_its_kicked_window(false);
}

#[test]
fn a_returner_with_a_backdated_join_gets_no_re_seal_from_its_kicked_window() {
    a_returner_gets_no_re_seal_from_its_kicked_window(true);
}

/// RA-7, criteria 5 and 6 (#755): a member who wrote without having seen
/// the owner's undo (concurrent with the lifting Unban) never re-seals that
/// message for the returner; what it wrote after seeing the undo it does.
/// The member keeps the kicked-window message it read.
#[test]
fn a_message_concurrent_with_the_undo_is_never_re_sealed_for_the_returner() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Race");
    let id = server_key(&server);
    let returner = records::SigningKey::from_bytes(&[94; 32]);
    let returner_id = hex::encode(returner.verifying_key().to_bytes());
    world.network.publish(&signed_join(&world, &server, &returner, 1, now(&world)));
    let member =
        world.peer_with(Arc::new(MemoryStore::new()), None, Arc::new(api::crypto::GroupKeysCipher::locked()));
    let member_id = sign_up(&member, "Member").id;
    member.core.join_server(&server.invite_link).unwrap();
    let member_key = PublicKey::from_bytes(hex::decode(member_id).unwrap().try_into().unwrap());
    owner.core.sync_now().unwrap();
    member.core.sync_now().unwrap();
    advance(&world, 120_000);

    owner.core.kick_member(&server.id, &returner_id).unwrap();
    owner.core.send_message(&channel, "said while you were out", None).unwrap();
    advance(&world, 100);
    member.core.sync_now().unwrap();
    let read = |peer: &Peer| shown_messages(peer, &channel).into_iter().map(|m| m.body).collect::<Vec<_>>();
    assert!(read(&member).iter().any(|b| b == "said while you were out"));

    owner.core.undo_kick(&server.id, &returner_id).unwrap();
    // The member hasn't seen the undo: its deps don't reach it.
    let racing_at = now(&world);
    member.core.send_message(&channel, "racing the undo", None).unwrap();
    advance(&world, 100);
    member.core.sync_now().unwrap();
    let after_at = now(&world);
    member.core.send_message(&channel, "after seeing the undo", None).unwrap();
    advance(&world, 100);
    world.network.publish(&signed_join(&world, &server, &returner, 2, now(&world)));
    for _ in 0..3 {
        advance(&world, 100);
        owner.core.sync_now().unwrap();
        member.core.sync_now().unwrap();
    }
    let resealed = resealed_by(&world, id, member_key);
    assert!(resealed.contains(&message_from(&world, id, member_key, after_at)), "re-sealed once it saw the undo");
    assert!(!resealed.contains(&message_from(&world, id, member_key, racing_at)), "never one concurrent with the undo");
    assert!(read(&member).iter().any(|b| b == "said while you were out"), "the member keeps its history");
}

/// LM-2, the D30 bound (SL): an honest Join gets only messages from at
/// most 60 s before it; older ones, though they don't reach the Join, stay
/// closed. A message I edited before seeing the Join isn't re-sealed (TL).
#[test]
fn only_untouched_messages_from_just_before_a_join_are_re_sealed() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Window");
    owner.core.send_message(&channel, "61 s before", None).unwrap();
    advance(&world, 61_000);
    let edited = owner.core.send_message(&channel, "typo", None).unwrap();
    owner.core.edit_message(&edited.id, "fixed").unwrap();
    let a = joiner(&world, &server, "A");
    owner.core.send_message(&channel, "just after", None).unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    let bodies: Vec<String> = shown_messages(&a, &channel).into_iter().map(|m| m.body).collect();
    assert!(bodies.iter().any(|m| m == "just after"), "{bodies:?}");
    assert!(!bodies.iter().any(|m| m == "61 s before" || m == "fixed" || m == "typo"), "{bodies:?}");
    // The real edit, plus one re-seal.
    assert_eq!(edits_in(&world, &server), 2);
}

/// LM-2: a backdated `Join.ts` still gets nothing I sent more than 10 min
/// before I applied the Join (SL).
#[test]
fn a_backdated_join_gets_at_most_ten_minutes() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Backdated");
    let start = *world.clock.0.lock().unwrap();
    owner.core.send_message(&channel, "eleven minutes ago", None).unwrap();
    advance(&world, 11 * 60_000);
    owner.core.send_message(&channel, "recent", None).unwrap();
    let now = *world.clock.0.lock().unwrap();
    // The joiner's clock says it joined back then.
    *world.clock.0.lock().unwrap() = start;
    let a = joiner(&world, &server, "A");
    *world.clock.0.lock().unwrap() = now + 100;
    owner.core.sync_now().unwrap();
    let bodies: Vec<String> = shown_messages(&a, &channel).into_iter().map(|m| m.body).collect();
    assert!(bodies.iter().any(|m| m == "recent"), "{bodies:?}");
    assert!(!bodies.iter().any(|m| m == "eleven minutes ago"), "{bodies:?}");
}

/// LM-2: a member who could already read the message sees no change from
/// its re-seal: no "edited", no `message.updated`, no second unread.
#[test]
fn a_reader_of_the_original_sees_no_change_from_its_re_seal() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Quiet");
    let b = joiner(&world, &server, "B");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    b.core.sync_now().unwrap();
    let a = joiner(&world, &server, "A");
    owner.core.send_message(&channel, "pre o", None).unwrap();
    let before = shown_messages(&b, &channel);
    assert_eq!(before.iter().find(|m| m.body == "pre o").unwrap().edited_at, None);
    let unread = b.core.list_channels(&server.id).unwrap().remove(0).unread_count;
    b.events.take();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 1);
    let after = shown_messages(&b, &channel);
    assert_eq!(after.iter().find(|m| m.body == "pre o").unwrap().edited_at, None);
    assert_eq!(b.core.list_channels(&server.id).unwrap().remove(0).unread_count, unread);
    let updated = b.events.take().into_iter().any(|e| matches!(&e, Event::MessageUpdated(m) if m.body == "pre o"));
    assert!(!updated, "a re-seal announced a change to a reader of the original");
    assert!(shown_messages(&a, &channel).iter().any(|m| m.body == "pre o"));
}

/// LM-2: a joiner who is gone again by the time I apply the Join (here a
/// leave; a kick is the same) gets nothing re-sealed.
#[test]
fn a_joiner_removed_meanwhile_gets_no_re_seal() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Gone");
    let a = joiner(&world, &server, "A");
    owner.core.send_message(&channel, "pre o", None).unwrap();
    a.core.leave_server(&server.id).unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 0);
}

/// LM-2 caps: at most 50 re-seals per channel per Join.
#[test]
fn re_seals_are_capped_per_channel() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Caps");
    let a = joiner(&world, &server, "A");
    for i in 0..55 {
        owner.core.send_message(&channel, &format!("burst {i}"), None).unwrap();
    }
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    assert_eq!(edits_in(&world, &server), 50);
    let got = shown_messages(&a, &channel).iter().filter(|m| m.body.starts_with("burst")).count();
    assert_eq!(got, 50);
}

/// SL on LM-2: the `ts` marker alone never hides a changed text from a
/// reader who had the original. An edit by the author that carries the
/// original's `ts` but other text shows as "edited".
#[test]
fn an_edit_with_the_original_ts_and_new_text_is_still_edited() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Marker");
    let b = joiner(&world, &server, "B");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    b.core.sync_now().unwrap();
    let sent = owner.core.send_message(&channel, "original", None).unwrap();
    let ts = sent.created_at;
    // Wind the clock back until an edit is signed at exactly that `ts`.
    let mut text = None;
    for back in (0..20u64).rev() {
        *world.clock.0.lock().unwrap() = ts - 1 - back;
        let body = format!("rewritten {back}");
        owner.core.edit_message(&sent.id, &body).unwrap();
        let exact = world
            .network
            .fetch(server_key(&server))
            .iter()
            .any(|r| r.kind() == Kind::MessageEdit && r.ts() == ts);
        if exact {
            text = Some(body);
            break;
        }
    }
    let text = text.expect("no edit landed on the original's ts");
    let shown = shown_messages(&b, &channel);
    let m = shown.iter().find(|m| m.id == sent.id).unwrap();
    assert_eq!(m.body, text);
    assert_eq!(m.edited_at, Some(ts), "a changed text with the original's ts hid \"edited\"");
}

/// The wait for a join re-key is bounded: with no moderator online, a
/// message goes out under the current key after [`JOIN_KEY_WAIT`], so the
/// members who hold it still read it (the joiner can't: the residual).
#[test]
fn with_no_moderator_online_the_join_key_wait_ends() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Offline");
    let a = joiner(&world, &server, "A");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();

    let b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    let held = a.core.send_message(&channel, "while the owner is away", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    assert!(held.id.starts_with(api::KEY_PENDING_PREFIX));
    // Still within the wait: still held.
    advance(&world, JOIN_KEY_WAIT.as_millis() as u64 / 2);
    a.core.sync_now().unwrap();
    assert_eq!(world.network.fetch(server_key(&server)).iter().filter(|r| r.kind() == Kind::Message).count(), 0);
    // Past it: sent under the key A and the owner hold. A later message
    // isn't held at all (the wait is per join, not per message).
    advance(&world, JOIN_KEY_WAIT.as_millis() as u64);
    a.core.sync_now().unwrap();
    let next = a.core.send_message(&channel, "and another", None).unwrap();
    assert_ne!(next.send_state, Some(SendState::Pending), "{next:?}");
    // The owner reads both without having re-keyed (sync only after this).
    let bodies: Vec<String> = {
        owner.core.sync_now().unwrap();
        owner.core.get_messages(&channel, 0, 9).unwrap().messages.into_iter().map(|m| m.body).collect()
    };
    assert!(bodies.iter().any(|m| m == "while the owner is away"), "{bodies:?}");
    assert!(bodies.iter().any(|m| m == "and another"), "{bodies:?}");
    // The joiner never opens them (sealed before its key: the residual).
    b.core.sync_now().unwrap();
    let seen: Vec<String> =
        b.core.get_messages(&channel, 0, 9).unwrap().messages.into_iter().map(|m| m.body).collect();
    assert!(!seen.iter().any(|m| m == "while the owner is away" || m == "and another"), "{seen:?}");
}

/// SL C1: a member removed during the hold (here a leave; a kick or revoke
/// is the same `RotationRequired`) means the held message is never sealed
/// under the key that member still holds, not even past the wait.
#[test]
fn a_removal_during_the_hold_never_falls_back_to_the_old_key() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Removal");
    let a = joiner(&world, &server, "A");
    let c = joiner(&world, &server, "C");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();
    c.core.sync_now().unwrap();

    let _b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    let held = a.core.send_message(&channel, "not for C", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    // C, who holds the current key, leaves while it is held; the owner
    // (the only rotator) stays away.
    c.core.leave_server(&server.id).unwrap();
    advance(&world, 100);
    a.core.sync_now().unwrap();
    advance(&world, 2 * JOIN_KEY_WAIT.as_millis() as u64);
    a.core.sync_now().unwrap();
    let sent = world.network.fetch(server_key(&server)).iter().filter(|r| r.kind() == Kind::Message).count();
    assert_eq!(sent, 0, "sealed under the key C still holds");
}

/// SL C2: a moderator's re-key on send spends the GAP-8 join token. With
/// none left, the moderator's own message waits for the shared re-key.
#[test]
fn a_moderator_without_a_join_token_holds_the_message() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Mod");
    // The burst: three joins, three re-keys.
    for i in 0..JOIN_REKEY_BURST {
        let _peer = joiner(&world, &server, &format!("J{i}"));
        advance(&world, 100);
        owner.core.sync_now().unwrap();
    }
    let late = joiner(&world, &server, "Late");
    owner.core.sync_now().unwrap();
    let before = rotations(&world, &server);
    let held = owner.core.send_message(&channel, "for Late too", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending), "{held:?}");
    assert_eq!(rotations(&world, &server), before, "re-keyed on send without a token");
    // The next token re-keys, and the held message goes out under it.
    let due = owner.core.next_rekey_in().expect("a waiting re-key");
    advance(&world, due.as_millis() as u64 + 100);
    owner.core.sync_now().unwrap();
    assert_eq!(rotations(&world, &server), before + 1);
    late.core.sync_now().unwrap();
    let seen: Vec<String> =
        late.core.get_messages(&channel, 0, 9).unwrap().messages.into_iter().map(|m| m.body).collect();
    assert!(seen.iter().any(|m| m == "for Late too"), "{seen:?}");
}

fn server_key(server: &ServerSummary) -> ServerId {
    ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap())
}

/// GAP-8 amplification: 10 joins in 5 s, with the owner syncing every
/// 500 ms, give at most 3 rotations (the burst); the next token keys
/// everyone else at once, and all 10 can write.
#[test]
fn ten_joins_in_five_seconds_make_at_most_three_rotations() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Flood");
    let joiners: Vec<Peer> = (0..10)
        .map(|i| {
            let peer = joiner(&world, &server, &format!("J{i}"));
            advance(&world, 500);
            owner.core.sync_now().unwrap();
            peer
        })
        .collect();
    let n = rotations(&world, &server);
    assert!(n <= JOIN_REKEY_BURST as usize, "{n} rotations for 10 joins in 5 s");

    advance(&world, JOIN_REKEY_REFILL_MS);
    owner.core.sync_now().unwrap();
    assert!(rotations(&world, &server) <= n + 1);
    for (i, joiner) in joiners.iter().enumerate() {
        joiner.core.sync_now().unwrap();
        joiner.core.send_message(&channel, &format!("hi {i}"), None).unwrap();
    }
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.get_message_count(&channel).unwrap(), 10);
}

/// The Tech Lead's hot-loop fix: the wait for a due re-key never drops
/// below 250 ms, and a rotator who is demoted stops waiting at once (no
/// due re-key left to spin the sync loop on).
#[test]
fn a_waiting_re_key_never_spins_and_a_demoted_rotator_stops_waiting() {
    let world = World::new();
    let (owner, server, _) = keyed_server(&world, "Spin");
    let moderator = joiner(&world, &server, "Mod");
    let mod_id = moderator.core.get_identity().unwrap().unwrap().id;
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &mod_id, Role::Moderator).unwrap();
    moderator.core.sync_now().unwrap();

    // Only the moderator syncs: it spends its 3 tokens, then waits.
    for i in 0..4 {
        joiner(&world, &server, &format!("J{i}"));
        moderator.core.sync_now().unwrap();
    }
    assert!(moderator.core.next_rekey_in().is_some(), "the moderator isn't waiting");

    // Past due, and the re-key hasn't happened yet: still at least 250 ms.
    advance(&world, 2 * JOIN_REKEY_REFILL_MS);
    assert_eq!(moderator.core.next_rekey_in(), Some(REKEY_WAKE_FLOOR));

    // Demoted: the next round clears the wait.
    owner.core.revoke_role(&server.id, &mod_id).unwrap();
    moderator.core.sync_now().unwrap();
    assert_eq!(moderator.core.next_rekey_in(), None, "a demoted rotator still waits");
    moderator.core.sync_now().unwrap();
    assert_eq!(moderator.core.next_rekey_in(), None);
}

/// A kick never waits for a token: with the bucket empty, it re-keys at
/// once, and that re-key covers a joiner who was waiting too.
#[test]
fn a_kick_with_an_empty_bucket_re_keys_at_once() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Kick");
    let mut ids = Vec::new();
    for i in 0..3 {
        let peer = joiner(&world, &server, &format!("J{i}"));
        owner.core.sync_now().unwrap();
        ids.push(peer.core.get_identity().unwrap().unwrap().id);
    }
    let waiting = joiner(&world, &server, "J3");
    owner.core.sync_now().unwrap();
    assert!(owner.core.next_rekey_in().is_some(), "the bucket isn't empty");
    let before = rotations(&world, &server);
    owner.core.kick_member(&server.id, &ids[0]).unwrap();
    assert_eq!(rotations(&world, &server), before + 1, "the kick waited for a token");
    assert!(owner.core.next_rekey_in().is_none());
    waiting.core.sync_now().unwrap();
    waiting.core.send_message(&channel, "covered by the kick's re-key", None).unwrap();
}

/// B11: the owner's channel commands, with names normalised and checked,
/// #general (`isDefault`) undeletable, and the channel events.
#[test]
fn channel_commands() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let guest = world.peer();
    sign_up(&guest, "Guest");
    let server = owner.core.create_server("Rooms", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let general = owner.core.list_channels(&server.id).unwrap().remove(0);
    assert!(general.is_default);

    owner.events.take();
    let room = owner.core.create_channel(&server.id, "  my   big room ", false).unwrap();
    assert_eq!((room.name.as_str(), room.is_default, room.adult), ("my-big-room", false, false));
    assert!(names(&owner.events.take()).contains(&"channel.added"));
    assert_eq!(
        owner.core.create_channel(&server.id, "my big room", false).unwrap_err().code,
        ErrorCode::NameTaken
    );
    assert_eq!(
        owner.core.create_channel(&server.id, "a\u{202E}b", false).unwrap_err().code,
        ErrorCode::BadRequest
    );
    guest.core.sync_now().unwrap();
    assert_eq!(
        guest.core.create_channel(&server.id, "mine", false).unwrap_err().code,
        ErrorCode::NotAllowed
    );

    let renamed = owner.core.update_channel(&room.id, Some("lounge"), None).unwrap();
    assert_eq!((renamed.name.as_str(), renamed.id.as_str()), ("lounge", room.id.as_str()));
    assert!(names(&owner.events.take()).contains(&"channel.updated"));
    assert_eq!(
        owner.core.update_channel(&room.id, Some(&general.name), None).unwrap_err().code,
        ErrorCode::NameTaken
    );

    assert_eq!(owner.core.delete_channel(&general.id).unwrap_err().code, ErrorCode::NotAllowed);
    owner.core.delete_channel(&room.id).unwrap();
    let removed = owner.events.take().into_iter().find_map(|e| match e {
        Event::ChannelRemoved { channel_id, name, .. } => Some((channel_id, name)),
        _ => None,
    });
    assert_eq!(removed, Some((room.id.clone(), "lounge".to_owned())));
    let left: Vec<String> =
        owner.core.list_channels(&server.id).unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(left.as_slice(), std::slice::from_ref(&general.id));
    assert_eq!(owner.core.get_message_count(&room.id).unwrap_err().code, ErrorCode::NotFound);
}

/// #185 review: an owner without an 18+ claim can't make or mark an 18+
/// channel: `not-allowed`, and nothing is signed or published.
#[test]
fn an_owner_without_an_adult_claim_cannot_make_adult_channels() {
    let world = World::new();
    let owner = world.peer();
    // Restored: no birth date, so the age claim says "not 18+".
    owner.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.core.update_profile(profile).unwrap();
    let server = owner.core.create_server("Minors", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let room = owner.core.create_channel(&server.id, "room", false).unwrap();
    let held = world.network.fetch(server_key).len();
    assert_eq!(
        owner.core.create_channel(&server.id, "night", true).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(
        owner.core.update_channel(&room.id, None, Some(true)).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(world.network.fetch(server_key).len(), held, "something was published");
    // A long name is cut to 32 before trimming its dashes.
    let long =
        owner.core.create_channel(&server.id, &format!("{}-x", "a".repeat(31)), false).unwrap();
    assert_eq!(long.name, format!("{}", "a".repeat(31)));
}

/// The in-process network, plus a presence set the test controls.
struct PresenceNet {
    inner: Arc<LoopbackNetwork>,
    online: std::sync::Mutex<BTreeSet<PublicKey>>,
    direct: std::sync::Mutex<BTreeSet<PublicKey>>,
}

impl Network for PresenceNet {
    fn publish(&self, record: &records::Record) {
        self.inner.publish(record)
    }

    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.inner.fetch(server)
    }

    fn online(&self, _: ServerId) -> Option<BTreeSet<PublicKey>> {
        Some(self.online.lock().unwrap().clone())
    }

    fn presence(&self, _: ServerId) -> Option<Reach> {
        let online = self.online.lock().unwrap().clone();
        Some(Reach { online, direct: self.direct.lock().unwrap().clone() })
    }
}

/// M2: members show online from sync's presence; someone online who isn't
/// a member never shows; a change in who is online is `members.changed`.
#[test]
fn presence_shows_online_members_only() {
    let world = World::new();
    let net = Arc::new(PresenceNet {
        inner: world.network.clone(),
        online: Default::default(),
        direct: Default::default(),
    });
    let events = Arc::new(CollectingSink::new());
    let owner = Core::open(
        Config { db_path: None, app_version: "test".into() },
        Ports {
            secrets: Arc::new(MemoryStore::new()),
            network: net.clone(),
            events: events.clone(),
            clock: world.clock.clone(),
            cipher: Arc::new(PendingGroupKeys),
        },
    )
    .unwrap();
    owner.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    let profile = ProfileInput { display_name: "Owner".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    owner.update_profile(profile).unwrap();
    let server = owner.create_server("Here", AgeRestriction::None).unwrap();
    let guest = world.peer();
    let guest_id = sign_up(&guest, "Guest").id;
    guest.core.join_server(&server.invite_link).unwrap();
    owner.sync_now().unwrap();
    let key = |id: &str| PublicKey::from_bytes(hex::decode(id).unwrap().try_into().unwrap());
    let presence = |id: &str| {
        owner.list_members(&server.id).unwrap().into_iter().find(|m| m.id == id).map(|m| m.presence)
    };
    assert_eq!(presence(&guest_id), Some(Presence::Offline));

    // The guest and a stranger with the secret come online.
    let stranger = PublicKey::from_bytes([0x55; 32]);
    net.online.lock().unwrap().extend([key(&guest_id), stranger]);
    events.take();
    owner.sync_now().unwrap();
    assert!(events.take().iter().any(|e| matches!(e, Event::MembersChanged { .. })));
    assert_eq!(presence(&guest_id), Some(Presence::Online));
    assert_eq!(presence(&hex::encode([0x55; 32])), None, "a non-member shows");

    // #187: online through the relay, then direct; null for us and offline.
    let connection = |id: &str| {
        owner
            .list_members(&server.id)
            .unwrap()
            .into_iter()
            .find(|m| m.id == id)
            .and_then(|m| m.connection)
    };
    let me = owner.get_identity().unwrap().unwrap().id;
    assert_eq!(connection(&guest_id), Some(Connection::Relay));
    assert_eq!(connection(&me), None);
    net.direct.lock().unwrap().insert(key(&guest_id));
    events.take();
    owner.sync_now().unwrap();
    assert!(
        events.take().iter().any(|e| matches!(e, Event::MembersChanged { .. })),
        "relay to direct"
    );
    assert_eq!(connection(&guest_id), Some(Connection::Direct));
    net.direct.lock().unwrap().clear();
    owner.sync_now().unwrap();
    assert!(
        events.take().iter().any(|e| matches!(e, Event::MembersChanged { .. })),
        "direct to relay"
    );

    // Nothing changed: nothing announced. Then the guest goes offline.
    owner.sync_now().unwrap();
    assert!(!events.take().iter().any(|e| matches!(e, Event::MembersChanged { .. })));
    net.online.lock().unwrap().remove(&key(&guest_id));
    owner.sync_now().unwrap();
    assert!(events.take().iter().any(|e| matches!(e, Event::MembersChanged { .. })));
    assert_eq!(presence(&guest_id), Some(Presence::Offline));
    assert_eq!(connection(&guest_id), None, "offline: no connection");
}

/// A secret store that always fails, like Linux without a Secret Service.
struct NoKeyring;

impl identity::SecretStore for NoKeyring {
    fn load(&self, _: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, identity::StoreError> {
        Err(identity::StoreError("no Secret Service".into()))
    }

    fn save(&self, _: &str, _: &[u8]) -> Result<(), identity::StoreError> {
        Err(identity::StoreError("no Secret Service".into()))
    }

    fn delete(&self, _: &str) -> Result<(), identity::StoreError> {
        Err(identity::StoreError("no Secret Service".into()))
    }
}

/// QA-20: no usable OS keychain. The core still starts, and says
/// `keyring-unavailable` instead of crashing or looking like a fresh install.
#[test]
fn no_keyring_is_its_own_error() {
    let core = Core::open(
        Config { db_path: None, app_version: "test".into() },
        Ports {
            secrets: Arc::new(NoKeyring),
            network: Arc::new(LoopbackNetwork::new()),
            events: Arc::new(CollectingSink::new()),
            clock: Arc::new(SystemClock),
            cipher: Arc::new(PendingGroupKeys),
        },
    )
    .expect("the core starts without a keychain");
    assert_eq!(core.get_identity().unwrap_err().code, ErrorCode::KeyringUnavailable);
    assert_eq!(core.create_identity(adult()).unwrap_err().code, ErrorCode::KeyringUnavailable);
    let reply = core.handle(r#"{"cmd":"getIdentity"}"#);
    assert_eq!(reply, r#"{"error":{"code":"keyring-unavailable"}}"#);
    assert!(core.get_app_info().is_ok(), "the rest of the core still answers");
}

/// A keychain that fails until it comes up, like a Secret Service started
/// after the core.
struct LateKeyring {
    up: std::sync::atomic::AtomicBool,
    inner: MemoryStore,
}

impl LateKeyring {
    fn check(&self) -> Result<(), identity::StoreError> {
        match self.up.load(std::sync::atomic::Ordering::SeqCst) {
            true => Ok(()),
            false => Err(identity::StoreError("no Secret Service yet".into())),
        }
    }
}

impl identity::SecretStore for LateKeyring {
    fn load(&self, name: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, identity::StoreError> {
        self.check()?;
        self.inner.load(name)
    }

    fn save(&self, name: &str, secret: &[u8]) -> Result<(), identity::StoreError> {
        self.check()?;
        self.inner.save(name, secret)
    }

    fn delete(&self, name: &str) -> Result<(), identity::StoreError> {
        self.check()?;
        self.inner.delete(name)
    }
}

/// QA on 0.4.5: a keychain that was unavailable when the core started and
/// works later is used once it works: `getIdentity` and `createIdentity`
/// stop saying `keyring-unavailable`, and an identity stored before opens.
#[test]
fn a_keychain_that_comes_up_after_the_core_is_used() {
    let keyring = Arc::new(LateKeyring { up: false.into(), inner: MemoryStore::new() });
    let open = || {
        Core::open(
            Config { db_path: None, app_version: "test".into() },
            Ports {
                secrets: keyring.clone(),
                network: Arc::new(LoopbackNetwork::new()),
                events: Arc::new(CollectingSink::new()),
                clock: Arc::new(SystemClock),
                cipher: Arc::new(PendingGroupKeys),
            },
        )
        .expect("the core starts without a keychain")
    };
    let up = |on: bool| keyring.up.store(on, std::sync::atomic::Ordering::SeqCst);

    // No identity yet: down at start, then up. Sign-up works.
    let core = open();
    assert_eq!(core.get_identity().unwrap_err().code, ErrorCode::KeyringUnavailable);
    up(true);
    assert!(core.get_identity().unwrap().is_none(), "signed out, and no error");
    let created = core.create_identity(adult()).unwrap();

    // An identity stored before: down at start, then up. It opens.
    up(false);
    let core = open();
    assert_eq!(core.get_identity().unwrap_err().code, ErrorCode::KeyringUnavailable);
    up(true);
    assert_eq!(core.get_identity().unwrap().unwrap().id, created.identity.id);
}

/// GAP-27 part 2 (TL guard rails, SL 6/7): the core asks sync to reconcile
/// only once its identity is open and its servers loaded, with my
/// identity's tag and the servers I still sync (not a closed one, not one
/// I left). Never on a fresh profile, never while the keychain is locked
/// (it does once it unlocks), never while a restore is bringing servers
/// back.
#[test]
fn the_startup_reconcile_keeps_my_servers_and_never_runs_locked_or_restoring() {
    let world = World::new();
    let dir = std::env::temp_dir().join(format!("api-gap27-reconcile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let calls = || world.network.retained().len();
    let sid = |s: &ServerSummary| ServerId::from_bytes(hex::decode(&s.id).unwrap().try_into().unwrap());

    // A fresh profile reconciles nothing; signing up doesn't either.
    let secrets = Arc::new(MemoryStore::new());
    let path = dir.join("me.db");
    let me = world.peer_with(secrets.clone(), Some(path.clone()), Arc::new(PendingGroupKeys));
    let identity = sign_up(&me, "Me");
    assert_eq!(calls(), 0, "a fresh profile reconciled");
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let kept = me.core.create_server("Kept", AgeRestriction::None).unwrap();
    let closed = me.core.create_server("Closed", AgeRestriction::None).unwrap();
    me.core.close_server(&closed.id).unwrap();
    let left = owner.core.create_server("Left", AgeRestriction::None).unwrap();
    me.core.join_server(&left.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    me.core.sync_now().unwrap();
    me.core.leave_server(&left.id).unwrap();
    drop(me);

    // A restart: one reconcile, my tag, my one synced server.
    let me = world.peer_with(secrets.clone(), Some(path.clone()), Arc::new(PendingGroupKeys));
    let retained = world.network.retained();
    assert_eq!(retained.len(), 1);
    let key = PublicKey::from_bytes(hex::decode(&identity.id).unwrap().try_into().unwrap());
    assert_eq!(retained[0].0, store_identity_tag(&key));
    assert_eq!(retained[0].1, BTreeSet::from([sid(&kept)]), "not the closed one, not the left one");
    drop(me);

    // Locked at start (the keychain is down): nothing; once it is up: once.
    let keyring = Arc::new(LateKeyring { up: true.into(), inner: MemoryStore::new() });
    let late = || {
        Core::open(
            Config { db_path: Some(dir.join("late.db")), app_version: "test".into() },
            Ports {
                secrets: keyring.clone(),
                network: world.network.clone(),
                events: Arc::new(CollectingSink::new()),
                clock: world.clock.clone(),
                cipher: Arc::new(PendingGroupKeys),
            },
        )
        .expect("the core starts")
    };
    let core = late();
    core.create_identity(adult()).unwrap();
    drop(core);
    keyring.up.store(false, std::sync::atomic::Ordering::SeqCst);
    let before = calls();
    let core = late();
    assert_eq!(calls(), before, "reconciled while locked");
    keyring.up.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(core.get_identity().unwrap().is_some());
    assert_eq!(calls(), before + 1, "not reconciled once unlocked");
    drop(core);

    // A restore still bringing servers back: never.
    let restorer = Arc::new(MemoryStore::new());
    let path = dir.join("restore.db");
    let peer = world.peer_with(restorer.clone(), Some(path.clone()), Arc::new(PendingGroupKeys));
    let words = identity::RecoveryPhrase::generate().words().join(" ");
    peer.core.restore_identity(words.split(' ').map(String::from).collect()).unwrap();
    drop(peer);
    let before = calls();
    let _peer = world.peer_with(restorer, Some(path), Arc::new(PendingGroupKeys));
    assert_eq!(calls(), before, "reconciled mid-restore");
    let _ = std::fs::remove_dir_all(&dir);
}

/// GAP-29 RA-5 (#748): a personal invite admits only its key. Anyone else
/// gets the plain `invalid` and uses nothing; while the kick stands its own
/// key gets `removed`; after the owner's undo it joins, once.
#[test]
fn a_personal_invite_admits_only_its_key_and_only_once() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Personal", AgeRestriction::None).unwrap();
    let (guest, other) = (world.peer(), world.peer());
    let guest_id = sign_up(&guest, "Guest").id;
    sign_up(&other, "Other");
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &guest_id).unwrap();
    guest.core.sync_now().unwrap();
    assert!(guest.core.list_servers().unwrap().is_empty());

    // The test clock ticks a millisecond on every read: a second's margin.
    const HOUR: u64 = 3_600_000;
    let now = *world.clock.0.lock().unwrap();
    for expires in [Some(now), Some(now + 72 * HOUR + 1_000)] {
        assert!(owner.core.create_personal_invite(&server.id, &guest_id, expires).is_err());
    }
    let made = owner.core.create_personal_invite(&server.id, &guest_id, None).unwrap();
    assert_eq!(made.max_uses, Some(1));
    let expires = made.expires_at.unwrap();
    assert!(expires > now + 24 * HOUR && expires < now + 24 * HOUR + 1_000, "24 h by default");
    // Not the server's link.
    let summary = owner.core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap();
    assert!(!summary.invite_link.contains(&made.id));

    let status = |peer: &Peer, link: &str| {
        peer.events.take();
        peer.core.join_server(link).unwrap();
        peer.events.take().into_iter().rev().find_map(|e| match e {
            Event::JoinStatus(status) => Some(status),
            _ => None,
        })
    };
    let joined = |peer: &Peer| peer.core.list_servers().unwrap().iter().any(|s| s.id == server.id);
    for link in [&made.short_link, &made.link] {
        assert!(matches!(status(&other, link), Some(JoinStatus::Invalid { .. })), "another key");
        assert!(!joined(&other));
    }
    assert!(matches!(status(&guest, &made.short_link), Some(JoinStatus::Removed { .. })));

    owner.core.undo_kick(&server.id, &guest_id).unwrap();
    assert!(matches!(status(&guest, &made.short_link), Some(JoinStatus::Joined { .. })));
    assert!(joined(&guest));
    owner.core.sync_now().unwrap();
    let listed = owner.core.list_invites(&server.id).unwrap();
    assert_eq!(listed.iter().find(|i| i.id == made.id).unwrap().uses, 1, "one use, the guest's");

    // Used up: nobody else gets in through it.
    assert!(!matches!(status(&other, &made.link), Some(JoinStatus::Joined { .. })));
    assert!(!joined(&other));
}

/// T8-02 piece 4: a short link joins (the envelope fetched, opened and
/// checked), junk under its handle doesn't stop a join (C3), a forged
/// publication is refused (C1), and the envelope stops being served when
/// its invite is used up, revoked or expired (S1).
#[test]
fn a_removed_account_is_told_so_by_a_short_link_too() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Short", AgeRestriction::None).unwrap();
    let (guest, other) = (world.peer(), world.peer());
    let guest_id = sign_up(&guest, "Guest").id;
    sign_up(&other, "Other");
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&server.id, &guest_id).unwrap();
    guest.core.sync_now().unwrap();
    assert!(guest.core.list_servers().unwrap().is_empty());

    let made = owner.core.create_invite(&server.id, None, None).unwrap();
    guest.events.take();
    guest.core.join_server(&made.short_link).unwrap();
    assert!(matches!(
        guest.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Removed { .. }))
    ));
    assert!(guest.core.list_servers().unwrap().is_empty());
    // The same link for anyone else: a normal join, nothing about the kick.
    other.core.join_server(&made.short_link).unwrap();
    assert_eq!(other.core.list_servers().unwrap().len(), 1);
}

#[test]
fn short_links_join_and_die_with_their_invite() {
    use api::crypto::invite::{handle, seal, InvitePublication};
    use api::invite_link::{parse, InviteLink};

    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Short", AgeRestriction::None).unwrap();
    let server_id = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let made = owner.core.create_invite(&server.id, Some(common::NOW_MS + 3_600_000), Some(2)).unwrap();
    let invite_id = records::RecordId::from_bytes(hex::decode(&made.id).unwrap().try_into().unwrap());

    // Short, and shown again to its inviter; the v0 link is still made.
    let payload = made.short_link.strip_prefix("mvs://join/").unwrap();
    assert!(payload.len() <= 51 && !payload.contains('/'), "{} characters", payload.len());
    assert!(made.link.contains(&made.id));
    let listed = owner.core.list_invites(&server.id).unwrap();
    assert_eq!(listed.iter().find(|i| i.id == made.id).unwrap().short_link, made.short_link);
    let Ok(InviteLink::V1 { key, .. }) = parse(&made.short_link) else { panic!("not a v1 link") };
    let h = handle(&key);

    // Someone joins by it.
    let joined = |peer: &Peer| peer.core.list_servers().unwrap().iter().any(|s| s.id == server.id);
    let guest = world.peer();
    sign_up(&guest, "Guest");
    guest.core.join_server(&made.short_link).unwrap();
    assert!(joined(&guest), "joined by the short link");
    owner.core.sync_now().unwrap();

    // Only junk under the handle: garbage, and a publication with the right
    // k and envelope shape but signed by someone else. No join.
    world.network.drop_invite(h);
    world.network.serve_invite(server_id, h, b"junk", false);
    let forged_envelope = seal(&key, &server_id, &invite_id, &[0; 32]);
    let forged = InvitePublication::sign(&SigningKey::from_bytes(&[9; 32]), invite_id, h, forged_envelope).unwrap();
    world.network.serve_invite(server_id, h, &forged.encode(), false);
    let third = world.peer();
    sign_up(&third, "Third");
    third.core.join_server(&made.short_link).unwrap();
    assert!(!joined(&third), "joined on a forged publication");
    // The owner's next round serves the real one again, after the junk: it joins.
    owner.core.sync_now().unwrap();
    third.core.join_server(&made.short_link).unwrap();
    assert!(joined(&third), "the junk blocked the real answer");

    // That was its second use: used up, so no longer served or listed.
    owner.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();
    // Only the junk planted above is left under the handle.
    let left = world.network.fetch_invite(h);
    assert!(!left.iter().filter_map(|p| InvitePublication::decode(p)).any(|p| p != forged), "a used-up invite is still served");
    let listed = owner.core.list_invites(&server.id).unwrap();
    assert!(listed.iter().find(|i| i.id == made.id).unwrap().short_link.is_empty());

    // Revoked: gone at once.
    let open = owner.core.create_invite(&server.id, None, None).unwrap();
    let Ok(InviteLink::V1 { key, .. }) = parse(&open.short_link) else { panic!("not a v1 link") };
    assert_eq!(world.network.fetch_invite(handle(&key)).len(), 1);
    owner.core.revoke_invite(&server.id, &open.id).unwrap();
    assert!(world.network.fetch_invite(handle(&key)).is_empty(), "served after a revoke");

    // Expired: gone at the next round.
    let soon = owner.core.create_invite(&server.id, Some(common::NOW_MS + 7_200_000), None).unwrap();
    let Ok(InviteLink::V1 { key, .. }) = parse(&soon.short_link) else { panic!("not a v1 link") };
    assert_eq!(world.network.fetch_invite(handle(&key)).len(), 1);
    *world.clock.0.lock().unwrap() += 10_000_000;
    owner.core.sync_now().unwrap();
    assert!(world.network.fetch_invite(handle(&key)).is_empty(), "served after it expired");
}

/// T8-02 + #261: closing a server stops its short links at once
/// (`stop_using`), and later rounds don't serve them again while it stays
/// listed, closed.
#[test]
fn a_closed_servers_short_links_stop() {
    use api::crypto::invite::handle;
    use api::invite_link::{parse, InviteLink};

    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Closing", AgeRestriction::None).unwrap();
    let made = owner.core.create_invite(&server.id, None, None).unwrap();
    let Ok(InviteLink::V1 { key, .. }) = parse(&made.short_link) else { panic!("not a v1 link") };
    assert_eq!(world.network.fetch_invite(handle(&key)).len(), 1);
    owner.core.close_server(&server.id).unwrap();
    assert!(world.network.fetch_invite(handle(&key)).is_empty(), "served after the close");
    owner.core.sync_now().unwrap();
    assert!(world.network.fetch_invite(handle(&key)).is_empty(), "served again while closed");
}

/// A joiner's network that records which servers it was told to close.
struct ClosingNet {
    world: Arc<LoopbackNetwork>,
    closed: std::sync::Mutex<Vec<ServerId>>,
}

impl Network for ClosingNet {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }

    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.world.fetch(server)
    }

    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        self.world.fetch_invite(handle)
    }

    fn close_server(&self, server: ServerId) {
        self.closed.lock().unwrap().push(server);
    }
}

/// GAP-27: every way out of a server ends in the network's `close_server`
/// (the store.db purge): my leave (once delivered), the owner's close (for
/// the owner, and for a member who reads it), and an age removal.
#[test]
fn a_leave_a_close_and_an_age_removal_each_close_the_server_in_sync() {
    let world = World::new();
    let closing = |name: &str, birth_date: &str| {
        let net = Arc::new(ClosingNet { world: world.network.clone(), closed: Default::default() });
        let peer = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
        let input = NewIdentityInput { birth_date: birth_date.into(), ..adult() };
        let created = peer.core.create_identity(input).unwrap();
        assert!(answer(&peer, &created.words, &[]).1.unwrap().ok);
        let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
        peer.core.update_profile(profile).unwrap();
        (peer, net)
    };
    let id_of = |s: &ServerSummary| ServerId::from_bytes(hex::decode(&s.id).unwrap().try_into().unwrap());
    let (owner, owner_net) = closing("Owner", "1990-05-01");

    // A leave.
    let left = owner.core.create_server("Left", AgeRestriction::None).unwrap();
    let (leaver, leaver_net) = closing("Leaver", "1990-05-01");
    leaver.core.join_server(&left.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    leaver.core.sync_now().unwrap();
    assert!(leaver_net.closed.lock().unwrap().is_empty());
    leaver.core.leave_server(&left.id).unwrap();
    assert_eq!(*leaver_net.closed.lock().unwrap(), [id_of(&left)], "a leave closes it");

    // The owner's close, and a member reading it.
    let closed = owner.core.create_server("Closed", AgeRestriction::None).unwrap();
    let (member, member_net) = closing("Member", "1990-05-01");
    member.core.join_server(&closed.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    member.core.sync_now().unwrap();
    assert!(owner_net.closed.lock().unwrap().is_empty());
    owner.core.close_server(&closed.id).unwrap();
    assert_eq!(*owner_net.closed.lock().unwrap(), [id_of(&closed)], "the owner's close closes it");
    member.core.sync_now().unwrap();
    assert_eq!(*member_net.closed.lock().unwrap(), [id_of(&closed)], "reading the close closes it");

    // An age removal: a minor in a server raised to 18+.
    let adults = owner.core.create_server("Adults", AgeRestriction::None).unwrap();
    let (minor, minor_net) = closing("Minor", "2009-06-01");
    minor.core.join_server(&adults.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    minor.core.sync_now().unwrap();
    owner.core.set_age_restriction(&adults.id, AgeRestriction::Eighteen).unwrap();
    minor.core.sync_now().unwrap();
    assert!(minor.core.list_servers().unwrap().is_empty());
    // It leaves: the sync subscription stays until the leave outbox has
    // delivered the Leave (next round), then closes.
    minor.core.sync_now().unwrap();
    assert_eq!(*minor_net.closed.lock().unwrap(), [id_of(&adults)], "an age removal closes it");
}

/// Tech lead (#263): a forged answer that fails the join closes the server
/// it made us open, so nothing stays subscribed for it.
#[test]
fn a_failed_short_link_join_closes_its_candidate() {
    use api::crypto::invite::{handle, seal, InvitePublication};
    use api::invite_link::{parse, InviteLink};

    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Candidate", AgeRestriction::None).unwrap();
    let server_id = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let made = owner.core.create_invite(&server.id, None, None).unwrap();
    let invite_id = records::RecordId::from_bytes(hex::decode(&made.id).unwrap().try_into().unwrap());
    let Ok(InviteLink::V1 { key, .. }) = parse(&made.short_link) else { panic!("not a v1 link") };
    let h = handle(&key);
    // Only a forgery under the handle: right k, signed by someone else.
    world.network.drop_invite(h);
    let forged = seal(&key, &server_id, &invite_id, &[0; 32]);
    let forged = InvitePublication::sign(&SigningKey::from_bytes(&[9; 32]), invite_id, h, forged).unwrap();
    world.network.serve_invite(server_id, h, &forged.encode(), false);

    let net = Arc::new(ClosingNet { world: world.network.clone(), closed: Default::default() });
    let joiner = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&joiner, "Joiner");
    joiner.core.join_server(&made.short_link).unwrap();
    assert!(joiner.core.list_servers().unwrap().is_empty());
    assert_eq!(*net.closed.lock().unwrap(), [server_id], "the candidate stayed open");
}

/// #208: invites made, listed and revoked; moderator and up, and a revoke
/// only by the invite's author or someone ranked above it.
#[test]
fn invites_are_made_listed_and_revoked() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let guest = world.peer();
    let guest_id = sign_up(&guest, "Guest").id;
    let server = owner.core.create_server("Doors", AgeRestriction::None).unwrap();
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    guest.core.sync_now().unwrap();

    // A member can't make or list invites.
    assert_eq!(
        guest.core.create_invite(&server.id, None, None).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(guest.core.list_invites(&server.id).unwrap_err().code, ErrorCode::NotAllowed);

    // The owner makes one with a limit and an expiry; one in the past is refused.
    let at = common::NOW_MS + 3_600_000;
    assert_eq!(
        owner.core.create_invite(&server.id, Some(common::NOW_MS), None).unwrap_err().code,
        ErrorCode::BadRequest
    );
    owner.events.take();
    let made = owner.core.create_invite(&server.id, Some(at), Some(2)).unwrap();
    assert_eq!((made.expires_at, made.max_uses), (Some(at), Some(2)));
    assert!(made.link.starts_with("mvs://join/") && made.link.contains(&made.id));
    assert!(names(&owner.events.take()).contains(&"server.updated"));

    // Someone joins through it: one use.
    let third = world.peer();
    sign_up(&third, "Third");
    third.core.join_server(&made.link).unwrap();
    owner.core.sync_now().unwrap();
    let invites = owner.core.list_invites(&server.id).unwrap();
    assert_eq!(invites.len(), 2);
    let listed = invites.iter().find(|i| i.id == made.id).unwrap();
    assert_eq!(
        (listed.created_by.as_str(), listed.expires_at, listed.max_uses, listed.uses),
        (server.owner_id.as_str(), Some(at), 2, 1)
    );
    assert!(!listed.revoked);

    // Revoked once; then it's gone, and so is a bad ID.
    owner.core.revoke_invite(&server.id, &made.id).unwrap();
    let invites = owner.core.list_invites(&server.id).unwrap();
    assert!(invites.iter().find(|i| i.id == made.id).unwrap().revoked);
    assert_eq!(
        owner.core.revoke_invite(&server.id, &made.id).unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(owner.core.revoke_invite(&server.id, "zz").unwrap_err().code, ErrorCode::NotFound);

    // A moderator revokes their own invite, not the owner's.
    owner.core.grant_role(&server.id, &guest_id, Role::Moderator).unwrap();
    guest.core.sync_now().unwrap();
    let first = owner.core.list_invites(&server.id).unwrap().remove(0);
    assert_eq!(
        guest.core.revoke_invite(&server.id, &first.id).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    let mine = guest.core.create_invite(&server.id, None, None).unwrap();
    assert_eq!((mine.expires_at, mine.max_uses), (None, None));
    guest.core.revoke_invite(&server.id, &mine.id).unwrap();
}

/// Voice transport inside the process: blobs queue until `pump`.
#[derive(Default)]
struct VoiceHub {
    queue: std::sync::Mutex<Vec<(PublicKey, PublicKey, Vec<u8>)>>,
    relay_only: std::sync::atomic::AtomicBool,
    /// G-81: the voice frames handed to the node.
    frames: std::sync::Mutex<Vec<sync::VoiceFrame>>,
    /// G-81: every call the node was told about (`None`: none).
    media_calls: std::sync::Mutex<Vec<Option<sync::VoiceCall>>>,
    /// G-81: a frame tried from inside `set_media_call(None)`, through
    /// this handle: it must be dropped, since the gate closes first (SL).
    probe: std::sync::Mutex<Option<(api::VoiceFrames, serde_json::Value)>>,
}

struct HubPort {
    hub: Arc<VoiceHub>,
    me: PublicKey,
}

impl VoiceNet for HubPort {
    fn relay_only(&self) -> bool {
        self.hub.relay_only.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn send(&self, to: PublicKey, blob: Vec<u8>) {
        assert!(blob.len() <= 16 * 1024);
        self.hub.queue.lock().unwrap().push((self.me, to, blob));
    }

    fn media_frame(&self, frame: sync::VoiceFrame) {
        self.hub.frames.lock().unwrap().push(frame);
    }

    fn set_media_call(&self, call: Option<sync::VoiceCall>) {
        if call.is_none() {
            let probe = self.hub.probe.lock().unwrap().clone();
            if let Some((frames, args)) = probe {
                frames.take(Some(&args));
            }
        }
        self.hub.media_calls.lock().unwrap().push(call);
    }
}

fn user_key(id: &str) -> PublicKey {
    PublicKey::from_bytes(hex::decode(id).unwrap().try_into().unwrap())
}

impl VoiceHub {
    fn connect(self: &Arc<Self>, peer: &Peer, id: &str) {
        peer.core.set_voice(Arc::new(HubPort { hub: self.clone(), me: user_key(id) }));
    }

    /// Delivers until nothing is queued; returns what was delivered.
    fn pump(&self, peers: &[(&str, &Peer)]) -> Vec<(PublicKey, PublicKey, Vec<u8>)> {
        let mut delivered = Vec::new();
        loop {
            let batch = std::mem::take(&mut *self.queue.lock().unwrap());
            if batch.is_empty() {
                return delivered;
            }
            for (from, to, blob) in batch {
                if let Some((_, peer)) = peers.iter().find(|(id, _)| user_key(id) == to) {
                    peer.core.voice_received(Some(from), &blob);
                }
                delivered.push((from, to, blob));
            }
        }
    }
}

fn call_states(events: Vec<Event>) -> Vec<CallState> {
    events
        .into_iter()
        .filter_map(|e| match e {
            Event::CallState(state) => Some(state),
            _ => None,
        })
        .collect()
}

fn who(state: &CallState) -> Vec<&str> {
    state.participants.iter().map(|p| p.identity.as_str()).collect()
}

const SDP: &str = "v=0\r\na=fingerprint:sha-256 AB:CD:EF\r\na=setup:actpass\r\n";

/// Voice B: join, see each other, signal (verified only), mute, leave,
/// time out; nothing forged or replayed gets through.
#[test]
fn a_call_between_members() {
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let alice = world.peer();
    let alice_id = sign_up(&alice, "Alice").id;
    let bob = world.peer();
    let bob_id = sign_up(&bob, "Bob").id;
    let server = owner.core.create_server("Talk", AgeRestriction::None).unwrap();
    for peer in [&alice, &bob] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    for peer in [&owner, &alice, &bob] {
        peer.core.sync_now().unwrap();
    }
    let peers = [(owner_id.as_str(), &owner), (alice_id.as_str(), &alice), (bob_id.as_str(), &bob)];

    // No transport yet: not-implemented. Then relay-only: calls are off.
    let create = |peer: &Peer| peer.core.create_voice_room(&server.id);
    assert_eq!(create(&owner).unwrap_err().code, ErrorCode::NotImplemented);
    for (id, peer) in peers {
        hub.connect(peer, id);
    }
    hub.relay_only.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(create(&owner).unwrap_err().code, ErrorCode::RelayOnly);
    hub.relay_only.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(owner.core.join_call(&"ab".repeat(32)).unwrap_err().code, ErrorCode::NotFound);
    // Calls happen only in rooms: a text channel is not-allowed.
    let general = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    assert_eq!(owner.core.join_call(&general).unwrap_err().code, ErrorCode::NotAllowed);
    // No rooms yet; an unknown server is not-found.
    assert!(bob.core.list_voice_rooms(&server.id).unwrap().is_empty());
    assert_eq!(bob.core.list_voice_rooms(&"ab".repeat(32)).unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(
        owner.core.create_voice_room(&"ab".repeat(32)).unwrap_err().code,
        ErrorCode::NotFound
    );

    // The owner creates a room, then Alice joins it; each sees both.
    let state = create(&owner).unwrap();
    let room = state.channel_id.clone();
    assert_ne!(general, room);
    assert_eq!((who(&state), state.full), (vec![owner_id.as_str()], false));
    assert!(owner.core.in_call());
    hub.pump(&peers);
    let state = alice.core.join_call(&room).unwrap();
    assert_eq!(who(&state), [alice_id.as_str(), owner_id.as_str()]);
    owner.events.take();
    hub.pump(&peers);
    let seen = call_states(owner.events.take());
    assert_eq!(who(seen.last().unwrap()), [owner_id.as_str(), alice_id.as_str()]);

    // Bob isn't in the call but sees the room: one voice.rooms at his tick,
    // and the same from listVoiceRooms. The owner created it, joined first,
    // and is its master; members by joinedAt.
    bob.events.take();
    bob.core.voice_tick();
    let rooms = voice_rooms(bob.events.take());
    assert_eq!(rooms.len(), 1);
    let inside: Vec<&str> = rooms[0].members.iter().map(|m| m.user_id.as_str()).collect();
    assert_eq!(inside, [owner_id.as_str(), alice_id.as_str()]);
    assert_eq!(
        (rooms[0].server_id.as_str(), rooms[0].room_id.as_str()),
        (server.id.as_str(), room.as_str())
    );
    assert_eq!((rooms[0].master_id.as_str(), rooms[0].creator_id.as_str()), (owner_id.as_str(), owner_id.as_str()));
    assert_eq!((rooms[0].name.clone(), rooms[0].limit), (None, 5));
    assert_eq!(bob.core.list_voice_rooms(&server.id).unwrap(), rooms);
    let json = serde_json::to_value(&rooms[0]).unwrap();
    assert_eq!(json["members"][0].as_object().unwrap().len(), 3, "more than id, muted and joinedAt");
    assert!(json.get("name").is_none(), "a default name is absent");

    // Only the master (or the owner) renames: Bob may not; the owner, the
    // master here, may, and everyone sees it.
    let code = bob.core.edit_voice_room(&room, Some("Bob's".into()), None).unwrap_err().code;
    assert_eq!(code, ErrorCode::NotAllowed);
    owner.core.edit_voice_room(&room, Some("Talk".into()), Some(4)).unwrap();
    hub.pump(&peers);
    let seen = bob.core.list_voice_rooms(&server.id).unwrap();
    assert_eq!((seen[0].name.as_deref(), seen[0].limit), (Some("Talk"), 4));

    // Signalling: only to a participant, offers and answers with a fingerprint.
    assert_eq!(
        alice.core.send_signal(&bob_id, SignalKind::Offer, SDP.into()).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    assert_eq!(
        alice.core.send_signal(&owner_id, SignalKind::Offer, "v=0\r\n".into()).unwrap_err().code,
        ErrorCode::BadRequest
    );
    let big = "x".repeat(12 * 1024 + 1);
    assert_eq!(
        alice.core.send_signal(&owner_id, SignalKind::Ice, big).unwrap_err().code,
        ErrorCode::BadRequest
    );
    assert_eq!(
        bob.core.send_signal(&owner_id, SignalKind::Offer, SDP.into()).unwrap_err().code,
        ErrorCode::NotAllowed
    );
    alice.core.send_signal(&owner_id, SignalKind::Offer, SDP.into()).unwrap();
    let delivered = hub.pump(&peers);
    let signals: Vec<Event> =
        owner.events.take().into_iter().filter(|e| matches!(e, Event::CallSignal { .. })).collect();
    assert_eq!(
        signals,
        [Event::CallSignal {
            from: alice_id.clone(),
            kind: SignalKind::Offer,
            payload: SDP.into(),
            fingerprint_verified: true,
        }]
    );

    // The same blob again (a replay), and one changed in transit: dropped.
    let (from, _, blob) = delivered.last().unwrap().clone();
    owner.core.voice_received(Some(from), &blob);
    let changed = String::from_utf8(blob.clone()).unwrap().replace("AB:CD:EF", "AB:CD:EE");
    owner.core.voice_received(Some(from), changed.as_bytes());
    // Signed by Alice, but sync says Bob sent it.
    owner.core.voice_received(Some(user_key(&bob_id)), &blob);
    assert!(owner.events.take().is_empty());

    // Mute shows; leave drops; a quiet participant times out.
    alice.core.set_muted(true).unwrap();
    hub.pump(&peers);
    let seen = call_states(owner.events.take());
    assert!(seen.last().unwrap().participants.iter().any(|p| p.identity == alice_id && p.muted));
    alice.core.leave_call().unwrap();
    alice.core.leave_call().unwrap();
    assert!(!alice.core.in_call());
    assert_eq!(alice.core.set_muted(false).unwrap_err().code, ErrorCode::NotAllowed);
    hub.pump(&peers);
    let seen = call_states(owner.events.take());
    assert_eq!(who(seen.last().unwrap()), [owner_id.as_str()]);

    bob.core.join_call(&room).unwrap();
    hub.pump(&peers);
    *world.clock.0.lock().unwrap() += 31_000;
    owner.events.take();
    owner.core.voice_tick();
    let seen = call_states(owner.events.take());
    assert_eq!(who(seen.last().unwrap()), [owner_id.as_str()], "Bob didn't time out");

    // Relay-only turns on mid-call: the owner leaves at the next tick, says
    // bye, and call.state keeps its shape.
    hub.pump(&peers);
    hub.relay_only.store(true, std::sync::atomic::Ordering::SeqCst);
    owner.events.take();
    owner.core.voice_tick();
    assert!(!owner.core.in_call());
    let seen = call_states(owner.events.take());
    let last = seen.last().unwrap();
    assert_eq!(
        (last.channel_id.as_str(), last.participants.len(), last.full),
        (room.as_str(), 0, false)
    );
    let sent = hub.pump(&peers);
    assert!(
        !sent.is_empty()
            && sent.iter().all(|(from, _, blob)| {
                *from == user_key(&owner_id)
                    && String::from_utf8_lossy(blob).contains(r#"\"kind\":\"bye\""#)
            })
    );
    hub.relay_only.store(false, std::sync::atomic::Ordering::SeqCst);
    owner.core.leave_call().unwrap();
    assert!(!owner.core.in_call());
}

/// G-81 part c (SL on #554): voice frames go out only for the call I'm in.
/// On leave the gate closes before the node hears of it, so a frame that
/// overtakes `leaveCall`, or comes after it, sends nothing.
#[test]
fn leave_then_frame_sends_nothing() {
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let server = owner.core.create_server("Talk", AgeRestriction::None).unwrap();
    hub.connect(&owner, &owner_id);
    let frames = owner.core.voice_frames();
    let frame = |call: &str| serde_json::json!({ "callId": call, "seq": 1, "ts": 960, "data": "AQID" });

    // Not in a call: dropped.
    frames.take(Some(&frame(&"0a".repeat(16))));
    assert!(hub.frames.lock().unwrap().is_empty());

    let state = owner.core.create_voice_room(&server.id).unwrap();
    let call = state.call_id.clone().expect("a call has an ID");
    assert_eq!(call.len(), 32);
    let told = hub.media_calls.lock().unwrap().last().cloned().flatten().expect("the node was told of the call");
    assert_eq!(hex::encode(told.call_id), call);
    frames.take(Some(&frame(&call)));
    assert_eq!(hub.frames.lock().unwrap().len(), 1);
    assert_eq!(hub.frames.lock().unwrap()[0].opus, [1, 2, 3]);
    // Another call's ID: dropped.
    frames.take(Some(&frame(&"0b".repeat(16))));
    assert_eq!(hub.frames.lock().unwrap().len(), 1);

    // Leave: by the time the node is told, the gate is already shut.
    *hub.probe.lock().unwrap() = Some((frames.clone(), frame(&call)));
    owner.core.leave_call().unwrap();
    assert!(hub.media_calls.lock().unwrap().last().is_some_and(Option::is_none), "the node still has the call");
    frames.take(Some(&frame(&call)));
    assert_eq!(hub.frames.lock().unwrap().len(), 1, "a frame went out after leaveCall");

    // A new call has a new ID: the old one's frames still go nowhere.
    let again = owner.core.create_voice_room(&server.id).unwrap().call_id.unwrap();
    assert_ne!(again, call);
    frames.take(Some(&frame(&call)));
    assert_eq!(hub.frames.lock().unwrap().len(), 1);
    owner.core.leave_call().unwrap();
}

/// SL on #556: the app lock shuts the frame gate first, whatever leaving
/// the call does: a frame of the call is dropped and the node has no call.
/// Unlocked, a new call opens it again.
#[test]
fn the_app_lock_shuts_the_frame_gate() {
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let server = owner.core.create_server("Talk", AgeRestriction::None).unwrap();
    hub.connect(&owner, &owner_id);
    let frames = owner.core.voice_frames();
    let frame = |call: &str| serde_json::json!({ "callId": call, "seq": 1, "ts": 960, "data": "AQID" });

    let call = owner.core.create_voice_room(&server.id).unwrap().call_id.unwrap();
    frames.take(Some(&frame(&call)));
    assert_eq!(hub.frames.lock().unwrap().len(), 1);
    owner.core.lock_keys();
    assert!(hub.media_calls.lock().unwrap().last().is_some_and(Option::is_none), "the node still has the call");
    frames.take(Some(&frame(&call)));
    assert_eq!(hub.frames.lock().unwrap().len(), 1, "a frame went out while locked");

    owner.core.unlock_keys();
    let again = owner.core.create_voice_room(&server.id).unwrap().call_id.unwrap();
    frames.take(Some(&frame(&again)));
    assert_eq!(hub.frames.lock().unwrap().len(), 2);
    owner.core.leave_call().unwrap();
}

/// G-81 2a part c (TL): with `--voice-p2p`, a relay-only user can create
/// and join calls (over our circuits only: the node's call, here); without
/// it, calls stay refused while relay-only.
#[test]
fn relay_only_calls_need_the_voice_p2p_flag() {
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let server = owner.core.create_server("Talk", AgeRestriction::None).unwrap();
    hub.connect(&owner, &owner_id);
    hub.relay_only.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(owner.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::RelayOnly);

    owner.core.set_voice_p2p(true);
    let state = owner.core.create_voice_room(&server.id).unwrap();
    assert!(owner.core.in_call());
    let told = hub.media_calls.lock().unwrap().last().cloned().flatten().expect("the node was told of the call");
    assert_eq!(Some(hex::encode(told.call_id)), state.call_id);
    owner.core.leave_call().unwrap();

    // Flag off again: refused as before.
    owner.core.set_voice_p2p(false);
    assert_eq!(owner.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::RelayOnly);
}

/// A network that records each relay-only setting it was given.
struct RelayOnlyNet {
    world: Arc<LoopbackNetwork>,
    applied: std::sync::Mutex<Vec<bool>>,
    /// Each member relay setting (on, daily cap) it was given.
    relays: std::sync::Mutex<Vec<(bool, u32, bool)>>,
    /// R1b: each port-mapping instruction it was given.
    port_maps: std::sync::Mutex<Vec<bool>>,
    /// R1b: the mapping state and R1 verdict it reports.
    map_state: std::sync::Mutex<PortMapStatus>,
    reachable: std::sync::atomic::AtomicBool,
}

impl RelayOnlyNet {
    fn new(world: &Arc<LoopbackNetwork>) -> Arc<RelayOnlyNet> {
        Arc::new(RelayOnlyNet {
            world: world.clone(),
            applied: Default::default(),
            relays: Default::default(),
            port_maps: Default::default(),
            map_state: Default::default(),
            reachable: Default::default(),
        })
    }

    fn applied(&self) -> Vec<bool> {
        self.applied.lock().unwrap().clone()
    }
}

impl Network for RelayOnlyNet {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }

    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.world.fetch(server)
    }

    fn set_relay_only(&self, on: bool) {
        self.applied.lock().unwrap().push(on);
    }

    fn set_member_relay(&self, on: bool, daily_cap_mb: u32, role: bool) {
        self.relays.lock().unwrap().push((on, daily_cap_mb, role));
    }

    fn set_port_map(&self, on: bool) {
        self.port_maps.lock().unwrap().push(on);
    }

    fn port_map_state(&self) -> PortMapStatus {
        *self.map_state.lock().unwrap()
    }

    fn relay_reachable(&self) -> bool {
        self.reachable.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// R1b (PM11, SL; TL's spec): whatever state the network reports, the wire
/// `portMap` carries no address: exactly `on`, `state` and `ask`; `state`
/// holds `kind` (one of six words) and at most a port number; no other
/// string anywhere under it, and none with a '.' or ':'.
#[test]
fn port_map_on_the_wire_never_carries_an_address() {
    let world = World::new();
    let net = RelayOnlyNet::new(&world.network);
    let owner = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&owner, "Owner");
    owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    owner.core.set_port_map(true).unwrap();

    fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::String(s) => out.push(s.clone()),
            serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
            serde_json::Value::Object(o) => o.iter().for_each(|(k, x)| {
                out.push(k.clone());
                strings(x, out)
            }),
            _ => {}
        }
    }
    let kinds = ["off", "asking", "on", "refused", "not-possible", "unavailable"];
    let states = [
        PortMapStatus::Off,
        PortMapStatus::Asking,
        PortMapStatus::On { port: 4100 },
        PortMapStatus::Refused { port: Some(4001) },
        PortMapStatus::Refused { port: None },
        PortMapStatus::NotPossible,
        PortMapStatus::Unavailable { port: Some(65535) },
        PortMapStatus::Unavailable { port: None },
    ];
    let mut seen = std::collections::BTreeSet::new();
    for status in states {
        *net.map_state.lock().unwrap() = status;
        owner.core.sync_now().unwrap();
        let got: serde_json::Value = serde_json::from_str(&owner.core.handle(r#"{"cmd":"getMemberRelay"}"#)).unwrap();
        let pm = got["ok"]["portMap"].as_object().unwrap_or_else(|| panic!("no portMap: {got}"));
        let keys: Vec<&str> = pm.keys().map(String::as_str).collect();
        assert_eq!(keys.len(), 3, "{status:?}: {keys:?}");
        assert!(["on", "state", "ask"].iter().all(|k| pm.contains_key(*k)), "{status:?}: {keys:?}");
        let state = pm["state"].as_object().unwrap();
        assert!(state.keys().all(|k| k == "kind" || k == "port"), "{status:?}: {state:?}");
        let kind = state["kind"].as_str().unwrap();
        assert!(kinds.contains(&kind), "{status:?}: {kind}");
        seen.insert(kind.to_owned());
        if let Some(port) = state.get("port") {
            let port = port.as_u64().unwrap_or_else(|| panic!("{status:?}: port {port}"));
            assert!((1..=65535).contains(&port), "{status:?}: port {port}");
        }
        // The only strings under portMap: its keys and the kind.
        let mut all = Vec::new();
        strings(&serde_json::Value::Object(pm.clone()), &mut all);
        for s in &all {
            assert!(["on", "state", "ask", "kind", "port"].contains(&s.as_str()) || s == kind, "{status:?}: {s:?}");
            assert!(!s.contains('.') && !s.contains(':'), "{status:?}: {s:?}");
        }
    }
    assert_eq!(seen.len(), kinds.len(), "not every kind was driven: {seen:?}");
}

/// R1b (PM1, SL and TL on #646, owner v2 §1): the router is asked only by
/// the person's choice and only while relaying is effective; relay-only (or
/// any pause) removes it at once. The state shows only while mapping; the
/// one-time ask comes under "auto" after 5 min unreachable, and goes once
/// answered.
#[test]
fn port_mapping_follows_the_choice_and_the_relay_gate() {
    let world = World::new();
    let net = RelayOnlyNet::new(&world.network);
    let owner = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&owner, "Owner");
    owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    // The shell's reports (metered and on battery fail closed until sent).
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    let maps = || net.port_maps.lock().unwrap().clone();
    let pm = |peer: &Peer| peer.core.get_member_relay().unwrap().port_map;
    // Off by default, never turned on by the core; no ask while reachable
    // is unknown for less than 5 min.
    assert!(owner.core.get_member_relay().unwrap().effective);
    assert_eq!(pm(&owner), PortMap { on: false, state: PortMapStatus::Off, ask: false });
    assert!(!maps().contains(&true));

    // Unreachable while relaying, for 5 min under "auto": asked once.
    owner.core.sync_now().unwrap();
    advance(&world, 5 * 60_000 + 1);
    owner.core.sync_now().unwrap();
    assert!(pm(&owner).ask, "no one-time ask");
    // The answer is the choice; the ask is gone either way.
    owner.core.set_port_map(true).unwrap();
    assert_eq!((pm(&owner).on, pm(&owner).ask), (true, false));
    assert_eq!(maps().last(), Some(&true), "the router wasn't asked");
    *net.map_state.lock().unwrap() = PortMapStatus::On { port: 4100 };
    owner.core.sync_now().unwrap();
    assert_eq!(pm(&owner).state, PortMapStatus::On { port: 4100 });
    // "Port open, checking…" until R1 proves it (PM5), then reachable.
    assert!(!owner.core.get_member_relay().unwrap().reachable);
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    owner.core.sync_now().unwrap();
    assert!(owner.core.get_member_relay().unwrap().reachable);

    // A pause (relay-only here): removed at once, state off, choice kept.
    owner.core.set_relay_only(true).unwrap();
    assert_eq!(maps().last(), Some(&false), "still mapped while relay-only");
    assert_eq!((pm(&owner).on, pm(&owner).state), (true, PortMapStatus::Off));
    owner.core.set_relay_only(false).unwrap();
    assert_eq!(maps().last(), Some(&true));
    // On battery (RR2) is a pause too: unmapped, then mapped again.
    owner.core.set_on_battery(true).unwrap();
    assert_eq!(maps().last(), Some(&false), "still mapped on battery");
    assert_eq!((pm(&owner).on, pm(&owner).state), (true, PortMapStatus::Off));
    owner.core.set_on_battery(false).unwrap();
    assert_eq!(maps().last(), Some(&true), "not mapped again off battery");
    // Turned off: removed, never asked again.
    owner.core.set_port_map(false).unwrap();
    assert_eq!(maps().last(), Some(&false));
    advance(&world, 10 * 60_000);
    owner.core.sync_now().unwrap();
    assert!(!pm(&owner).ask);

    // Over the wire: a boolean only.
    let wire = |args: &str| -> serde_json::Value {
        serde_json::from_str(&owner.core.handle(&format!(r#"{{"cmd":"setPortMap","args":{args}}}"#))).unwrap()
    };
    assert_eq!(wire(r#"{"on":true}"#)["ok"]["portMap"]["on"], true);
    for bad in [r#"{"on":"yes"}"#, r#"{}"#, r#"{"on":true,"x":1}"#] {
        assert_eq!(wire(bad)["error"]["code"], "bad-request", "{bad}");
    }

    // Refused and unavailable carry the listen port for the UX's manual
    // forwarding line; left out while not listening.
    let state = || -> serde_json::Value {
        owner.core.sync_now().unwrap();
        let got: serde_json::Value = serde_json::from_str(&owner.core.handle(r#"{"cmd":"getMemberRelay"}"#)).unwrap();
        got["ok"]["portMap"]["state"].clone()
    };
    *net.map_state.lock().unwrap() = PortMapStatus::Refused { port: Some(4001) };
    assert_eq!(state(), serde_json::json!({ "kind": "refused", "port": 4001 }));
    *net.map_state.lock().unwrap() = PortMapStatus::Unavailable { port: Some(4001) };
    assert_eq!(state(), serde_json::json!({ "kind": "unavailable", "port": 4001 }));
    *net.map_state.lock().unwrap() = PortMapStatus::Unavailable { port: None };
    assert_eq!(state(), serde_json::json!({ "kind": "unavailable" }));
}

/// The rooms of every `voice.rooms` event, in order.
fn voice_rooms(events: Vec<Event>) -> Vec<VoiceRoom> {
    events
        .into_iter()
        .filter_map(|e| match e {
            Event::VoiceRooms { rooms, .. } => Some(rooms),
            _ => None,
        })
        .flatten()
        .collect()
}

/// GAP-6r: `setRelayOnly` is stored, given to the network at start and on
/// each change, ends my call (with a bye), refuses calls while on, and is
/// shown up front on `getAppInfo`, `listVoiceRooms`, `voice.rooms` and
/// `call.state`. It survives a restart.
#[test]
fn relay_only_is_stored_applied_and_turns_calls_off() {
    let dir = std::env::temp_dir().join(format!("mvs-api-relayonly-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.db");
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let net = RelayOnlyNet::new(&world.network);
    let open = |net: Arc<RelayOnlyNet>, secrets: Arc<MemoryStore>| {
        world.peer_on(net, secrets, Some(db.clone()), Arc::new(PendingGroupKeys))
    };
    let owner = open(net.clone(), Arc::new(MemoryStore::new()));
    let owner_id = sign_up(&owner, "Owner").id;
    let alice = world.peer();
    let alice_id = sign_up(&alice, "Alice").id;
    let server = owner.core.create_server("Quiet", AgeRestriction::None).unwrap();
    alice.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    alice.core.sync_now().unwrap();
    let peers = [(owner_id.as_str(), &owner), (alice_id.as_str(), &alice)];
    for (id, peer) in peers {
        hub.connect(peer, id);
    }

    // Off by default, and the network was told so at start.
    assert_eq!(net.applied(), [false]);
    assert!(!owner.core.get_app_info().unwrap().relay_only);
    let state = owner.core.create_voice_room(&server.id).unwrap();
    assert!(!state.relay_only);
    assert!(!owner.core.list_voice_rooms(&server.id).unwrap()[0].relay_only);
    let room = state.channel_id.clone();
    hub.pump(&peers);
    alice.core.join_call(&room).unwrap();
    hub.pump(&peers);
    assert!(owner.core.in_call());

    // On, through the dispatcher: my call ends at once with a bye, and the
    // ended call.state says why.
    owner.events.take();
    let answer: serde_json::Value =
        serde_json::from_str(&owner.core.handle(r#"{"cmd":"setRelayOnly","args":{"on":true}}"#))
            .unwrap();
    assert_eq!(answer, serde_json::json!({ "ok": null }));
    assert!(!owner.core.in_call());
    let ended = call_states(owner.events.take());
    let last = ended.last().expect("a call.state for the ended call");
    assert_eq!((last.participants.len(), last.relay_only), (0, true));
    let sent = hub.pump(&peers);
    assert!(sent.iter().any(|(from, to, blob)| {
        *from == user_key(&owner_id)
            && *to == user_key(&alice_id)
            && String::from_utf8_lossy(blob).contains(r#"\"kind\":\"bye\""#)
    }));
    assert_eq!(net.applied(), [false, true]);

    // Up front: app info, the room, and one voice.room per server at the
    // next tick. Joining is refused.
    assert!(owner.core.get_app_info().unwrap().relay_only);
    // Alice is still in the room, so it lives on.
    assert!(owner.core.list_voice_rooms(&server.id).unwrap()[0].relay_only);
    owner.core.voice_tick();
    let rooms = voice_rooms(owner.events.take());
    assert_eq!(rooms.len(), 1);
    assert!(rooms[0].relay_only && rooms[0].server_id == server.id);
    assert_eq!(owner.core.join_call(&room).unwrap_err().code, ErrorCode::RelayOnly);
    assert_eq!(owner.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::RelayOnly);
    // Another member's setting is theirs: Alice's room isn't relay-only.
    assert!(!alice.core.list_voice_rooms(&server.id).unwrap()[0].relay_only);

    // A restart keeps it: read before the network starts, and given to the
    // network as the core opens.
    let secrets = owner.secrets.clone();
    drop(owner);
    assert!(api::stored_relay_only(&db));
    let net = RelayOnlyNet::new(&world.network);
    let owner = open(net.clone(), secrets);
    assert_eq!(net.applied(), [true]);
    assert!(owner.core.get_app_info().unwrap().relay_only);
    hub.connect(&owner, &owner_id);
    assert_eq!(owner.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::RelayOnly);

    // Off again: applied, stored, and calls work.
    owner.core.set_relay_only(false).unwrap();
    assert_eq!(net.applied(), [true, false]);
    assert!(!api::stored_relay_only(&db));
    assert!(!owner.core.create_voice_room(&server.id).unwrap().relay_only);
    assert!(!owner.core.list_voice_rooms(&server.id).unwrap()[0].relay_only);
    owner.core.leave_call().unwrap();

    // A database that can't be opened: on (fails closed, see the unit test).
    assert!(api::stored_relay_only(&dir.join("missing").join("core.db")));
    drop(owner);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Voice B: 5 is the cap; a kicked member's hello doesn't count.
#[test]
fn a_call_holds_five_and_kicked_members_are_ignored() {
    let world = World::new();
    let hub = Arc::new(VoiceHub::default());
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let server = owner.core.create_server("Crowd", AgeRestriction::None).unwrap();
    let mut others = Vec::new();
    for n in 0..6 {
        let peer = world.peer();
        let id = sign_up(&peer, &format!("P{n}")).id;
        peer.core.join_server(&server.invite_link).unwrap();
        others.push((id, peer));
    }
    owner.core.sync_now().unwrap();
    for (_, peer) in &others {
        peer.core.sync_now().unwrap();
    }
    hub.connect(&owner, &owner_id);
    for (id, peer) in &others {
        hub.connect(peer, id);
    }
    let mut peers: Vec<(&str, &Peer)> = vec![(owner_id.as_str(), &owner)];
    peers.extend(others.iter().map(|(id, peer)| (id.as_str(), peer)));

    let room = owner.core.create_voice_room(&server.id).unwrap().channel_id;
    hub.pump(&peers);
    for (_, peer) in &others[..4] {
        peer.core.join_call(&room).unwrap();
        hub.pump(&peers);
    }
    let state = owner.core.join_call(&room).unwrap();
    assert_eq!((state.participants.len(), state.full), (5, true));
    let (_, sixth) = &others[4];
    assert_eq!(sixth.core.join_call(&room).unwrap_err().code, ErrorCode::CallFull);
    assert!(!sixth.core.in_call());

    // P0 is kicked; before it learns, its hellos go out and are ignored.
    let (kicked_id, kicked) = &others[0];
    owner.core.kick_member(&server.id, kicked_id).unwrap();
    owner.events.take();
    owner.core.voice_tick();
    let seen = call_states(owner.events.take());
    assert_eq!(seen.last().unwrap().participants.len(), 4);
    *world.clock.0.lock().unwrap() += 11_000;
    kicked.core.voice_tick();
    hub.pump(&peers);
    let state = owner.core.join_call(&room).unwrap();
    assert!(!who(&state).contains(&kicked_id.as_str()));
    let roster = owner.core.list_voice_rooms(&server.id).unwrap().remove(0);
    assert!(!roster.members.iter().any(|m| &m.user_id == kicked_id));
    assert!(roster.members.len() <= 5);

    // Once P0 reads its kick: no roster for it, by command or event.
    kicked.core.sync_now().unwrap();
    kicked.events.take();
    kicked.core.voice_tick();
    assert!(!kicked.events.take().iter().any(|e| matches!(e, Event::VoiceRooms { .. })));
    let code = kicked.core.list_voice_rooms(&server.id).unwrap_err().code;
    assert!(matches!(code, ErrorCode::NotFound | ErrorCode::NotAllowed), "{code:?}");
}

/// Server lifecycle (#229, #251), api piece: who may rename, leave and
/// delete; the rollout gate (an older member, or one with no profile post,
/// gives `update-needed` before anything is signed); and the purge.
#[test]
fn servers_are_renamed_left_and_deleted_behind_the_rollout_gate() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let guest = world.peer();
    let guest_id = sign_up(&guest, "Guest").id;
    let third = world.peer();
    sign_up(&third, "Third");
    let server = owner.core.create_server("Old name", AgeRestriction::None).unwrap();
    for peer in [&guest, &third] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    for peer in [&owner, &guest, &third] {
        peer.core.sync_now().unwrap();
    }
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());

    // Rename: trimmed, strict rule, owner or admin only.
    assert_eq!(
        guest.core.rename_server(&server.id, "Mine now").unwrap_err().code,
        ErrorCode::NotAllowed
    );
    for bad in ["   ", "a\u{202E}b", &"x".repeat(101)] {
        assert_eq!(
            owner.core.rename_server(&server.id, bad).unwrap_err().code,
            ErrorCode::BadRequest
        );
    }
    let renamed = owner.core.rename_server(&server.id, "  New name ").unwrap();
    assert_eq!(renamed.name, "New name");
    guest.events.take();
    guest.core.sync_now().unwrap();
    let updated: Vec<String> = guest
        .events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::ServerUpdated(s) => Some(s.name),
            _ => None,
        })
        .collect();
    assert_eq!(updated, ["New name"]);
    assert_eq!(guest.core.list_servers().unwrap()[0].name, "New name");

    // The gate: a member on an older version (a fixed key here) joins with
    // no profile post, then posts one without the cap.
    let invite = model_invite(&server.invite_link);
    let old = SigningKey::from_bytes(&[42; 32]);
    let mut deps: BTreeSet<_> = world.network.fetch(server_key).iter().map(|r| r.id()).collect();
    deps.insert(invite);
    let join = authority::sign_control(
        &old,
        server_key,
        1,
        deps.into_iter().collect(),
        1,
        &authority::Action::Join { invite },
    )
    .unwrap();
    world.network.publish(&join);
    owner.core.sync_now().unwrap();
    // #700 §3.2, SL C1: from 0.7.0 the gate no longer blocks
    // (`LIFECYCLE_GATE` off); `getUpdateNeeded` still names who's behind.
    let signed = world.network.fetch(server_key).len();
    assert_eq!(owner.core.rename_server(&server.id, "Not blocked").unwrap().name, "Not blocked");
    let profile = |caps: &str, seq| {
        let text = format!(r#"{{"mvs":"mvs/profile/v1","displayName":"Old"{caps}}}"#);
        let heads = world.network.fetch(server_key).iter().map(|r| r.id()).collect();
        authority::sign_control(&old, server_key, seq, heads, 2, &authority::Action::Post { text })
            .unwrap()
    };
    world.network.publish(&profile("", 2));
    owner.core.sync_now().unwrap();
    assert_eq!(owner.core.rename_server(&server.id, "Still not").unwrap().name, "Still not");
    let old_id = hex::encode(old.verifying_key().to_bytes());
    assert_eq!(owner.core.get_update_needed(&server.id, None).unwrap(), [old_id]);
    assert_eq!(world.network.fetch(server_key).len(), signed + 3, "two renames and the profile post");
    // It updates: off the list.
    world.network.publish(&profile(r#","caps":["server-lifecycle-v1"]"#, 3));
    for peer in [&owner, &guest, &third] {
        peer.core.sync_now().unwrap();
    }
    assert!(owner.core.get_update_needed(&server.id, None).unwrap().is_empty());

    // Leave: not the owner; a member leaves and the server leaves their
    // device; the others see them gone.
    assert_eq!(owner.core.leave_server(&server.id).unwrap_err().code, ErrorCode::NotAllowed);
    guest.events.take();
    guest.core.leave_server(&server.id).unwrap();
    assert!(guest.events.take().contains(&Event::ServerRemoved {
        server_id: server.id.clone(),
        reason: Some(RemovedReason::Left),
        required: None,
    }));
    assert!(guest.core.list_servers().unwrap().is_empty());
    assert_eq!(guest.core.get_messages(&channel, 0, 9).unwrap_err().code, ErrorCode::NotFound);
    owner.core.sync_now().unwrap();
    assert!(!owner.core.list_members(&server.id).unwrap().iter().any(|m| m.id == guest_id));

    // Delete: the owner only. Not purged at once (the Tech Lead's #229
    // answer): closed, read-only, still listed; no longer synced.
    assert_eq!(third.core.close_server(&server.id).unwrap_err().code, ErrorCode::NotAllowed);
    owner.events.take();
    owner.core.close_server(&server.id).unwrap();
    let closed = Event::ServerClosed { server_id: server.id.clone() };
    assert!(owner.events.take().contains(&closed));
    third.events.take();
    third.core.sync_now().unwrap();
    assert!(third.events.take().contains(&closed));
    for peer in [&owner, &third] {
        let listed = peer.core.list_servers().unwrap();
        assert_eq!((listed.len(), listed[0].closed), (1, true));
        assert_eq!(peer.core.list_channels(&server.id).unwrap().len(), 1, "history gone at once");
    }
    // A closed server isn't synced: a record a stale peer still serves
    // isn't read.
    let late = authority::sign_control(
        &old,
        server_key,
        9,
        world.network.fetch(server_key).iter().map(|r| r.id()).collect(),
        3,
        &authority::Action::Post { text: "late".into() },
    )
    .unwrap();
    world.network.publish(&late);
    third.events.take();
    third.core.sync_now().unwrap();
    assert!(third.events.take().is_empty(), "a closed server was synced");

    // An old invite, for someone who was never in it: closed, not unknown.
    let stranger = world.peer();
    sign_up(&stranger, "Stranger");
    stranger.core.join_server(&server.invite_link).unwrap();
    assert!(matches!(
        stranger.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Closed { .. }))
    ));
    assert!(stranger.core.list_servers().unwrap().is_empty());

    // 30 days after the close was received, the rest goes; the genesis and
    // the close stay, so the old invite still reads as closed.
    *world.clock.0.lock().unwrap() += CLOSED_RETENTION_MS - 10_000;
    third.events.take();
    third.core.sync_now().unwrap();
    assert_eq!(third.core.list_servers().unwrap().len(), 1, "purged before 30 days");
    *world.clock.0.lock().unwrap() += 20_000;
    third.core.sync_now().unwrap();
    let removed =
        Event::ServerRemoved { server_id: server.id.clone(), reason: Some(RemovedReason::Closed), required: None };
    assert!(third.events.take().contains(&removed));
    assert!(third.core.list_servers().unwrap().is_empty());
    assert_eq!(third.core.list_channels(&server.id).unwrap_err().code, ErrorCode::NotFound);
    third.core.join_server(&server.invite_link).unwrap();
    assert!(matches!(
        third.events.take().last(),
        Some(Event::JoinStatus(JoinStatus::Closed { .. }))
    ));
    assert!(third.core.list_servers().unwrap().is_empty());
}

/// The invite record ID an invite link names.
fn model_invite(link: &str) -> records::RecordId {
    let invite = link.strip_prefix("mvs://join/").unwrap().split('/').nth(1).unwrap();
    records::RecordId::from_bytes(hex::decode(invite).unwrap().try_into().unwrap())
}

/// A peer with the real group cipher (so re-keys happen), optionally on a
/// database file (so it can restart).
fn keyed_peer(world: &World, secrets: Arc<MemoryStore>, db: Option<std::path::PathBuf>) -> Peer {
    world.peer_with(secrets, db, Arc::new(api::crypto::GroupKeysCipher::locked()))
}

fn key_rotations(world: &World, server: ServerId) -> usize {
    let mut seen = BTreeSet::new();
    for r in world.network.fetch(server).iter().filter(|r| r.kind() == Kind::KeyRotation) {
        seen.insert(r.deps().to_vec());
    }
    seen.len()
}

fn leaves_by(world: &World, server: ServerId, who: &str) -> usize {
    let who = PublicKey::from_bytes(hex::decode(who).unwrap().try_into().unwrap());
    world
        .network
        .fetch(server)
        .iter()
        .filter(|r| r.kind() == Kind::Leave && r.author() == who)
        .count()
}

/// An older member (a fixed key): joins, then posts a profile with or
/// without the lifecycle cap.
fn older_member(world: &World, server: &ServerSummary, key: &SigningKey) {
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let invite = model_invite(&server.invite_link);
    let mut deps: BTreeSet<_> = world.network.fetch(server_key).iter().map(|r| r.id()).collect();
    deps.insert(invite);
    let join = authority::sign_control(
        key,
        server_key,
        1,
        deps.into_iter().collect(),
        1,
        &authority::Action::Join { invite },
    )
    .unwrap();
    world.network.publish(&join);
}

fn older_profile(world: &World, server: &ServerSummary, key: &SigningKey, seq: u64, cap: bool) {
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let caps = if cap { r#","caps":["server-lifecycle-v1"]"# } else { "" };
    let text = format!(r#"{{"mvs":"mvs/profile/v1","displayName":"Old"{caps}}}"#);
    let heads = world
        .network
        .fetch(server_key)
        .iter()
        .filter(|r| r.scope() == Scope::Control)
        .map(|r| r.id())
        .collect();
    let post =
        authority::sign_control(key, server_key, seq, heads, 2, &authority::Action::Post { text })
            .unwrap();
    world.network.publish(&post);
}

/// The Tech Lead's #261 condition: the `Leave` reaches the others, who see
/// the member gone and re-key.
#[test]
fn a_leave_reaches_the_others_and_they_re_key() {
    let world = World::new();
    let owner = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    sign_up(&owner, "Owner");
    let guest = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    let guest_id = sign_up(&guest, "Guest").id;
    let server = owner.core.create_server("Keys", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    guest.core.sync_now().unwrap();
    let before = key_rotations(&world, server_key);

    guest.core.leave_server(&server.id).unwrap();
    assert_eq!(leaves_by(&world, server_key, &guest_id), 1, "the Leave never went out");
    owner.core.sync_now().unwrap();
    assert!(!owner.core.list_members(&server.id).unwrap().iter().any(|m| m.id == guest_id));
    assert!(key_rotations(&world, server_key) > before, "nobody re-keyed after the leave");
    // Delivered: nothing is retried.
    guest.core.sync_now().unwrap();
    assert_eq!(leaves_by(&world, server_key, &guest_id), 1);
}

/// Both leads (#261): a leave is never blocked by the rollout gate. With
/// an older member in, it's gone from the UI at once. From 0.7.0 (#700
/// §3.2, `LIFECYCLE_GATE` off) its `Leave` goes out at once too; a kicked
/// member's never does.
#[test]
fn a_leave_goes_out_at_once_with_an_older_member_in() {
    let world = World::new();
    let owner = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    sign_up(&owner, "Owner");
    let dir = std::env::temp_dir().join(format!("mvs-leave-outbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = Arc::new(MemoryStore::new());
    let guest = keyed_peer(&world, secrets.clone(), Some(dir.join("core.db")));
    let guest_id = sign_up(&guest, "Guest").id;
    let kicked = keyed_peer(&world, Arc::new(MemoryStore::new()), None);
    let kicked_id = sign_up(&kicked, "Kicked").id;
    let server = owner.core.create_server("Outbox", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    for peer in [&guest, &kicked] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    let old = SigningKey::from_bytes(&[43; 32]);
    older_member(&world, &server, &old);
    older_profile(&world, &server, &old, 2, false);
    for peer in [&owner, &guest, &kicked] {
        peer.core.sync_now().unwrap();
    }

    // An older member is in: the guest leaves, and the server is gone at
    // once and its Leave goes out at once.
    owner.core.sync_now().unwrap();
    let before = key_rotations(&world, server_key);
    guest.events.take();
    guest.core.leave_server(&server.id).unwrap();
    assert!(guest.events.take().contains(&Event::ServerRemoved {
        server_id: server.id.clone(),
        reason: Some(RemovedReason::Left),
        required: None,
    }));
    assert!(guest.core.list_servers().unwrap().is_empty());
    assert_eq!(leaves_by(&world, server_key, &guest_id), 1, "the Leave waited for the older member");

    // A kicked member's Leave never goes out.
    owner.core.kick_member(&server.id, &kicked_id).unwrap();
    kicked.core.sync_now().unwrap();
    // The kick already removed the server here: a leave has nothing to send.
    let _ = kicked.core.leave_server(&server.id);
    kicked.core.sync_now().unwrap();
    assert_eq!(leaves_by(&world, server_key, &kicked_id), 0, "a kicked member's Leave went out");

    // Across a restart, the guest's Leave isn't sent twice; the owner sees
    // it and re-keys.
    drop(guest);
    let guest = keyed_peer(&world, secrets, Some(dir.join("core.db")));
    guest.core.sync_now().unwrap();
    assert!(guest.core.list_servers().unwrap().is_empty());
    owner.core.sync_now().unwrap();
    assert!(!owner.core.list_members(&server.id).unwrap().iter().any(|m| m.id == guest_id));
    assert!(key_rotations(&world, server_key) > before, "nobody re-keyed after the leave");
    guest.core.sync_now().unwrap();
    assert_eq!(leaves_by(&world, server_key, &guest_id), 1, "resent after delivery");
    drop(guest);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Records of `kind` that `who` (a user ID) wrote in `server`.
fn records_by(world: &World, server: &str, who: &str, kind: Kind) -> usize {
    let server = ServerId::from_bytes(hex::decode(server).unwrap().try_into().unwrap());
    let who = PublicKey::from_bytes(hex::decode(who).unwrap().try_into().unwrap());
    world.network.fetch(server).iter().filter(|r| r.kind() == kind && r.author() == who).count()
}

/// Owner bug (0.3.1): an owner restores their words on a new computer and
/// rejoins their 18+ server by its invite link. They come back as the same
/// member (no new join), still the owner, and nothing they post overwrites
/// what the server holds: no empty name, no "not adult" claim from a
/// birth date this device doesn't have. A member who restored and set a
/// name posts the name, still with no claim.
#[test]
fn a_restored_member_rejoins_without_blanking_their_name_or_age() {
    let world = World::new();
    let owner = world.peer();
    let created = owner.core.create_identity(adult()).unwrap();
    assert!(answer(&owner, &created.words, &[]).1.unwrap().ok);
    let owner_id = owner
        .core
        .update_profile(ProfileInput { display_name: "MoA".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap()
        .id;
    let server = owner.core.create_server("Night", AgeRestriction::Eighteen).unwrap();
    let bob = world.peer();
    sign_up(&bob, "Bob");
    assert!(matches!(
        bob.core.join_server(&server.invite_link).unwrap(),
        JoinStatus::Searching { .. }
    ));
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    let joins = records_by(&world, &server.id, &owner_id, Kind::Join);
    let posts = records_by(&world, &server.id, &owner_id, Kind::Post);
    let claims = records_by(&world, &server.id, &owner_id, Kind::AgeClaim);

    // A new computer: the same words, no name, no birth date.
    let laptop = world.peer();
    let restored = laptop.core.restore_identity(created.words.clone()).unwrap();
    assert_eq!(restored.id, owner_id);
    // Someone who isn't a member yet, with no birth date, is still blocked.
    let stranger = world.peer();
    stranger.core.restore_identity(stranger_words()).unwrap();
    stranger.core.join_server(&server.invite_link).unwrap();
    assert!(stranger.core.list_servers().unwrap().is_empty(), "joined an 18+ server with no birth date");

    laptop.core.join_server(&server.invite_link).unwrap();
    let listed = laptop.core.list_servers().unwrap();
    assert_eq!(listed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [server.id.as_str()]);
    assert_eq!(listed[0].owner_id, owner_id);
    // Nothing new from me: no join, no profile post, no age claim.
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::Join), joins);
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::Post), posts);
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::AgeClaim), claims);
    // Bob still sees MoA, the owner.
    bob.core.sync_now().unwrap();
    let me = bob
        .core
        .list_members(&server.id)
        .unwrap()
        .into_iter()
        .find(|m| m.id == owner_id)
        .unwrap();
    assert_eq!((me.display_name.as_str(), me.is_owner), ("MoA", true));

    // A second restore that sets a name first posts it, but still no claim.
    let other = world.peer();
    other.core.restore_identity(created.words.clone()).unwrap();
    other
        .core
        .update_profile(ProfileInput { display_name: "MoA 2".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap();
    other.core.join_server(&server.invite_link).unwrap();
    assert_eq!(other.core.list_servers().unwrap().len(), 1);
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::Post), posts + 1);
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::AgeClaim), claims);
    bob.core.sync_now().unwrap();
    let names: Vec<String> =
        bob.core.list_members(&server.id).unwrap().into_iter().map(|m| m.display_name).collect();
    assert!(names.contains(&"MoA 2".to_owned()), "{names:?}");
}

/// Words for an identity nobody else in the test uses.
fn stranger_words() -> Vec<String> {
    let world = World::new();
    let peer = world.peer();
    peer.core.create_identity(adult()).unwrap().words
}

/// Fix 1's api: `restoreIdentity(words, input)` takes the country and birth
/// date asked again; a rejoin then posts only a claim that differs from the one the server holds.
#[test]
fn a_restore_takes_the_birth_date_asked_again() {
    let world = World::new();
    let owner = world.peer();
    let created = owner.core.create_identity(adult()).unwrap();
    assert!(answer(&owner, &created.words, &[]).1.unwrap().ok);
    let owner_id = owner
        .core
        .update_profile(ProfileInput { display_name: "MoA".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap()
        .id;
    let server = owner.core.create_server("Night", AgeRestriction::Eighteen).unwrap();
    owner.core.sync_now().unwrap();
    let claims = records_by(&world, &server.id, &owner_id, Kind::AgeClaim);

    let laptop = world.peer();
    let request = serde_json::json!({
        "cmd": "restoreIdentity",
        "args": {
            "words": created.words,
            "input": { "locale": "he", "country": "IL", "birthDate": "1990-05-01" }
        }
    });
    let answer: serde_json::Value =
        serde_json::from_str(&laptop.core.handle(&request.to_string())).unwrap();
    assert_eq!(answer["ok"]["id"], serde_json::json!(owner_id));
    assert_eq!(answer["ok"]["birthDate"], serde_json::json!("1990-05-01"));
    // Without input, the words alone still restore (as before).
    let bare = world.peer();
    let request = serde_json::json!({ "cmd": "restoreIdentity", "args": { "words": created.words } });
    let answer: serde_json::Value =
        serde_json::from_str(&bare.core.handle(&request.to_string())).unwrap();
    assert_eq!(answer["ok"]["birthDate"], serde_json::json!(""));

    laptop.core.join_server(&server.invite_link).unwrap();
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);
    // The same "adult" claim the server already holds: nothing new posted.
    assert_eq!(records_by(&world, &server.id, &owner_id, Kind::AgeClaim), claims);
}

/// One side of a network partition: while cut, it sees only what the world
/// held when it was cut, and what it publishes waits until it heals.
struct Partition {
    world: Arc<LoopbackNetwork>,
    cut: std::sync::Mutex<Option<BTreeSet<records::RecordId>>>,
    held: std::sync::Mutex<Vec<records::Record>>,
}

impl Partition {
    fn new(world: &Arc<LoopbackNetwork>) -> Arc<Partition> {
        Arc::new(Partition { world: world.clone(), cut: Default::default(), held: Default::default() })
    }

    fn cut(&self, server: ServerId) {
        *self.cut.lock().unwrap() = Some(self.world.fetch(server).iter().map(|r| r.id()).collect());
    }

    fn heal(&self) {
        *self.cut.lock().unwrap() = None;
        for record in std::mem::take(&mut *self.held.lock().unwrap()) {
            self.world.publish(&record);
        }
    }
}

impl Network for Partition {
    fn publish(&self, record: &records::Record) {
        if self.cut.lock().unwrap().is_some() {
            self.held.lock().unwrap().push(record.clone());
        } else {
            self.world.publish(record);
        }
    }

    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        let all = self.world.fetch(server);
        match &*self.cut.lock().unwrap() {
            Some(seen) => all.into_iter().filter(|r| seen.contains(&r.id())).collect(),
            None => all,
        }
    }

    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        self.world.fetch_invite(handle)
    }
}

/// Tech Lead and Security Lead (restore design): one owner identity on two
/// computers re-keys the same join concurrently, neither seeing the other's
/// rotation. Both rotations are valid; a third member reads what each
/// computer sealed; a later kick shuts the kicked member out of what both
/// seal next.
#[test]
fn one_identity_on_two_cores_re_keys_concurrently_and_converges() {
    use api::crypto::GroupKeysCipher;

    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Twins");
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let carol = joiner(&world, &server, "Carol");
    owner.core.sync_now().unwrap();
    // The same owner on a second computer: restored, rejoined by the link.
    let partition = Partition::new(&world.network);
    let laptop = world.peer_on(
        partition.clone(),
        Arc::new(MemoryStore::new()),
        None,
        Arc::new(GroupKeysCipher::locked()),
    );
    laptop.core.restore_identity(OWNER_WORDS.split(' ').map(String::from).collect()).unwrap();
    laptop.core.join_server(&server.invite_link).unwrap();
    advance(&world, JOIN_REKEY_REFILL_MS * 4);
    for peer in [&owner, &laptop, &carol] {
        peer.core.sync_now().unwrap();
    }
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);

    // Dan joins; both owner cores re-key for it without seeing each other.
    let dan_cipher = Arc::new(GroupKeysCipher::locked());
    let dan = world.peer_with(Arc::new(MemoryStore::new()), None, dan_cipher.clone());
    sign_up(&dan, "Dan");
    dan.core.join_server(&server.invite_link).unwrap();
    advance(&world, JOIN_REKEY_REFILL_MS * 4);
    let rotation_ids = |records: &[records::Record]| -> BTreeSet<records::RecordId> {
        records.iter().filter(|r| r.kind() == Kind::KeyRotation).map(|r| r.id()).collect()
    };
    let before = rotation_ids(&world.network.fetch(server_key));
    partition.cut(server_key);
    owner.core.sync_now().unwrap();
    laptop.core.sync_now().unwrap();
    owner.core.send_message(&channel, "from the PC", None).unwrap();
    laptop.core.send_message(&channel, "from the laptop", None).unwrap();
    // Each side rotated, neither seeing the other's rotation.
    let from_pc: BTreeSet<_> =
        rotation_ids(&world.network.fetch(server_key)).difference(&before).copied().collect();
    let from_laptop = rotation_ids(&partition.held.lock().unwrap());
    assert!(!from_pc.is_empty(), "the PC didn't re-key for the join");
    assert!(!from_laptop.is_empty(), "the laptop didn't re-key for the join");
    assert!(from_pc.is_disjoint(&from_laptop));
    partition.heal();

    // Everyone, Dan included, reads both.
    for peer in [&owner, &laptop, &carol, &dan] {
        peer.core.sync_now().unwrap();
    }
    let bodies = |peer: &Peer| -> Vec<String> {
        let mut bodies: Vec<String> = peer
            .core
            .get_messages(&channel, 0, 50)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| m.body)
            .collect();
        bodies.sort();
        bodies
    };
    for peer in [&owner, &laptop, &carol, &dan] {
        assert_eq!(bodies(peer), ["from the PC", "from the laptop"]);
    }

    // A kick from the PC: what either computer seals next is shut to Dan.
    let dan_id = dan.core.get_identity().unwrap().unwrap().id;
    owner.core.kick_member(&server.id, &dan_id).unwrap();
    let after_pc = owner.core.send_message(&channel, "PC after", None).unwrap();
    laptop.core.sync_now().unwrap();
    let after_laptop = laptop.core.send_message(&channel, "laptop after", None).unwrap();
    carol.core.sync_now().unwrap();
    let carol_bodies = bodies(&carol);
    for body in ["PC after", "laptop after"] {
        assert!(carol_bodies.contains(&body.to_owned()), "Carol can't read {body:?}: {carol_bodies:?}");
    }
    let held = world.network.fetch(server_key);
    for record in held.iter().filter(|r| r.kind() == Kind::KeyRotation) {
        let _ = dan_cipher.apply_rotation(record);
    }
    let accepted = held.iter().filter(|r| r.kind() == Kind::KeyRotation).map(|r| r.id()).collect();
    dan_cipher.set_accepted(server_key, &accepted);
    for sent in [&after_pc, &after_laptop] {
        let record =
            held.iter().find(|r| hex::encode(r.id().as_bytes()) == sent.id).expect("published");
        let Scope::Channel(ch) = record.scope() else { panic!("a channel record") };
        assert!(
            dan_cipher.decrypt(server_key, ch, record.author(), record.body()).is_err(),
            "the kicked member read {:?}",
            sent.body
        );
    }
}

/// Profile posts by `who` (a user ID) in `server`.
fn profile_posts(world: &World, server: &str, who: &str) -> usize {
    let server = ServerId::from_bytes(hex::decode(server).unwrap().try_into().unwrap());
    let who = PublicKey::from_bytes(hex::decode(who).unwrap().try_into().unwrap());
    world.network.fetch(server).iter().filter(|r| r.kind() == Kind::Post && r.author() == who).count()
}

fn name_seen_by(peer: &Peer, server: &str, who: &str) -> String {
    peer.core.list_members(server).unwrap().into_iter().find(|m| m.id == who).unwrap().display_name
}

/// TODO(profiles), done (B11e's edit-profile screen): a new name in
/// `updateProfile` reaches every server I'm still in as a new profile post;
/// the same name, or only a new bio or avatar, posts nothing; a server I was
/// kicked from or one that was closed gets nothing, and neither fails the
/// call.
#[test]
fn a_new_name_reaches_every_server_i_am_in() {
    let world = World::new();
    let owner = world.peer();
    let owner_id = sign_up(&owner, "Owner").id;
    let bob = world.peer();
    let bob_id = sign_up(&bob, "Bob").id;
    let one = owner.core.create_server("One", AgeRestriction::None).unwrap();
    let two = owner.core.create_server("Two", AgeRestriction::None).unwrap();
    let three = owner.core.create_server("Three", AgeRestriction::None).unwrap();
    for server in [&one, &two, &three] {
        bob.core.join_server(&server.invite_link).unwrap();
    }
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    // Bob is kicked from Two; Three is closed.
    owner.core.kick_member(&two.id, &bob_id).unwrap();
    owner.core.close_server(&three.id).unwrap();
    bob.core.sync_now().unwrap();
    let before: Vec<usize> =
        [&one, &two, &three].iter().map(|s| profile_posts(&world, &s.id, &bob_id)).collect();

    let rename = |name: &str, bio: Option<&str>| {
        bob.core
            .update_profile(ProfileInput {
                display_name: name.into(),
                bio: bio.map(String::from),
                avatar_data_url: None,
                avatar_small: None,
                color: None,
            })
            .unwrap()
    };
    assert_eq!(rename("Bobby", None).display_name, "Bobby");
    let after: Vec<usize> =
        [&one, &two, &three].iter().map(|s| profile_posts(&world, &s.id, &bob_id)).collect();
    assert_eq!(after, [before[0] + 1, before[1], before[2]], "only the server Bob is still in");
    owner.core.sync_now().unwrap();
    assert_eq!(name_seen_by(&owner, &one.id, &bob_id), "Bobby");

    // The same name (spaces trimmed), or a new bio only: nothing posted.
    rename(" Bobby ", Some("hi"));
    assert_eq!(profile_posts(&world, &one.id, &bob_id), after[0]);
    // The owner renames too: seen by Bob.
    owner
        .core
        .update_profile(ProfileInput { display_name: "MoA".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap();
    bob.core.sync_now().unwrap();
    assert_eq!(name_seen_by(&bob, &one.id, &owner_id), "MoA");
}

/// Profile save (#378, acceptance 7): `updateProfile` emits `members.changed`
/// with my new row for each server I'm a member of (not one I was kicked
/// from), and my own row shows my saved profile even while the post waits
/// (past the burst).
#[test]
fn a_profile_save_updates_my_member_row_everywhere_at_once() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let bob = world.peer();
    let bob_id = sign_up(&bob, "Bob").id;
    let one = owner.core.create_server("One", AgeRestriction::None).unwrap();
    let two = owner.core.create_server("Two", AgeRestriction::None).unwrap();
    let gone = owner.core.create_server("Gone", AgeRestriction::None).unwrap();
    for server in [&one, &two, &gone] {
        bob.core.join_server(&server.invite_link).unwrap();
    }
    owner.core.sync_now().unwrap();
    owner.core.kick_member(&gone.id, &bob_id).unwrap();
    bob.core.sync_now().unwrap();

    let save = |color: &str| {
        bob.core
            .update_profile(ProfileInput {
                display_name: "Bob".into(),
                bio: None,
                avatar_data_url: None,
                avatar_small: None,
                color: Some(color.into()),
            })
            .unwrap();
    };
    let my_rows = |events: Vec<Event>| -> Vec<(String, Option<String>)> {
        let mut rows: Vec<_> = events
            .into_iter()
            .filter_map(|e| match e {
                Event::MembersChanged { server_id, members } => {
                    let me = members.into_iter().find(|m| m.id == bob_id).unwrap();
                    Some((server_id, me.color))
                }
                _ => None,
            })
            .collect();
        rows.sort();
        rows
    };
    // Three saves use the burst; the fourth's post waits, but my rows don't.
    for (i, color) in ["#000001", "#000002", "#000003", "#000004"].iter().enumerate() {
        bob.events.take();
        save(color);
        let mut expected = vec![(one.id.clone(), Some(color.to_string())), (two.id.clone(), Some(color.to_string()))];
        expected.sort();
        assert_eq!(my_rows(bob.events.take()), expected, "save {i}");
    }
    let row = bob.core.list_members(&one.id).unwrap().into_iter().find(|m| m.id == bob_id).unwrap();
    assert_eq!(row.color.as_deref(), Some("#000004"), "my row, before the post goes out");
    owner.core.sync_now().unwrap();
    let seen = owner.core.list_members(&one.id).unwrap().into_iter().find(|m| m.id == bob_id).unwrap();
    assert_eq!(seen.color.as_deref(), Some("#000003"), "others: the last post, until the next one");
}

/// A keychain whose deletes can be made to fail (a locked keychain):
/// `deletes_fail` all of them, `check_delete_fails` only the
/// recovery-check marker's.
struct Keychain {
    inner: MemoryStore,
    deletes_fail: std::sync::atomic::AtomicBool,
    check_delete_fails: std::sync::atomic::AtomicBool,
}

impl identity::SecretStore for Keychain {
    fn load(&self, name: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, identity::StoreError> {
        identity::SecretStore::load(&self.inner, name)
    }
    fn save(&self, name: &str, secret: &[u8]) -> Result<(), identity::StoreError> {
        identity::SecretStore::save(&self.inner, name, secret)
    }
    fn delete(&self, name: &str) -> Result<(), identity::StoreError> {
        let check = name == identity::ENTRY_RECOVERY_CHECK
            && self.check_delete_fails.load(std::sync::atomic::Ordering::SeqCst);
        if check || self.deletes_fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(identity::StoreError("locked".into()));
        }
        identity::SecretStore::delete(&self.inner, name)
    }
}

/// Owner task (0.3.3): `signOut` removes this identity from this computer.
/// It asks for the words (or an explicit "without words"); a keychain that
/// can't delete leaves everything as it was; afterwards a restart finds no
/// identity and no servers, and the next start deletes the files.
#[test]
fn sign_out_leaves_a_fresh_start() {
    let dir = std::env::temp_dir().join(format!("mvs-api-signout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sync")).unwrap();
    std::fs::write(dir.join("sync").join("node.key"), b"old peer key").unwrap();
    let db = dir.join("core.db");
    let world = World::new();
    let keychain = Arc::new(Keychain {
        inner: MemoryStore::new(),
        deletes_fail: Default::default(),
        check_delete_fails: Default::default(),
    });
    let open = || {
        Core::open(
            Config { db_path: Some(db.clone()), app_version: "test".into() },
            Ports {
                secrets: keychain.clone(),
                network: world.network.clone(),
                events: Arc::new(CollectingSink::new()),
                clock: world.clock.clone(),
                cipher: Arc::new(PendingGroupKeys),
            },
        )
        .unwrap()
    };
    let core = open();
    let created = core.create_identity(adult()).unwrap();
    let positions = core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(core.check_recovery_words(answers).unwrap().ok);
    core.create_server("Mine", AgeRestriction::None).unwrap();
    let sign_out = |args: serde_json::Value| -> serde_json::Value {
        let request = serde_json::json!({ "cmd": "signOut", "args": args });
        serde_json::from_str(&core.handle(&request.to_string())).unwrap()
    };

    // The words are checked first; nothing happens without them or a confirm.
    assert_eq!(sign_out(serde_json::json!({}))["error"]["code"], "bad-request");
    let mut wrong = created.words.clone();
    wrong[0] = "zzzz".into();
    assert_eq!(sign_out(serde_json::json!({ "words": wrong }))["error"]["code"], "invalid-words");
    let other: Vec<String> = LEGAL.split(' ').map(String::from).collect();
    assert_eq!(sign_out(serde_json::json!({ "words": other }))["error"]["code"], "not-allowed");
    let marker = dir.join("signed-out");
    let sync = dir.join("sync");
    let unchanged = |core: &Core| {
        assert!(!core.signed_out());
        assert!(core.get_identity().unwrap().is_some());
        assert_eq!(core.list_servers().unwrap().len(), 1);
        assert!(!marker.exists(), "the intent stayed");
    };
    // The intent can't be written (a folder sits where the marker goes):
    // refused before anything is deleted.
    std::fs::create_dir(&marker).unwrap();
    assert_eq!(sign_out(serde_json::json!({ "words": created.words }))["error"]["code"], "internal");
    std::fs::remove_dir(&marker).unwrap();
    unchanged(&core);
    // A keychain that can't delete the secret: reported, the intent
    // withdrawn, and nothing changed.
    keychain.deletes_fail.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        sign_out(serde_json::json!({ "words": created.words }))["error"]["code"],
        "keyring-unavailable"
    );
    unchanged(&core);
    keychain.deletes_fail.store(false, std::sync::atomic::Ordering::SeqCst);

    // Signed out with the words, though the recovery-check marker can't be
    // deleted: the secret is gone, so the sign-out carries on.
    keychain.check_delete_fails.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(sign_out(serde_json::json!({ "words": created.words })), serde_json::json!({ "ok": null }));
    keychain.check_delete_fails.store(false, std::sync::atomic::Ordering::SeqCst);
    // The core stops serving (the shell restarts it).
    assert!(core.signed_out());
    assert!(identity::SecretStore::load(&keychain.inner, identity::ENTRY_SECRET).unwrap().is_none());
    assert!(marker.exists());
    drop(core);

    // Even before the files go, a restart finds no identity and no servers.
    let restarted = open();
    assert_eq!(restarted.get_identity().unwrap(), None);
    assert!(restarted.list_servers().unwrap().is_empty());
    drop(restarted);
    // A keychain that can't be read at the next start: nothing deleted, the
    // intent stays (and `mvs-core` starts offline).
    assert!(!api::finish_sign_out(&db, &sync, None).unwrap());
    assert!(api::sign_out_pending(&db) && sync.join("node.key").exists());
    // Readable, secret gone: the files go (SQLite's -wal and -shm too, node
    // key included), then the marker.
    let wal = dir.join("core.db-wal");
    let shm = dir.join("core.db-shm");
    std::fs::write(&wal, b"wal").unwrap();
    std::fs::write(&shm, b"shm").unwrap();
    assert!(api::finish_sign_out(&db, &sync, Some(false)).unwrap());
    assert!(!db.exists() && !sync.exists() && !marker.exists());
    assert!(!wal.exists() && !shm.exists(), "SQLite's side files stayed");
    assert!(!api::sign_out_pending(&db));
    assert!(!api::finish_sign_out(&db, &sync, Some(false)).unwrap(), "nothing left to do");
    // A marker whose secret is still there (a sign-out that never deleted
    // it): only the intent is cleared.
    std::fs::create_dir_all(&sync).unwrap();
    std::fs::write(&marker, b"").unwrap();
    assert!(!api::finish_sign_out(&db, &sync, Some(true)).unwrap());
    assert!(!marker.exists() && sync.exists());
    // A fresh start: create or restore.
    let fresh = open();
    assert_eq!(fresh.get_identity().unwrap(), None);
    fresh.restore_identity(created.words.clone()).unwrap();
    drop(fresh);
    let _ = std::fs::remove_dir_all(&dir);

    // Without the words: allowed only as an explicit choice.
    let peer = world.peer();
    sign_up(&peer, "Gone");
    let request = r#"{"cmd":"signOut","args":{"withoutWords":true}}"#;
    assert_eq!(peer.core.handle(request), r#"{"ok":null}"#);
    assert!(peer.core.signed_out());
    assert_eq!(peer.core.get_identity().unwrap(), None);
}

/// Security Lead (restore design): one computer per call. My identity on a
/// second computer is in the room, so joining here answers
/// `in-call-elsewhere` until it leaves; my own hello echoed back to me
/// doesn't count, and the other members see me once.
#[test]
fn a_call_on_my_other_computer_blocks_joining_here() {
    let world = World::new();
    let pc = world.peer();
    let created = pc.core.create_identity(adult()).unwrap();
    assert!(answer(&pc, &created.words, &[]).1.unwrap().ok);
    let me = pc
        .core
        .update_profile(ProfileInput { display_name: "MoA".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap()
        .id;
    let carol = world.peer();
    let carol_id = sign_up(&carol, "Carol").id;
    let server = pc.core.create_server("Talk", AgeRestriction::None).unwrap();
    carol.core.join_server(&server.invite_link).unwrap();
    let laptop = world.peer();
    laptop.core.restore_identity(created.words.clone()).unwrap();
    laptop.core.join_server(&server.invite_link).unwrap();
    for peer in [&pc, &carol, &laptop] {
        peer.core.sync_now().unwrap();
    }
    // A hub per computer: what's sent to my identity reaches both of mine.
    let (pc_hub, laptop_hub, carol_hub) =
        (Arc::new(VoiceHub::default()), Arc::new(VoiceHub::default()), Arc::new(VoiceHub::default()));
    pc_hub.connect(&pc, &me);
    laptop_hub.connect(&laptop, &me);
    carol_hub.connect(&carol, &carol_id);
    let deliver = |hub: &VoiceHub| {
        for (from, to, blob) in std::mem::take(&mut *hub.queue.lock().unwrap()) {
            if to == user_key(&me) {
                // Both of my computers; one of them is the sender (an echo).
                pc.core.voice_received(Some(from), &blob);
                laptop.core.voice_received(Some(from), &blob);
            } else if to == user_key(&carol_id) {
                carol.core.voice_received(Some(from), &blob);
            }
        }
    };

    let room = pc.core.create_voice_room(&server.id).unwrap().channel_id;
    deliver(&pc_hub);
    // The echo didn't count on the PC: it's still in the call, can re-join.
    assert!(pc.core.in_call());
    pc.core.join_call(&room).unwrap();
    // The laptop is refused: it never lists a room only my own identity is
    // in (not-found), and creating one is in-call-elsewhere. Carol sees me once.
    assert_eq!(laptop.core.join_call(&room).unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(laptop.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::InCallElsewhere);
    assert!(!laptop.core.in_call());
    let seen = carol.core.list_voice_rooms(&server.id).unwrap();
    assert_eq!(seen[0].members.iter().map(|m| m.user_id.as_str()).collect::<Vec<_>>(), [me.as_str()]);

    // The PC leaves (a bye to both of mine; its room goes): the laptop may
    // create one now, and then the PC is refused.
    pc.core.leave_call().unwrap();
    deliver(&pc_hub);
    laptop.core.create_voice_room(&server.id).unwrap();
    deliver(&laptop_hub);
    assert_eq!(pc.core.create_voice_room(&server.id).unwrap_err().code, ErrorCode::InCallElsewhere);
}

/// The AgeClaim records `who` (a user ID) wrote in `server`, as their
/// `adult` values.
fn claims_by(world: &World, server: &str, who: &str) -> Vec<bool> {
    let server = ServerId::from_bytes(hex::decode(server).unwrap().try_into().unwrap());
    let who = PublicKey::from_bytes(hex::decode(who).unwrap().try_into().unwrap());
    let mut claims: Vec<&records::Record> = Vec::new();
    let fetched = world.network.fetch(server);
    claims.extend(fetched.iter().filter(|r| r.kind() == Kind::AgeClaim && r.author() == who));
    claims.into_iter().map(|r| r.body() == [1]).collect()
}

fn born(birth_date: &str) -> NewIdentityInput {
    NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: birth_date.into() }
}

/// Decision 18 (B13 §3, B7 §9, PO acceptance test 4a): someone whose claim
/// says "not adult" restores with a birth date that makes them 18. The raise
/// waits 30 days (`pendingBirthDate`), nothing is posted, and an 18+ server
/// stays shut; after the 30 days the sync round posts "adult" and the 18+
/// server opens. A restore can't skip it.
#[test]
fn a_restore_that_raises_the_age_waits_thirty_days() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let open = owner.core.create_server("Open", AgeRestriction::None).unwrap();
    let night = owner.core.create_server("Night", AgeRestriction::Eighteen).unwrap();
    // Kim is 17 (NOW is 2026-11-03), joins Open: "not adult".
    let kim = world.peer();
    let created = kim.core.create_identity(born("2009-06-01")).unwrap();
    let kim_id = created.identity.id.clone();
    kim.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false]);

    // A new computer, a birth date that gives 18: the raise waits.
    let laptop = world.peer();
    let restored = laptop.core.restore_identity_with(created.words.clone(), Some(born("2008-06-01"))).unwrap();
    assert_eq!(restored.pending_birth_date, None, "nothing known before a server says so");
    laptop.core.join_server(&open.invite_link).unwrap();
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false], "the raise went out at once");
    let pending = laptop.core.get_identity().unwrap().unwrap().pending_birth_date.expect("pending");
    assert_eq!(pending.date, "2008-06-01");
    // 30 days from when the raise was found (the test clock ticks per read).
    let due = common::NOW_MS + api::AGE_RAISE_DELAY_MS;
    assert!((due..due + 1_000).contains(&pending.effective_at), "{}", pending.effective_at);
    // Still under 18 for the core: the 18+ server stays shut.
    laptop.core.join_server(&night.invite_link).unwrap();
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1, "joined 18+ during the wait");
    // A sync round before the 30 days: nothing.
    advance(&world, api::AGE_RAISE_DELAY_MS - 60_000);
    laptop.core.sync_now().unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false]);

    // After the 30 days: "adult" goes out, the wait is cleared, 18+ opens.
    advance(&world, 120_000);
    laptop.events.take();
    laptop.core.sync_now().unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false, true]);
    assert_eq!(laptop.core.get_identity().unwrap().unwrap().pending_birth_date, None);
    assert!(laptop.events.take().iter().any(|e| matches!(e, Event::IdentityChanged(_))));
    laptop.core.join_server(&night.invite_link).unwrap();
    assert_eq!(laptop.core.list_servers().unwrap().len(), 2);
    assert_eq!(claims_by(&world, &night.id, &kim_id), [true]);
    // No second wait, and no duplicate claim, on the next rounds.
    laptop.core.sync_now().unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false, true]);
}

/// Decision 18: a lower age counts at once. An adult restores with a birth
/// date that makes them 17: "not adult" is posted on the rejoin, with no
/// wait and no `pendingBirthDate`.
#[test]
fn a_restore_that_lowers_the_age_counts_at_once() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let open = owner.core.create_server("Open", AgeRestriction::None).unwrap();
    let ana = world.peer();
    let created = ana.core.create_identity(born("1990-05-01")).unwrap();
    let ana_id = created.identity.id.clone();
    ana.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &ana_id), [true]);

    let laptop = world.peer();
    laptop.core.restore_identity_with(created.words.clone(), Some(born("2009-06-01"))).unwrap();
    laptop.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &ana_id), [true, false], "a lowering waits for nothing");
    assert_eq!(laptop.core.get_identity().unwrap().unwrap().pending_birth_date, None);
}

/// Tech Lead (#306): turning 18 with the birth date given at sign-up is a
/// birthday, not a correction: no 30 days. Kim signs up at 17, a day before
/// her 18th birthday, and claims "not adult" in Open. After her birthday she
/// leaves and rejoins Open: "adult" goes out at once, nothing is pending, and
/// an 18+ server lets her in.
#[test]
fn turning_eighteen_with_the_same_birth_date_does_not_wait() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let open = owner.core.create_server("Open", AgeRestriction::None).unwrap();
    let night = owner.core.create_server("Night", AgeRestriction::Eighteen).unwrap();
    owner.core.sync_now().unwrap();
    // NOW is 2026-11-03: born 2008-11-04, Kim is 18 tomorrow.
    let kim = world.peer();
    let kim_id = kim.core.create_identity(born("2008-11-04")).unwrap().identity.id;
    kim.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false]);
    kim.core.join_server(&night.invite_link).unwrap();
    assert_eq!(kim.core.list_servers().unwrap().len(), 1, "joined 18+ at 17");

    advance(&world, 2 * 86_400_000);
    kim.core.leave_server(&open.id).unwrap();
    kim.core.sync_now().unwrap();
    assert!(kim.core.list_servers().unwrap().is_empty());
    kim.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &kim_id), [false, true], "a birthday waited");
    assert_eq!(kim.core.get_identity().unwrap().unwrap().pending_birth_date, None);
    kim.core.join_server(&night.invite_link).unwrap();
    assert_eq!(kim.core.list_servers().unwrap().len(), 2);
}

/// Security Lead (#306): a 15-year-old restores with a date that makes them
/// 18 tomorrow. It agrees with their "not adult" claim, but that proves
/// nothing: the day after, their "18th birthday" is a raise from a changed
/// date, so it waits 30 days like any other.
#[test]
fn a_restored_date_just_under_eighteen_still_waits() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let open = owner.core.create_server("Open", AgeRestriction::None).unwrap();
    let night = owner.core.create_server("Night", AgeRestriction::Eighteen).unwrap();
    // Teo is 15 (NOW is 2026-11-03), claims "not adult" in Open.
    let teo = world.peer();
    let created = teo.core.create_identity(born("2011-06-01")).unwrap();
    let teo_id = created.identity.id.clone();
    teo.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &teo_id), [false]);

    // Restored with 2008-11-04: 17 today, 18 tomorrow. Agrees for now.
    let laptop = world.peer();
    laptop.core.restore_identity_with(created.words.clone(), Some(born("2008-11-04"))).unwrap();
    laptop.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &teo_id), [false]);
    assert_eq!(laptop.core.get_identity().unwrap().unwrap().pending_birth_date, None);

    // The "birthday": leave and rejoin. The raise waits; no "adult" goes out.
    advance(&world, 2 * 86_400_000);
    laptop.core.leave_server(&open.id).unwrap();
    laptop.core.sync_now().unwrap();
    laptop.core.join_server(&open.invite_link).unwrap();
    assert_eq!(claims_by(&world, &open.id, &teo_id), [false], "the restored date skipped the wait");
    assert!(laptop.core.get_identity().unwrap().unwrap().pending_birth_date.is_some());
    laptop.core.join_server(&night.invite_link).unwrap();
    assert!(!laptop.core.list_servers().unwrap().iter().any(|s| s.id == night.id), "18+ during the wait");
}

/// Restore servers, phase A (#291): every sync round seals my server list
/// for the holders (here the loopback network). A restore on a clean
/// computer fetches it and rejoins each server as the same member: no new
/// join, profile or age claim, still the owner of mine. A server I left
/// isn't entered again.
#[test]
fn a_restore_brings_my_servers_back_from_the_backup() {
    let world = World::new();
    let me = world.peer();
    let created = me.core.create_identity(adult()).unwrap();
    assert!(answer(&me, &created.words, &[]).1.unwrap().ok);
    let my_id = me
        .core
        .update_profile(ProfileInput { display_name: "MoA".into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap()
        .id;
    let bob = world.peer();
    sign_up(&bob, "Bob");
    let mine: Vec<ServerSummary> =
        (0..3).map(|i| me.core.create_server(&format!("Mine {i}"), AgeRestriction::None).unwrap()).collect();
    let bobs = bob.core.create_server("Bob's", AgeRestriction::None).unwrap();
    let left = bob.core.create_server("Left", AgeRestriction::None).unwrap();
    me.core.join_server(&bobs.invite_link).unwrap();
    me.core.join_server(&left.invite_link).unwrap();
    me.core.sync_now().unwrap();
    me.core.leave_server(&left.id).unwrap();
    me.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    let mut expected: Vec<String> = mine.iter().map(|s| s.id.clone()).chain([bobs.id.clone()]).collect();
    expected.sort();
    let posts = |server: &str| {
        (records_by(&world, server, &my_id, Kind::Join), records_by(&world, server, &my_id, Kind::Post))
    };
    let before: Vec<_> = expected.iter().map(|s| posts(s)).collect();

    // A clean computer, the same words.
    let laptop = world.peer();
    laptop.core.restore_identity(created.words.clone()).unwrap();
    let mut back: Vec<String> = laptop.core.list_servers().unwrap().into_iter().map(|s| s.id).collect();
    back.sort();
    assert_eq!(back, expected, "the left server came back, or one is missing");
    let after: Vec<_> = expected.iter().map(|s| posts(s)).collect();
    assert_eq!(after, before, "a rejoin posted over what the servers hold");
    for server in &mine {
        let owner = laptop.core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap().owner_id;
        assert_eq!(owner, my_id);
    }
    // Nothing more to do: the next rounds don't re-add or re-post.
    laptop.core.sync_now().unwrap();
    assert_eq!(laptop.core.list_servers().unwrap().len(), expected.len());
    // G-91: done, counting the live servers only (not the one I left).
    let done = laptop.core.get_server_restore();
    assert_eq!((done.state, done.found, done.waiting), (ServerRestoreState::Done, 4, 0));

    // Another account's words find nothing of mine: still searching.
    let stranger = world.peer();
    stranger.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    assert!(stranger.core.list_servers().unwrap().is_empty());
    assert_eq!(stranger.core.get_server_restore().state, ServerRestoreState::Searching);
}

/// A network that counts backup fetches and puts.
struct CountingNet {
    world: Arc<LoopbackNetwork>,
    fetches: std::sync::atomic::AtomicUsize,
    puts: std::sync::atomic::AtomicUsize,
}

impl CountingNet {
    fn counts(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::SeqCst;
        (self.fetches.load(SeqCst), self.puts.load(SeqCst))
    }
}

impl Network for CountingNet {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }
    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.world.fetch(server)
    }
    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        self.world.fetch_invite(handle)
    }
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        self.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.world.put_backup(tag, blob);
    }
    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        self.fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.world.fetch_backup(tag)
    }
}

/// Tech Lead (#317): the backup is fetched and put only when my server set
/// changed, at login (the first round after start), or every 24 h. Rounds
/// with nothing new fetch and put nothing (a real holder allows 60 fetches
/// an hour; rounds come every 2 s).
#[test]
fn unchanged_rounds_neither_fetch_nor_put_the_backup() {
    let world = World::new();
    let secrets = Arc::new(MemoryStore::new());
    let net = Arc::new(CountingNet {
        world: world.network.clone(),
        fetches: Default::default(),
        puts: Default::default(),
    });
    let me = world.peer_on(net.clone(), secrets.clone(), None, Arc::new(PendingGroupKeys));
    sign_up(&me, "MoA");
    me.core.create_server("One", AgeRestriction::None).unwrap();
    me.core.sync_now().unwrap();
    assert_eq!(net.counts(), (1, 1), "login round");
    for _ in 0..20 {
        advance(&world, 2_000);
        me.core.sync_now().unwrap();
    }
    assert_eq!(net.counts(), (1, 1), "rounds with nothing new fetched or put");
    // A change: one fetch, one put.
    me.core.create_server("Two", AgeRestriction::None).unwrap();
    me.core.sync_now().unwrap();
    me.core.sync_now().unwrap();
    assert_eq!(net.counts(), (2, 2));
    // 24 h later, unchanged: put again (holders keep it, copies heal).
    advance(&world, api::BACKUP_REPUBLISH_MS);
    me.core.sync_now().unwrap();
    me.core.sync_now().unwrap();
    assert_eq!(net.counts(), (3, 3));
}

/// G-91: an account with no servers and no backup anywhere fetched the
/// backup on every 2-second round (nothing marked the empty set as
/// checked). Now it's once, then again only when the set changes or the
/// 24-hour republish is due.
#[test]
fn an_account_without_servers_fetches_the_backup_once() {
    let world = World::new();
    let net = Arc::new(CountingNet {
        world: world.network.clone(),
        fetches: Default::default(),
        puts: Default::default(),
    });
    let me = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&me, "New");
    for _ in 0..30 {
        me.core.sync_now().unwrap();
        advance(&world, 2_000);
    }
    assert_eq!(net.counts(), (1, 0), "one fetch, nothing to put");
    me.core.create_server("First", AgeRestriction::None).unwrap();
    me.core.sync_now().unwrap();
    assert_eq!(net.counts(), (2, 1));
}

/// A channel-order post signed by `key` directly (as a client that skips
/// the core's own role check would), on every control record so far.
fn raw_order_post(world: &World, server: &str, key: &SigningKey, channel: &str, position: &str) {
    let server_key = ServerId::from_bytes(hex::decode(server).unwrap().try_into().unwrap());
    let text = format!(r#"{{"mvs":"mvs/channel-order/v1","v":1,"pos":{{"{channel}":"{position}"}}}}"#);
    let heads =
        world.network.fetch(server_key).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
    let post = authority::sign_control(key, server_key, 900, heads, 3, &authority::Action::Post { text }).unwrap();
    world.network.publish(&post);
}

fn channel_names(channels: &[Channel]) -> Vec<String> {
    channels.iter().map(|c| c.name.clone()).collect()
}

/// G-11 (Tech Lead's design): the owner moves a channel and every member
/// sees the same order; a plain member can't, and their raw post doesn't
/// count; an admin's post counts, but not one they sign after a demotion;
/// unplaced channels keep today's order.
#[test]
fn channel_order_is_shared_and_only_admins_count() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Order", AgeRestriction::None).unwrap();
    for name in ["alpha", "beta", "gamma"] {
        owner.core.create_channel(&server.id, name, false).unwrap();
    }
    let bob = world.peer();
    bob.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    let bob_key = identity::RecoveryPhrase::parse(LEGAL).unwrap().identity().signing_key().clone();
    let bob_id = bob.core.get_identity().unwrap().unwrap().id;
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();

    // Unplaced: today's order, no positions.
    let today = owner.core.list_channels(&server.id).unwrap();
    assert!(today.iter().all(|c| c.position.is_none()));
    let id = |name: &str| today.iter().find(|c| c.name == name).unwrap().id.clone();
    assert_eq!(channel_names(&bob.core.list_channels(&server.id).unwrap()), channel_names(&today));

    // The owner moves gamma first: the same order everywhere, with positions.
    owner.events.take();
    // Before the first other channel (unplaced: the order they were made).
    let first = today.iter().find(|c| c.name != "gamma").unwrap().id.clone();
    let moved = owner.core.move_channel(&server.id, &id("gamma"), Some(&first), None).unwrap();
    assert_eq!(moved[0].name, "gamma");
    assert!(moved.iter().all(|c| c.position.is_some()), "the first move places every channel");
    assert_eq!(channel_names(&owner.core.list_channels(&server.id).unwrap()), channel_names(&moved));
    assert!(owner.events.take().iter().any(|e| matches!(e, Event::ChannelUpdated(c) if c.name == "gamma")));
    bob.core.sync_now().unwrap();
    assert_eq!(channel_names(&bob.core.list_channels(&server.id).unwrap()), channel_names(&moved));
    // Then alpha after gamma: one key between its neighbours.
    let order = owner.core.move_channel(&server.id, &id("alpha"), None, Some(&id("gamma"))).unwrap();
    assert_eq!(&channel_names(&order)[..2], ["gamma", "alpha"]);

    // Errors.
    let err = |r: CoreResult<Vec<Channel>>| r.unwrap_err().code;
    assert_eq!(err(bob.core.move_channel(&server.id, &id("beta"), None, None)), ErrorCode::NotAllowed);
    assert_eq!(err(owner.core.move_channel(&server.id, &"ab".repeat(32), None, None)), ErrorCode::NotFound);
    assert_eq!(err(owner.core.move_channel(&server.id, &id("beta"), Some(&"ab".repeat(32)), None)), ErrorCode::BadRequest);
    assert_eq!(
        err(owner.core.move_channel(&server.id, &id("beta"), Some(&id("gamma")), Some(&id("alpha")))),
        ErrorCode::BadRequest,
        "before and after aren't one gap"
    );

    // Bob, a plain member, signs a post himself: it doesn't count.
    raw_order_post(&world, &server.id, &bob_key, &id("beta"), "1");
    owner.core.sync_now().unwrap();
    assert_eq!(channel_names(&owner.core.list_channels(&server.id).unwrap()), channel_names(&order));

    // Promoted to admin, his post counts; demoted, his later one doesn't.
    owner.core.grant_role(&server.id, &bob_id, Role::Admin).unwrap();
    raw_order_post(&world, &server.id, &bob_key, &id("beta"), "1");
    owner.core.sync_now().unwrap();
    let as_admin = owner.core.list_channels(&server.id).unwrap();
    assert_eq!(as_admin[0].name, "beta", "an admin's post didn't count");
    owner.core.revoke_role(&server.id, &bob_id).unwrap();
    raw_order_post(&world, &server.id, &bob_key, &id("beta"), "zz");
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    let after = owner.core.list_channels(&server.id).unwrap();
    assert_eq!(channel_names(&after), channel_names(&as_admin), "a demoted admin's post counted");
    assert_eq!(channel_names(&bob.core.list_channels(&server.id).unwrap()), channel_names(&after));
}

/// G-11: two admins move channels at the same time, neither seeing the
/// other's move; once they meet, all three peers agree on one order.
#[test]
fn concurrent_channel_moves_converge() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Race", AgeRestriction::None).unwrap();
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    for name in ["alpha", "beta", "gamma", "delta"] {
        owner.core.create_channel(&server.id, name, false).unwrap();
    }
    let partition = Partition::new(&world.network);
    let dan = world.peer_on(partition.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    let dan_id = sign_up(&dan, "Dan").id;
    dan.core.join_server(&server.invite_link).unwrap();
    let carol = world.peer();
    sign_up(&carol, "Carol");
    carol.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.grant_role(&server.id, &dan_id, Role::Admin).unwrap();
    // Everyone placed once, so the next moves are single keys.
    let list = owner.core.list_channels(&server.id).unwrap();
    owner.core.move_channel(&server.id, &list[0].id, None, None).unwrap();
    dan.core.sync_now().unwrap();
    carol.core.sync_now().unwrap();
    let id = |name: &str| list.iter().find(|c| c.name == name).unwrap().id.clone();

    partition.cut(server_key);
    // An anchor that is neither moved channel (IDs, so today's order, are random).
    let anchor = owner.core.list_channels(&server.id).unwrap().into_iter().find(|c| c.name != "delta" && c.name != "gamma").unwrap();
    let (first, anchor_name) = (anchor.id.clone(), anchor.name.clone());
    owner.core.move_channel(&server.id, &id("delta"), Some(&first), None).unwrap();
    dan.core.move_channel(&server.id, &id("gamma"), Some(&first), None).unwrap();
    partition.heal();
    for peer in [&owner, &dan, &carol, &owner, &dan] {
        peer.core.sync_now().unwrap();
    }
    let seen: Vec<Vec<String>> =
        [&owner, &dan, &carol].iter().map(|p| channel_names(&p.core.list_channels(&server.id).unwrap())).collect();
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], seen[2]);
    // Both moved channels sit right before the anchor, in one agreed order.
    let at = seen[0].iter().position(|n| *n == anchor_name).unwrap();
    assert!(at >= 2);
    assert_eq!(seen[0][at - 2..at].iter().map(String::as_str).collect::<BTreeSet<_>>(), BTreeSet::from(["delta", "gamma"]));
}

/// Security Lead (#323): a plain member's channel-order spam costs nothing
/// and changes nothing. 500 posts from someone who was never owner or admin
/// are skipped before any resolving: listing channels stays fast and the
/// order stays the owner's.
#[test]
fn channel_order_spam_from_a_member_is_cheap_and_ignored() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Spam", AgeRestriction::None).unwrap();
    for name in ["alpha", "beta", "gamma"] {
        owner.core.create_channel(&server.id, name, false).unwrap();
    }
    let bob = world.peer();
    bob.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    let bob_key = identity::RecoveryPhrase::parse(LEGAL).unwrap().identity().signing_key().clone();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let list = owner.core.list_channels(&server.id).unwrap();
    let last = list.last().unwrap().id.clone();
    let order = owner.core.move_channel(&server.id, &last, Some(&list[0].id), None).unwrap();

    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let heads: Vec<records::RecordId> =
        world.network.fetch(server_key).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
    for i in 0..500u64 {
        let text = format!(r#"{{"mvs":"mvs/channel-order/v1","v":1,"pos":{{"{last}":"{}"}}}}"#, i + 1);
        let post = authority::sign_control(
            &bob_key,
            server_key,
            1_000 + i,
            heads.clone(),
            4 + i,
            &authority::Action::Post { text },
        )
        .unwrap();
        world.network.publish(&post);
    }
    owner.core.sync_now().unwrap();
    let start = std::time::Instant::now();
    for _ in 0..10 {
        assert_eq!(channel_names(&owner.core.list_channels(&server.id).unwrap()), channel_names(&order));
    }
    // Resolving each post's past would take tens of seconds here.
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
}

/// G-21 (new-messages divider): `unreadCount` and `firstUnreadIndex` from
/// the local read marker, my own messages not counted; `markRead` resets
/// both; history from before I joined isn't unread; 300 unread are counted
/// from the stored records, quickly.
#[test]
fn unread_counts_follow_the_read_marker() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Unread");
    owner.core.send_message(&channel, "before Bob joined", None).unwrap();
    let bob = joiner(&world, &server, "Bob");
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    let unread = |peer: &Peer| -> (Option<u64>, Option<u64>, bool) {
        let list = peer.core.list_channels(&server.id).unwrap();
        let c = list.into_iter().find(|c| c.id == channel).unwrap();
        (c.unread_count, c.first_unread_index, c.unread)
    };
    // Nothing new since Bob joined.
    assert_eq!(unread(&bob), (Some(0), None, false));

    // Bob's own message first, then the owner's and Bob's mixed.
    bob.core.send_message(&channel, "b0", None).unwrap();
    owner.core.sync_now().unwrap();
    for text in ["o1", "o2"] {
        owner.core.send_message(&channel, text, None).unwrap();
    }
    bob.core.sync_now().unwrap();
    bob.core.send_message(&channel, "b1", None).unwrap();
    owner.core.send_message(&channel, "o3", None).unwrap();
    bob.core.sync_now().unwrap();
    let count = bob.core.get_message_count(&channel).unwrap() as u64;
    let (n, first, flag) = unread(&bob);
    assert_eq!((n, flag), (Some(3), true));
    let first = first.expect("an index") as usize;
    let page = bob.core.get_messages(&channel, first, count as usize).unwrap().messages;
    assert_eq!(page[0].body, "o1", "firstUnreadIndex points past Bob's own b0");
    // The owner sees Bob's two (the owner joined first).
    owner.core.sync_now().unwrap();
    assert_eq!(unread(&owner).0, Some(2));

    // markRead: both reset, with channel.updated.
    bob.events.take();
    bob.core.handle(&format!(r#"{{"id":1,"cmd":"markRead","args":{{"channelId":"{channel}"}}}}"#));
    assert_eq!(unread(&bob), (Some(0), None, false));
    assert!(bob.events.take().iter().any(|e| matches!(e, Event::ChannelUpdated(c) if c.id == channel && c.unread_count == Some(0))));

    // 300 unread: counted from the stored records, quickly.
    for i in 0..300 {
        owner.core.send_message(&channel, &format!("m{i}"), None).unwrap();
    }
    bob.core.sync_now().unwrap();
    let start = std::time::Instant::now();
    let (n, first, _) = unread(&bob);
    assert_eq!(n, Some(300));
    assert_eq!(first, Some(count));
    assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
}

/// G-24 (@mentions): a `<@userId>` token marks the message for that member
/// (`mentionsMe`), lists the mentioned members (`mentions`, current members
/// only: a stranger's or a former member's token is left out), and counts in
/// the channel's and the server's mention badge until `markRead`.
#[test]
fn mentions_mark_the_message_and_count_until_read() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Talk");
    let nadav = joiner(&world, &server, "Nadav");
    let noa = joiner(&world, &server, "Noa");
    owner.core.sync_now().unwrap();
    for peer in [&nadav, &noa] {
        peer.core.sync_now().unwrap();
    }
    let id = |peer: &Peer| peer.core.get_identity().unwrap().unwrap().id;
    let (nadav_id, noa_id) = (id(&nadav), id(&noa));
    let stranger = "ab".repeat(32);
    owner
        .core
        .send_message(&channel, &format!("hi <@{nadav_id}> and <@{noa_id}> and <@{stranger}>"), None)
        .unwrap();
    owner.core.send_message(&channel, "no mention here", None).unwrap();
    nadav.core.sync_now().unwrap();

    let count = nadav.core.get_message_count(&channel).unwrap();
    let page = nadav.core.get_messages(&channel, 0, count).unwrap().messages;
    let mention = page.iter().find(|m| m.body.starts_with("hi ")).unwrap();
    assert_eq!(mention.mentions_me, Some(true));
    assert_eq!(mention.mentions.as_deref(), Some(&[nadav_id.clone(), noa_id.clone()][..]), "a stranger listed");
    let plain = page.iter().find(|m| m.body == "no mention here").unwrap();
    assert_eq!((plain.mentions_me, plain.mentions.as_ref()), (None, None));

    // The badge: the channel and the server count it until read.
    let channels = nadav.core.list_channels(&server.id).unwrap();
    let c = channels.iter().find(|c| c.id == channel).unwrap();
    assert_eq!((c.mentions, c.unread_count), (1, Some(2)));
    let summary = nadav.core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap();
    assert_eq!((summary.mentions, summary.unread), (1, true));
    nadav.core.mark_read(&channel).unwrap();
    let c = nadav.core.list_channels(&server.id).unwrap().into_iter().find(|c| c.id == channel).unwrap();
    assert_eq!(c.mentions, 0);
    assert_eq!(nadav.core.list_servers().unwrap()[0].mentions, 0);

    // Noa leaves: her token stays in the body, but she's no longer listed.
    noa.core.leave_server(&server.id).unwrap();
    noa.core.sync_now().unwrap();
    nadav.core.sync_now().unwrap();
    let page = nadav.core.get_messages(&channel, 0, count).unwrap().messages;
    let mention = page.iter().find(|m| m.body.starts_with("hi ")).unwrap();
    assert!(mention.body.contains(&format!("<@{noa_id}>")));
    assert_eq!(mention.mentions.as_deref(), Some(&[nadav_id][..]));
}

/// A network that holds backups but can't reach any server's records until
/// `reachable` is set, and hides the backups while `hidden` is set; it
/// counts backup fetches and server fetches.
struct FarServers {
    world: Arc<LoopbackNetwork>,
    reachable: std::sync::atomic::AtomicBool,
    hidden: std::sync::atomic::AtomicBool,
    /// Peers answer without the genesis (a partial fetch).
    partial: std::sync::atomic::AtomicBool,
    /// Peers answer without this member's join records.
    hide_joins_of: std::sync::Mutex<Option<PublicKey>>,
    fetches: std::sync::atomic::AtomicUsize,
    server_fetches: std::sync::atomic::AtomicUsize,
}

impl FarServers {
    fn new(world: &World) -> Arc<FarServers> {
        Arc::new(FarServers {
            world: world.network.clone(),
            reachable: Default::default(),
            hidden: Default::default(),
            partial: Default::default(),
            hide_joins_of: Default::default(),
            fetches: Default::default(),
            server_fetches: Default::default(),
        })
    }
}

impl Network for FarServers {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }
    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.server_fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.reachable.load(std::sync::atomic::Ordering::SeqCst) {
            let mut records = self.world.fetch(server);
            if self.partial.load(std::sync::atomic::Ordering::SeqCst) {
                records.retain(|r| r.kind() != Kind::Genesis);
            }
            if let Some(hidden) = *self.hide_joins_of.lock().unwrap() {
                records.retain(|r| !(r.kind() == Kind::Join && r.author() == hidden));
            }
            records
        } else {
            Vec::new()
        }
    }
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        self.world.put_backup(tag, blob);
    }
    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        self.fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.hidden.load(std::sync::atomic::Ordering::SeqCst) {
            Vec::new()
        } else {
            self.world.fetch_backup(tag)
        }
    }
}

/// The `serverRestore.changed` payloads since the last take.
fn restore_events(peer: &Peer) -> Vec<ServerRestore> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::ServerRestoreChanged(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn restore(state: ServerRestoreState, found: u32, waiting: u32) -> ServerRestore {
    ServerRestore { state, found, waiting }
}

/// An identity with one server of its own, backed up.
fn backed_up_owner(world: &World) -> Vec<String> {
    let me = world.peer();
    let created = me.core.create_identity(adult()).unwrap();
    assert!(answer(&me, &created.words, &[]).1.unwrap().ok);
    me.core.create_server("Mine", AgeRestriction::None).unwrap();
    me.core.sync_now().unwrap();
    created.words
}

/// dev-sync on #339: while no backup is found, the search is retried with
/// backoff (1 min, 2, 4, … up to 1 h), not every sync round. G-91: the
/// state says `searching` meanwhile.
#[test]
fn a_restore_searches_for_its_backup_with_backoff() {
    let world = World::new();
    let words = backed_up_owner(&world);
    let net = FarServers::new(&world);
    net.hidden.store(true, std::sync::atomic::Ordering::SeqCst);
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    let laptop = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::None, 0, 0));
    laptop.core.restore_identity(words).unwrap();
    assert_eq!(restore_events(&laptop), [restore(ServerRestoreState::Searching, 0, 0)]);
    let fetches = || net.fetches.load(std::sync::atomic::Ordering::SeqCst);
    laptop.core.sync_now().unwrap(); // the login backup round fetches once too
    let base = fetches();
    let round = |ms: u64| {
        advance(&world, ms);
        laptop.core.sync_now().unwrap();
        fetches() - base
    };
    // Rounds every 2 s for a minute: no retry until the first minute is up.
    for _ in 0..25 {
        assert_eq!(round(2_000), 0);
    }
    assert_eq!(round(15_000), 1, "the 1-minute retry");
    assert_eq!(round(60_000), 1, "then it waits 2 minutes");
    assert_eq!(round(61_000), 2);
    assert_eq!(round(4 * 60_000 + 1_000), 3, "then 4");
    assert_eq!(round(8 * 60_000 + 1_000), 4, "then 8");
    assert_eq!(round(16 * 60_000 + 1_000), 5, "then 16");
    assert_eq!(round(32 * 60_000 + 1_000), 6, "then 32");
    assert_eq!(round(30 * 60_000), 6, "not yet: the wait is an hour now");
    assert_eq!(round(30 * 60_000 + 1_000), 7, "then at most an hour");
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Searching, 0, 0));
    assert!(restore_events(&laptop).is_empty(), "no event without a change");
    // The backup can be found: the next retry brings the server back, then stops.
    net.hidden.store(false, std::sync::atomic::Ordering::SeqCst);
    // (+1: the server set changed, so that round also writes the backup.)
    assert_eq!(round(60 * 60_000 + 1_000), 9);
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);
    assert_eq!(restore_events(&laptop), [restore(ServerRestoreState::Done, 1, 0)]);
    assert_eq!(round(2 * 60 * 60_000), 9, "done: no more retries");
}

/// G-91 (PO criterion 3): a server I was kicked from after my last backup,
/// or that was closed, still reads as live in that backup, but doesn't come
/// back, and isn't left counted as waiting.
#[test]
fn a_restore_leaves_out_servers_i_was_kicked_from_or_that_closed() {
    let world = World::new();
    let me = world.peer();
    let created = me.core.create_identity(adult()).unwrap();
    assert!(answer(&me, &created.words, &[]).1.unwrap().ok);
    let my_id = me.core.get_identity().unwrap().unwrap().id;
    let bob = world.peer();
    sign_up(&bob, "Bob");
    let mine = me.core.create_server("Mine", AgeRestriction::None).unwrap();
    let kicked = bob.core.create_server("Kicked", AgeRestriction::None).unwrap();
    let closed = bob.core.create_server("Closed", AgeRestriction::None).unwrap();
    me.core.join_server(&kicked.invite_link).unwrap();
    me.core.join_server(&closed.invite_link).unwrap();
    me.core.sync_now().unwrap(); // the backup lists all three as live
    bob.core.sync_now().unwrap();
    bob.core.kick_member(&kicked.id, &my_id).unwrap();
    bob.core.close_server(&closed.id).unwrap();
    bob.core.sync_now().unwrap();

    let laptop = world.peer();
    laptop.core.restore_identity(created.words).unwrap();
    let back: Vec<String> = laptop.core.list_servers().unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(back, [mine.id]);
    let done = laptop.core.get_server_restore();
    assert_eq!((done.state, done.found, done.waiting), (ServerRestoreState::Done, 3, 0));
}

/// G-91 (PO criterion 1): once the backup is found, a server nobody can be
/// reached for is tried again every 30 s, without fetching the backup
/// again, so it is back within 2 minutes of a member being reachable. The
/// state says `waiting` with the count meanwhile, then `done`.
#[test]
fn a_found_restore_rejoins_soon_after_a_member_is_reachable() {
    let world = World::new();
    let words = backed_up_owner(&world);
    let net = FarServers::new(&world);
    let laptop = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    laptop.core.restore_identity(words).unwrap();
    assert!(laptop.core.list_servers().unwrap().is_empty(), "nobody online yet");
    assert_eq!(
        restore_events(&laptop),
        [restore(ServerRestoreState::Searching, 0, 0), restore(ServerRestoreState::Waiting, 1, 1)]
    );
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Waiting, 1, 1));
    let load = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);
    laptop.core.sync_now().unwrap();
    let (fetches, tries) = (load(&net.fetches), load(&net.server_fetches));
    // An hour of rounds every 2 s: one try every 30 s, and no backup fetch.
    for _ in 0..1_800 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert_eq!(load(&net.fetches), fetches, "the backup isn't fetched again");
    let retried = load(&net.server_fetches) - tries;
    assert!((119..=121).contains(&retried), "{retried} tries in an hour");
    assert!(restore_events(&laptop).is_empty());
    // A member is reachable: back within 30 s.
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut waited = 0;
    while laptop.core.list_servers().unwrap().is_empty() {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
        waited += 2_000;
        assert!(waited <= 30_000, "not back within 30 s");
    }
    assert_eq!(restore_events(&laptop), [restore(ServerRestoreState::Done, 1, 0)]);
    for _ in 0..30 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Done, 1, 0));
    assert!(restore_events(&laptop).is_empty(), "done stays done");
}

/// Owner bug (v0.4.1): unread dots stuck at the channel or server level. The
/// core sent no `channel.updated` when a message arrived, and no
/// `server.updated` after `markRead`, so the UI's state drifted from the read
/// marker. Now: a message from someone else brings `channel.updated` and a
/// counted `server.updated` (unread, mentions); `markRead` brings both back
/// to zero; my own messages don't count; the marker survives a restart.
#[test]
fn unread_dots_follow_new_messages_and_mark_read() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Dots");
    let dir = std::env::temp_dir().join(format!("mvs-api-dots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = Arc::new(MemoryStore::new());
    let bob = keyed_peer(&world, secrets.clone(), Some(dir.join("core.db")));
    let bob_id = sign_up(&bob, "Bob").id;
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    let updates = |peer: &Peer| -> (Vec<Channel>, Vec<ServerSummary>) {
        let mut channels = Vec::new();
        let mut servers = Vec::new();
        for e in peer.events.take() {
            match e {
                Event::ChannelUpdated(c) if c.id == channel => channels.push(c),
                Event::ServerUpdated(s) if s.id == server.id => servers.push(s),
                _ => {}
            }
        }
        (channels, servers)
    };
    updates(&bob);

    // A message mentioning Bob arrives: both levels light up, live.
    owner.core.send_message(&channel, &format!("hey <@{bob_id}>"), None).unwrap();
    bob.core.sync_now().unwrap();
    let (channels, servers) = updates(&bob);
    let c = channels.last().expect("channel.updated on a new message");
    assert_eq!((c.unread, c.unread_count, c.mentions), (true, Some(1), 1));
    let s = servers.last().expect("server.updated on a new message");
    assert_eq!((s.unread, s.mentions), (true, 1));

    // Read: both levels clear, with events.
    bob.core.mark_read(&channel).unwrap();
    let (channels, servers) = updates(&bob);
    let c = channels.last().expect("channel.updated after markRead");
    assert_eq!((c.unread, c.unread_count, c.mentions, c.first_unread_index), (false, Some(0), 0, None));
    let s = servers.last().expect("server.updated after markRead");
    assert_eq!((s.unread, s.mentions), (false, 0));

    // My own message: nothing to light up.
    bob.core.send_message(&channel, "mine", None).unwrap();
    bob.core.sync_now().unwrap();
    assert!(updates(&bob).0.iter().all(|c| !c.unread));
    assert!(!bob.core.list_servers().unwrap()[0].unread);

    // The marker survives a restart.
    drop(bob);
    let bob = keyed_peer(&world, secrets, Some(dir.join("core.db")));
    bob.core.sync_now().unwrap();
    let c = bob.core.list_channels(&server.id).unwrap().into_iter().find(|c| c.id == channel).unwrap();
    assert_eq!((c.unread, c.unread_count), (false, Some(0)));
    owner.core.send_message(&channel, "after the restart", None).unwrap();
    bob.core.sync_now().unwrap();
    let c = bob.core.list_channels(&server.id).unwrap().into_iter().find(|c| c.id == channel).unwrap();
    assert_eq!(c.unread_count, Some(1));
    drop(bob);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A 48×48 lossy WebP header (never decoded: the core reads the header),
/// padded with an unknown chunk to `pad` extra bytes.
fn small_webp(side: u16, pad: usize) -> String {
    use base64::Engine;
    let mut vp8 = vec![0, 0, 0, 0x9d, 0x01, 0x2a];
    vp8.extend_from_slice(&side.to_le_bytes());
    vp8.extend_from_slice(&side.to_le_bytes());
    vp8.extend_from_slice(&[0; 8]);
    let mut body = b"WEBP".to_vec();
    for (kind, data) in [(b"VP8 ", vp8), (b"XTRA", vec![7u8; pad])] {
        if kind == b"XTRA" && pad == 0 {
            continue;
        }
        body.extend_from_slice(kind);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut b = b"RIFF".to_vec();
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend(body);
    format!("data:image/webp;base64,{}", base64::engine::general_purpose::STANDARD.encode(b))
}

/// #354 (owner request): my small picture and colour reach other members
/// through my profile post, checked on both sides; changes are coalesced to
/// one post per 10 minutes; a post without them (an older device, a join)
/// leaves them; "" clears them; a crafted bad picture is ignored.
#[test]
fn profile_picture_and_colour_reach_other_members() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let server = owner.core.create_server("Faces", AgeRestriction::None).unwrap();
    let bob = world.peer();
    bob.core.restore_identity(LEGAL.split(' ').map(String::from).collect()).unwrap();
    let bob_key = identity::RecoveryPhrase::parse(LEGAL).unwrap().identity().signing_key().clone();
    let bob_id = bob.core.get_identity().unwrap().unwrap().id;
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    let seen = || {
        owner.core.sync_now().unwrap();
        let m = owner.core.list_members(&server.id).unwrap().into_iter().find(|m| m.id == bob_id).unwrap();
        (m.avatar_data_url, m.color)
    };
    let profile = |avatar: Option<&str>, color: Option<&str>| ProfileInput {
        display_name: "Bob".into(),
        bio: None,
        avatar_data_url: None,
        avatar_small: avatar.map(String::from),
        color: color.map(String::from),
    };
    let posts = || profile_posts(&world, &server.id, &bob_id);

    // Set: the owner sees both.
    let pic = small_webp(48, 0);
    bob.core.update_profile(profile(Some(&pic), Some("#3b82f6"))).unwrap();
    assert_eq!(seen(), (Some(pic.clone()), Some("#3b82f6".to_owned())));
    assert_eq!(bob.core.get_identity().unwrap().unwrap().color.as_deref(), Some("#3b82f6"));

    // Refused on send: an SVG, a 65×65, a bad colour, a picture over 2,560 bytes.
    let err = |p: ProfileInput| bob.core.update_profile(p).unwrap_err().code;
    assert_eq!(err(profile(Some("data:image/svg+xml;base64,PHN2Zy8+"), None)), ErrorCode::BadRequest);
    assert_eq!(err(profile(Some(&small_webp(65, 0)), None)), ErrorCode::BadRequest);
    assert_eq!(err(profile(None, Some("blue"))), ErrorCode::BadRequest);
    assert_eq!(err(profile(Some(&small_webp(48, 2_600)), None)), ErrorCode::BadRequest);
    // A near-largest profile (116 four-byte emoji, a 2,556-byte picture, a
    // colour) fits one post and is published (the 4 KiB check guards it).
    // Every cap a release adds (adult-keys-v1 here, server-meta-v1 next)
    // takes ~16 bytes of every profile post, so the name room left beside
    // the largest picture shrinks: 128 emoji no longer fit (B7-k).
    let mut largest = profile(Some(&small_webp(48, 2_512)), Some("#ffffff"));
    largest.display_name = "🙂".repeat(116);
    // #378: an explicit save posts at once, up to a burst of three.
    let before = posts();
    bob.core.update_profile(largest).unwrap();
    assert_eq!(posts(), before + 1, "the largest profile wasn't published at once");
    bob.core.update_profile(profile(Some(&pic), Some("#3b82f6"))).unwrap();
    assert_eq!(posts(), before + 2, "the third save of the burst");

    // Past the burst: two more changes coalesce into one post, 10 minutes on.
    let before = posts();
    bob.core.update_profile(profile(None, Some("#ff0000"))).unwrap();
    bob.core.update_profile(profile(None, Some("#00ff00"))).unwrap();
    bob.core.sync_now().unwrap();
    assert_eq!(posts(), before, "posted past the burst");
    advance(&world, api::PROFILE_POST_EVERY_MS);
    bob.core.sync_now().unwrap();
    assert_eq!(posts(), before + 1);
    assert_eq!(seen(), (Some(pic.clone()), Some("#00ff00".to_owned())));

    // A post without them (an older device) leaves them; a crafted bad
    // picture (10k×10k) is ignored, not shown.
    older_profile(&world, &server, &bob_key, 50, true);
    assert_eq!(seen(), (Some(pic.clone()), Some("#00ff00".to_owned())));
    let server_key = ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap());
    let heads = world.network.fetch(server_key).iter().filter(|r| r.scope() == Scope::Control).map(|r| r.id()).collect();
    let bomb = r##"{"mvs":"mvs/profile/v1","displayName":"Bob","avatar":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAJxAAACcQCAYAAAAfFcSJAAAAAElFTkSuQmCC","color":"#nothex"}"##;
    let post = authority::sign_control(&bob_key, server_key, 60, heads, 5, &authority::Action::Post { text: bomb.into() }).unwrap();
    world.network.publish(&post);
    assert_eq!(seen(), (Some(pic), Some("#00ff00".to_owned())));

    // "" clears both, for everyone.
    advance(&world, api::PROFILE_POST_EVERY_MS);
    bob.core.update_profile(profile(Some(""), Some(""))).unwrap();
    assert_eq!(seen(), (None, None));
}

/// Tech Lead (#359): the picture and colour go with every profile post, so
/// a server I create or join after setting them shows them too.
#[test]
fn a_new_server_sees_the_picture_set_before() {
    let world = World::new();
    let bob = world.peer();
    let bob_id = sign_up(&bob, "Bob").id;
    let pic = small_webp(48, 0);
    bob.core
        .update_profile(ProfileInput {
            display_name: "Bob".into(),
            bio: None,
            avatar_data_url: None,
            avatar_small: Some(pic.clone()),
            color: Some("#123456".into()),
        })
        .unwrap();
    let look = |peer: &Peer, server: &str| {
        peer.core.sync_now().unwrap();
        let m = peer.core.list_members(server).unwrap().into_iter().find(|m| m.id == bob_id).unwrap();
        (m.avatar_data_url, m.color)
    };
    let expected = (Some(pic), Some("#123456".to_owned()));
    // A server Bob creates afterwards: Carol, who joins it, sees them.
    let mine = bob.core.create_server("Bob's", AgeRestriction::None).unwrap();
    let carol = world.peer();
    sign_up(&carol, "Carol");
    carol.core.join_server(&mine.invite_link).unwrap();
    assert_eq!(look(&carol, &mine.id), expected);
    // A server Bob joins afterwards: its owner sees them.
    let theirs = carol.core.create_server("Carol's", AgeRestriction::None).unwrap();
    bob.core.join_server(&theirs.invite_link).unwrap();
    assert_eq!(look(&carol, &theirs.id), expected);
}

/// #323 (QA on 0.4.2, 1 run in 4): unplaced channels are listed in the order
/// they were made, not by their random IDs, so the owner's first move lands
/// where they asked, and the member sees the same. Eight servers, so a fix
/// that only works for some ID orders fails here: with ID order, all eight
/// listing general, two, three by chance is (1/6)^8.
#[test]
fn unplaced_channels_keep_creation_order_and_the_first_move_lands() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let member = world.peer();
    sign_up(&member, "Member");
    for round in 0..8 {
        let server = owner.core.create_server(&format!("Order {round}"), AgeRestriction::None).unwrap();
        for name in ["two", "three"] {
            owner.core.create_channel(&server.id, name, false).unwrap();
        }
        member.core.join_server(&server.invite_link).unwrap();
        owner.core.sync_now().unwrap();
        member.core.sync_now().unwrap();
        let listed = owner.core.list_channels(&server.id).unwrap();
        let general = listed.iter().find(|c| c.is_default).unwrap().name.clone();
        let made = [general.as_str(), "two", "three"];
        let after = ["three", general.as_str(), "two"];
        assert_eq!(channel_names(&listed), made, "round {round}");
        assert_eq!(channel_names(&member.core.list_channels(&server.id).unwrap()), made);

        let id = |name: &str| listed.iter().find(|c| c.name == name).unwrap().id.clone();
        let moved = owner.core.move_channel(&server.id, &id("three"), Some(&id(&general)), None).unwrap();
        assert_eq!(channel_names(&moved), after, "round {round}");
        member.core.sync_now().unwrap();
        assert_eq!(channel_names(&member.core.list_channels(&server.id).unwrap()), after);
    }
}

fn relay_of(peer: &Peer) -> MemberRelay {
    peer.core.get_member_relay().unwrap()
}

/// The `memberRelay.changed` payloads since the last take.
fn relay_events(peer: &Peer) -> Vec<MemberRelay> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::MemberRelayChanged(m) => Some(m),
            _ => None,
        })
        .collect()
}

/// Member relays, slice 1 (#368): `auto` is on for an owner or admin and off
/// for a plain member; a demotion turns it off and a promotion back on (read
/// from the log); relay-only forces it off and turning it off restores it;
/// `memberRelay.changed` fires once per change and never without one.
#[test]
fn member_relay_follows_my_role_and_is_forced_off() {
    use MemberRelaySetting::{Auto, Off};
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    let bob = world.peer();
    let bob_id = sign_up(&bob, "Bob").id;
    // The shell says "not on battery" at start (RR2: on until it does).
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    bob.core.set_on_battery(false).unwrap();
    bob.core.set_metered(false).unwrap();

    // No server yet: auto, off, no role, the defaults.
    let r = relay_of(&owner);
    assert_eq!((r.setting, r.effective, r.role, r.reason, r.disclosure_seen), (Auto, false, false, None, false));
    assert_eq!(r.daily_cap_mb, api::MEMBER_RELAY_CAP_DEFAULT_MB);
    owner.events.take();

    // An owner under auto: the role, but not relaying until the one-time
    // disclosure is acknowledged (PO on #387); then on. One event each.
    let server = owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    let ev = relay_events(&owner);
    assert_eq!(ev.len(), 1);
    assert!(!ev[0].effective && ev[0].role && !ev[0].disclosure_seen);
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    let ev = relay_events(&owner);
    assert_eq!(ev.len(), 1);
    assert!(ev[0].effective && ev[0].disclosure_seen);

    // A plain member: off, and joining as one changes nothing.
    bob.events.take();
    bob.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    bob.core.sync_now().unwrap();
    assert!(!relay_of(&bob).effective && !relay_of(&bob).role);
    assert!(relay_events(&bob).is_empty(), "nothing changed for a plain member");
    // Bob acknowledges the disclosure now (the toggle's first use).
    bob.core.mark_member_relay_disclosure_seen().unwrap();
    assert_eq!(relay_events(&bob).len(), 1);

    // Promoted to admin (read from the log): on. Nothing new: no event.
    owner.core.grant_role(&server.id, &bob_id, Role::Admin).unwrap();
    bob.core.sync_now().unwrap();
    let ev = relay_events(&bob);
    assert_eq!(ev.len(), 1);
    assert!(ev[0].effective && ev[0].role);
    bob.core.sync_now().unwrap();
    assert!(relay_events(&bob).is_empty(), "no change, no event");

    // Demoted: off under auto. Promoted again: back on.
    owner.core.revoke_role(&server.id, &bob_id).unwrap();
    bob.core.sync_now().unwrap();
    let ev = relay_events(&bob);
    assert_eq!(ev.len(), 1);
    assert!(!ev[0].effective && !ev[0].role);
    owner.core.grant_role(&server.id, &bob_id, Role::Admin).unwrap();
    bob.core.sync_now().unwrap();
    assert!(relay_of(&bob).effective);
    assert_eq!(relay_events(&bob).len(), 1);

    // The setting: off wins over the role; the same setting again is no change.
    let r = bob.core.set_member_relay(Off).unwrap();
    assert!(!r.effective && r.role && r.reason.is_none());
    assert_eq!(relay_events(&bob).len(), 1);
    bob.core.set_member_relay(Off).unwrap();
    assert!(relay_events(&bob).is_empty(), "the same setting again");
    bob.core.set_member_relay(Auto).unwrap();
    assert_eq!(relay_events(&bob).len(), 1);

    // Relay-only forces it off, with the reason; off again restores it.
    bob.core.set_relay_only(true).unwrap();
    let r = relay_of(&bob);
    assert_eq!((r.effective, r.reason), (false, Some(MemberRelayReason::RelayOnly)));
    assert_eq!(relay_events(&bob).len(), 1);
    bob.core.set_relay_only(false).unwrap();
    assert!(relay_of(&bob).effective && relay_of(&bob).reason.is_none());
    assert_eq!(relay_events(&bob).len(), 1);

    // Leaving my only server: off under auto.
    bob.core.leave_server(&server.id).unwrap();
    bob.core.sync_now().unwrap();
    assert!(!relay_of(&bob).effective && !relay_of(&bob).role);
    assert_eq!(relay_events(&bob).len(), 1);
}

/// Member relays, slice 3a: the shell's metered flag (`setMetered`) forces
/// relaying off with reason `metered`, one event each way; clearing it
/// restores the value. Relay-only, earlier in the order, wins the reason.
#[test]
fn member_relay_is_off_on_a_metered_network() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    assert!(relay_of(&owner).effective);
    owner.events.take();

    owner.core.set_metered(true).unwrap();
    let ev = relay_events(&owner);
    assert_eq!(ev.len(), 1);
    assert_eq!((ev[0].effective, ev[0].reason), (false, Some(MemberRelayReason::Metered)));
    owner.core.set_metered(true).unwrap();
    assert!(relay_events(&owner).is_empty(), "the same flag again");

    // Relay-only comes first in the order; metered shows again after it.
    owner.core.set_relay_only(true).unwrap();
    assert_eq!(relay_of(&owner).reason, Some(MemberRelayReason::RelayOnly));
    owner.core.set_relay_only(false).unwrap();
    assert_eq!(relay_of(&owner).reason, Some(MemberRelayReason::Metered));
    owner.events.take();

    owner.core.set_metered(false).unwrap();
    let ev = relay_events(&owner);
    assert_eq!(ev.len(), 1);
    assert!(ev[0].effective && ev[0].reason.is_none());

    // Over the wire, as the shell sends it; anything else is bad-request.
    let wire = |args: &str| -> serde_json::Value {
        let request = format!(r#"{{"cmd":"setMetered","args":{args}}}"#);
        serde_json::from_str(&owner.core.handle(&request)).unwrap()
    };
    let reply = wire(r#"{"metered":true}"#);
    assert_eq!(reply["ok"], serde_json::Value::Null, "{reply}");
    assert_eq!(relay_of(&owner).reason, Some(MemberRelayReason::Metered));
    for bad in [r#"{"metered":"yes"}"#, r#"{}"#, r#"{"metered":true,"x":1}"#] {
        assert_eq!(wire(bad)["error"]["code"], "bad-request", "{bad}");
    }
}

/// RR2 (relay in the app, SL): on battery, member relaying is off with
/// reason `on-battery`. It fails closed: a core counts as on battery from
/// start until the shell's first `setOnBattery`, and clearing it restores
/// the value with one event. Metered, earlier in the order, wins.
#[test]
fn member_relay_is_off_on_battery_until_the_shell_says_otherwise() {
    let world = World::new();
    let owner = world.peer();
    sign_up(&owner, "Owner");
    owner.core.set_metered(false).unwrap();
    owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    let r = relay_of(&owner);
    assert_eq!((r.effective, r.reason), (false, Some(MemberRelayReason::OnBattery)), "not until the shell says");
    owner.events.take();
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    let ev = relay_events(&owner);
    assert_eq!(ev.len(), 1);
    assert!(ev[0].effective && ev[0].reason.is_none());
    owner.core.set_on_battery(true).unwrap();
    assert_eq!(relay_of(&owner).reason, Some(MemberRelayReason::OnBattery));
    owner.core.set_metered(true).unwrap();
    assert_eq!(relay_of(&owner).reason, Some(MemberRelayReason::Metered));
    owner.core.set_metered(false).unwrap();

    let wire = |args: &str| -> serde_json::Value {
        let request = format!(r#"{{"cmd":"setOnBattery","args":{args}}}"#);
        serde_json::from_str(&owner.core.handle(&request)).unwrap()
    };
    let reply = wire(r#"{"onBattery":false}"#);
    assert_eq!(reply["ok"], serde_json::Value::Null, "{reply}");
    assert!(relay_of(&owner).effective);
    for bad in [r#"{"onBattery":"no"}"#, r#"{}"#, r#"{"on_battery":false}"#, r#"{"onBattery":false,"x":1}"#] {
        assert_eq!(wire(bad)["error"]["code"], "bad-request", "{bad}");
    }
}

/// Member relays: a minor (no trusted adult birth date) stays off even with
/// "on", and even as an owner.
#[test]
fn member_relay_is_off_for_a_minor() {
    let world = World::new();
    let kid = world.peer();
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "2015-05-01".into() };
    let created = kid.core.create_identity(input).unwrap();
    assert!(answer(&kid, &created.words, &[]).1.unwrap().ok);
    kid.core.create_server("Mine", AgeRestriction::None).unwrap();
    let r = kid.core.set_member_relay(MemberRelaySetting::On).unwrap();
    assert_eq!((r.effective, r.role, r.reason), (false, true, Some(MemberRelayReason::Minor)));
}

/// Member relays: the daily cap is 2,048 MB by default and 256..=51,200
/// MB, else `bad-request`; it, the setting and the disclosure survive a
/// restart.
#[test]
fn member_relay_cap_and_setting_survive_a_restart() {
    let dir = std::env::temp_dir().join(format!("mvs-api-relay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.sqlite");
    let _ = std::fs::remove_file(&db);
    let secrets = Arc::new(MemoryStore::new());
    let world = World::new();
    {
        let peer = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
        sign_up(&peer, "Kept");
        peer.core.set_on_battery(false).unwrap();
        peer.core.set_metered(false).unwrap();
        assert_eq!(relay_of(&peer).daily_cap_mb, 2_048);
        for bad in [0, 255, 51_201] {
            assert_eq!(peer.core.set_member_relay_cap(bad).unwrap_err().code, ErrorCode::BadRequest, "{bad}");
        }
        assert_eq!(peer.core.set_member_relay_cap(256).unwrap().daily_cap_mb, 256);
        peer.events.take();
        assert_eq!(peer.core.set_member_relay_cap(51_200).unwrap().daily_cap_mb, 51_200);
        assert_eq!(relay_events(&peer).len(), 1, "a new cap is announced");
        // An explicit "on" waits for the disclosure too (PO on #387).
        assert!(!peer.core.set_member_relay(MemberRelaySetting::On).unwrap().effective);
        peer.core.mark_member_relay_disclosure_seen().unwrap();
        assert!(relay_of(&peer).effective);
    }
    let peer = world.peer_with(secrets, Some(db), Arc::new(PendingGroupKeys));
    let r = relay_of(&peer);
    assert_eq!((r.setting, r.daily_cap_mb, r.disclosure_seen), (MemberRelaySetting::On, 51_200, true));
    // RR2 (SL on #640): metered and on battery again at every start, until
    // the shell says; metered comes first in the order.
    assert_eq!((r.effective, r.reason), (false, Some(MemberRelayReason::Metered)), "the metered flag survived a restart");
    peer.core.set_metered(false).unwrap();
    assert_eq!(relay_of(&peer).reason, Some(MemberRelayReason::OnBattery), "the battery flag survived a restart");
    peer.core.set_on_battery(false).unwrap();
    assert!(relay_of(&peer).effective, "on, for an adult with no server");
    drop(peer);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The `deviceLink.state` payloads since the last take.
fn link_states(peer: &Peer) -> Vec<DeviceLinkState> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::DeviceLinkState(s) => Some(s),
            _ => None,
        })
        .collect()
}

/// Device link (`device-link-slice.md`): the new device starts a link, the
/// signed-in one reaches it by the typed code, both show the same digits,
/// the approval sends the account sealed, and the new device is the same
/// identity, with the birth date still trusted, the profile, and my
/// servers back. The approving device shows "a new device was added".
#[test]
fn a_device_link_by_code_brings_the_account_over() {
    let world = World::new();
    let old = world.peer();
    let me = sign_up(&old, "Moran");
    old.core
        .update_profile(ProfileInput { display_name: "Moran".into(), bio: None, avatar_data_url: None, avatar_small: None, color: Some("#3b82f6".into()) })
        .unwrap();
    let server = old.core.create_server("Mine", AgeRestriction::None).unwrap();
    old.core.sync_now().unwrap(); // the server backup goes out

    let new = world.peer();
    let link = new.core.start_device_link().unwrap();
    assert!(link.qr.starts_with("mvs-link:1:") && link.qr.len() <= 1024 && link.qr.is_ascii());
    assert!(link.code.len() == 10 && link.code.bytes().all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b)));
    assert_eq!(link_states(&new)[0].state, DeviceLinkPhase::Waiting);

    let approval = old.core.begin_device_approval(&link.code.to_lowercase()).unwrap();
    new.core.sync_now().unwrap();
    let states = link_states(&new);
    assert_eq!(states.len(), 1);
    assert_eq!((states[0].state, states[0].sas.as_deref()), (DeviceLinkPhase::Confirm, Some(approval.sas.as_str())));

    // The new device shows the same digits; its user confirms the match.
    new.core.confirm_device_link(true).unwrap();
    old.events.take();
    old.core.confirm_device_approval(true).unwrap();
    assert!(old.events.take().iter().any(|e| matches!(e, Event::DeviceAdded { .. })));
    new.events.take();
    new.core.sync_now().unwrap();
    let events = new.events.take();
    let done = events.iter().position(|e| matches!(e, Event::DeviceLinkState(s) if s.state == DeviceLinkPhase::Done));
    let changed = events.iter().position(|e| matches!(e, Event::IdentityChanged(_)));
    assert!(done.is_some() && changed > done, "done, then identity.changed: {:?}", names(&events));

    let mine = new.core.get_identity().unwrap().unwrap();
    assert_eq!(mine.id, me.id);
    assert_eq!((mine.display_name.as_str(), mine.color.as_deref()), ("Moran", Some("#3b82f6")));
    assert_eq!((mine.birth_date.as_str(), mine.country.as_str()), ("1990-05-01", "IL"));
    assert!(mine.pending_birth_date.is_none(), "trusted: no 30-day wait");
    new.core.sync_now().unwrap();
    assert!(new.core.list_servers().unwrap().iter().any(|s| s.id == server.id), "my servers came back");

    // One use: the link is gone.
    assert_eq!(old.core.begin_device_approval(&link.code).unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(old.core.confirm_device_approval(true).unwrap_err().code, ErrorCode::BadRequest);
}

/// Device link: the QR path; a QR whose key isn't the link's, a second
/// approving device, 3 attempts, a refusal, expiry and cancel; and the
/// event leaves absent fields out.
#[test]
fn a_device_link_holds_its_rules() {
    let world = World::new();
    let old = world.peer();
    sign_up(&old, "Old");
    let other = world.peer();
    sign_up(&other, "Other");
    let new = world.peer();

    // Absent fields are left out, never null (dev-ui #391).
    let link = new.core.start_device_link().unwrap();
    let waiting = serde_json::to_string(&Event::DeviceLinkState(link_states(&new).remove(0))).unwrap();
    assert!(!waiting.contains("null") && !waiting.contains("sas") && !waiting.contains("reason"), "{waiting}");

    // Not a QR, not a code: bad-request. Signed out: can't approve.
    assert_eq!(old.core.begin_device_approval("hello").unwrap_err().code, ErrorCode::BadRequest);
    assert_eq!(new.core.begin_device_approval(&link.code).unwrap_err().code, ErrorCode::NotAllowed);

    // A QR whose key isn't the one answering (a swapped QR): not-found. Its
    // Hello took the link's one session, so that link is spent.
    assert_eq!(old.core.begin_device_approval(&new_key_qr(&link.qr)).unwrap_err().code, ErrorCode::NotFound);

    // A new link (it replaces the last). The real QR: digits. A second
    // approving device is refused (one session).
    let link = new.core.start_device_link().unwrap();
    let first = old.core.begin_device_approval(&link.qr).unwrap();
    assert_eq!(other.core.begin_device_approval(&link.code).unwrap_err().code, ErrorCode::LockedOut);
    // The same device again (a retry): the same session, the same digits.
    assert_eq!(old.core.begin_device_approval(&link.qr).unwrap().sas, first.sas);
    // Refused: nothing is sent; the third attempt is the last.
    old.core.confirm_device_approval(false).unwrap();
    assert_eq!(old.core.confirm_device_approval(true).unwrap_err().code, ErrorCode::BadRequest);
    old.core.begin_device_approval(&link.qr).unwrap();
    old.core.confirm_device_approval(false).unwrap();
    assert_eq!(old.core.begin_device_approval(&link.qr).unwrap_err().code, ErrorCode::RateLimited);
    new.core.sync_now().unwrap();
    assert!(new.core.get_identity().unwrap().is_none(), "nothing was sent");

    // Expiry: 5 minutes on, the new device's link ends.
    link_states(&new);
    advance(&world, 5 * 60_000);
    new.core.sync_now().unwrap();
    let states = link_states(&new);
    assert_eq!((states[0].state, states[0].reason), (DeviceLinkPhase::Expired, Some(DeviceLinkReason::Timeout)));

    // Cancel: failed, cancelled; the code then finds nothing.
    let again = new.core.start_device_link().unwrap();
    link_states(&new);
    new.core.cancel_device_link().unwrap();
    let states = link_states(&new);
    assert_eq!((states[0].state, states[0].reason), (DeviceLinkPhase::Failed, Some(DeviceLinkReason::Cancelled)));
    assert_eq!(other.core.begin_device_approval(&again.code).unwrap_err().code, ErrorCode::NotFound);

    // Signed in, a device can't start a link.
    assert_eq!(old.core.start_device_link().unwrap_err().code, ErrorCode::NotAllowed);
}

/// The same QR with another 32-byte key in front (as a swapped QR would be).
fn new_key_qr(qr: &str) -> String {
    let data = qr.strip_prefix("mvs-link:1:").unwrap();
    let mut bytes = bs58::decode(data).into_vec().unwrap();
    bytes[0] ^= 1;
    format!("mvs-link:1:{}", bs58::encode(bytes).into_string())
}

/// Security Lead on #394: a DHT server saw the rendezvous and races the
/// first Hello with its own account. The new device applies nothing until
/// its user confirms the digits; mine is then locked out (`locked-out`), and
/// "they don't match" ends the link with nothing applied. With the right
/// device, the account that arrived before the confirm is applied on it.
#[test]
fn a_racing_device_cant_sign_the_new_device_in() {
    let world = World::new();
    let mine = world.peer();
    let me = sign_up(&mine, "Me");
    let mallory = world.peer();
    sign_up(&mallory, "Mallory");
    let new = world.peer();

    let link = new.core.start_device_link().unwrap();
    // Before any Hello there are no digits to confirm.
    assert_eq!(new.core.confirm_device_link(true).unwrap_err().code, ErrorCode::BadRequest);
    // Mallory gets there first and sends her account at once.
    let theirs = mallory.core.begin_device_approval(&link.code).unwrap();
    assert_eq!(mine.core.begin_device_approval(&link.code).unwrap_err().code, ErrorCode::LockedOut);
    mallory.core.confirm_device_approval(true).unwrap();
    link_states(&new);
    new.core.sync_now().unwrap();
    let states = link_states(&new);
    assert_eq!((states[0].state, states[0].sas.as_deref()), (DeviceLinkPhase::Confirm, Some(theirs.sas.as_str())));
    assert!(states.iter().all(|s| s.state != DeviceLinkPhase::Done));
    new.core.sync_now().unwrap();
    assert!(new.core.get_identity().unwrap().is_none(), "nothing applied before the confirm");
    // My digits aren't hers: "they don't match".
    new.core.confirm_device_link(false).unwrap();
    let states = link_states(&new);
    assert_eq!((states[0].state, states[0].reason), (DeviceLinkPhase::Failed, Some(DeviceLinkReason::Refused)));
    new.core.sync_now().unwrap();
    assert!(new.core.get_identity().unwrap().is_none(), "her account was wiped, never applied");
    assert_eq!(new.core.confirm_device_link(true).unwrap_err().code, ErrorCode::NotFound);

    // Start again with my device; this time the account arrives first and
    // the confirm applies it.
    let link = new.core.start_device_link().unwrap();
    let approval = mine.core.begin_device_approval(&link.qr).unwrap();
    mine.core.confirm_device_approval(true).unwrap();
    new.core.sync_now().unwrap();
    assert!(new.core.get_identity().unwrap().is_none(), "held until the confirm");
    let states = link_states(&new);
    assert!(states.iter().any(|s| s.sas.as_deref() == Some(approval.sas.as_str())));
    new.core.confirm_device_link(true).unwrap();
    assert!(link_states(&new).iter().any(|s| s.state == DeviceLinkPhase::Done));
    assert_eq!(new.core.get_identity().unwrap().unwrap().id, me.id);
}

/// Member relays, slice 2: the network is told `effective` and the daily
/// cap at start and on every change, and only then.
#[test]
fn the_network_follows_the_member_relay_setting() {
    let world = World::new();
    let net = RelayOnlyNet::new(&world.network);
    let owner = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    sign_up(&owner, "Owner");
    owner.core.set_on_battery(false).unwrap();
    owner.core.set_metered(false).unwrap();
    let relays = || net.relays.lock().unwrap().clone();
    assert_eq!(relays(), [(false, 2_048, false)], "told at start");
    owner.core.create_server("Relay", AgeRestriction::None).unwrap();
    owner.core.mark_member_relay_disclosure_seen().unwrap();
    assert_eq!(relays().last(), Some(&(true, 2_048, true)));
    owner.core.set_member_relay_cap(512).unwrap();
    assert_eq!(relays().last(), Some(&(true, 512, true)));
    let told = relays().len();
    owner.core.sync_now().unwrap();
    assert_eq!(relays().len(), told, "nothing changed, nothing told");
    // Slice 3a: a metered network stops serving at once; unmetered resumes it.
    owner.core.set_metered(true).unwrap();
    assert_eq!(relays().last(), Some(&(false, 512, true)), "metered: serving stops");
    owner.core.set_metered(false).unwrap();
    assert_eq!(relays().last(), Some(&(true, 512, true)), "unmetered: serving resumes");
    owner.core.set_relay_only(true).unwrap();
    assert_eq!(relays().last(), Some(&(false, 512, true)));
}

/// dev-ui #408: "a new device was added" is kept until `ackDeviceNotice`,
/// and announced again after each start (the first sync round) until then.
#[test]
fn a_device_added_notice_stays_until_acknowledged() {
    let dir = std::env::temp_dir().join(format!("mvs-api-notice-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("core.sqlite");
    let _ = std::fs::remove_file(&db);
    let secrets = Arc::new(MemoryStore::new());
    let world = World::new();
    let added = |events: Vec<Event>| -> Vec<u64> {
        events.into_iter().filter_map(|e| match e { Event::DeviceAdded { at, .. } => Some(at), _ => None }).collect()
    };
    let at = {
        let old = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
        sign_up(&old, "Old");
        old.core.sync_now().unwrap();
        let new = world.peer();
        let link = new.core.start_device_link().unwrap();
        old.core.begin_device_approval(&link.code).unwrap();
        new.core.sync_now().unwrap();
        new.core.confirm_device_link(true).unwrap();
        old.events.take();
        old.core.confirm_device_approval(true).unwrap();
        let events = old.events.take();
        let json = serde_json::to_string(&events).unwrap();
        assert!(!json.contains("label"), "an unknown label is left out: {json}");
        added(events)[0]
    };
    // Restarted: announced again at the first sync round, once.
    let old = world.peer_with(secrets.clone(), Some(db.clone()), Arc::new(PendingGroupKeys));
    old.core.sync_now().unwrap();
    old.core.sync_now().unwrap();
    assert_eq!(added(old.events.take()), [at]);
    old.core.ack_device_notice(at).unwrap();
    drop(old);
    // Acknowledged: never again.
    let old = world.peer_with(secrets, Some(db), Arc::new(PendingGroupKeys));
    old.core.sync_now().unwrap();
    assert!(added(old.events.take()).is_empty());
    drop(old);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// QA on c12bf75: a refused link leaves nothing behind. The next good link
/// on the same new device saves the account.
#[test]
fn a_refused_link_then_a_good_one_signs_in() {
    let world = World::new();
    let old = world.peer();
    let me = sign_up(&old, "Me");
    let new = world.peer();

    let link = new.core.start_device_link().unwrap();
    old.core.begin_device_approval(&link.code).unwrap();
    new.core.sync_now().unwrap();
    new.core.confirm_device_link(false).unwrap();
    assert_eq!(old.core.confirm_device_approval(true).unwrap_err().code, ErrorCode::NotFound, "the link is closed");

    let link = new.core.start_device_link().unwrap();
    let approval = old.core.begin_device_approval(&link.code).unwrap();
    new.core.sync_now().unwrap();
    assert!(link_states(&new).iter().any(|s| s.sas.as_deref() == Some(approval.sas.as_str())));
    new.core.confirm_device_link(true).unwrap();
    old.core.confirm_device_approval(true).unwrap();
    new.core.sync_now().unwrap();
    assert!(link_states(&new).iter().any(|s| s.state == DeviceLinkPhase::Done));
    assert_eq!(new.core.get_identity().unwrap().unwrap().id, me.id);
}

/// A keychain that reads (empty) but can't store, like a headless
/// gnome-keyring with no login collection.
struct NoWriteKeyring;

impl identity::SecretStore for NoWriteKeyring {
    fn load(&self, _: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, identity::StoreError> {
        Ok(None)
    }

    fn save(&self, _: &str, _: &[u8]) -> Result<(), identity::StoreError> {
        Err(identity::StoreError("no collection to store in".into()))
    }

    fn delete(&self, _: &str) -> Result<(), identity::StoreError> {
        Ok(())
    }
}

/// QA on c12bf75: when the account arrives but this computer's keychain
/// can't store it, `failed` says so (`keyring`), not nothing.
#[test]
fn a_link_that_cant_be_stored_says_keyring() {
    let world = World::new();
    let old = world.peer();
    sign_up(&old, "Me");
    let events = Arc::new(CollectingSink::new());
    let new = Core::open(
        Config { db_path: None, app_version: "test".into() },
        Ports {
            secrets: Arc::new(NoWriteKeyring),
            network: world.network.clone(),
            events: events.clone(),
            clock: world.clock.clone(),
            cipher: Arc::new(PendingGroupKeys),
        },
    )
    .unwrap();
    let link = new.start_device_link().unwrap();
    old.core.begin_device_approval(&link.code).unwrap();
    new.sync_now().unwrap();
    new.confirm_device_link(true).unwrap();
    old.core.confirm_device_approval(true).unwrap();
    new.sync_now().unwrap();
    let last = events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::DeviceLinkState(s) => Some(s),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert_eq!((last.state, last.reason), (DeviceLinkPhase::Failed, Some(DeviceLinkReason::Keyring)));
    assert!(new.get_identity().unwrap().is_none());
}

/// G-91 phase B: a network where `online` is who presence reports, for
/// every server; everything else is the shared loopback world.
struct OnlineNet {
    world: Arc<LoopbackNetwork>,
    online: std::sync::Mutex<BTreeSet<PublicKey>>,
}

impl Network for OnlineNet {
    fn publish(&self, record: &records::Record) {
        self.world.publish(record);
    }
    fn fetch(&self, server: ServerId) -> Vec<records::Record> {
        self.world.fetch(server)
    }
    fn fetch_invite(&self, handle: [u8; 32]) -> Vec<Vec<u8>> {
        self.world.fetch_invite(handle)
    }
    fn online(&self, _: ServerId) -> Option<BTreeSet<PublicKey>> {
        Some(self.online.lock().unwrap().clone())
    }
    fn put_backup(&self, tag: [u8; 32], blob: &[u8]) {
        self.world.put_backup(tag, blob);
    }
    fn put_backup_to(&self, tag: [u8; 32], blob: &[u8], members: &[PublicKey]) {
        self.world.put_backup_to(tag, blob, members);
    }
    fn fetch_backup(&self, tag: [u8; 32]) -> Vec<Vec<u8>> {
        self.world.fetch_backup(tag)
    }
}

fn key_of(peer: &Peer) -> PublicKey {
    let id = peer.core.get_identity().unwrap().unwrap().id;
    PublicKey::from_bytes(hex::decode(id).unwrap().try_into().unwrap())
}

/// Four servers, each with its own owner and one more member, and me in
/// all four. Presence shows only the second members, so they're the
/// candidates: one per owner group.
struct BuddyWorld {
    world: World,
    me: Peer,
    net: Arc<OnlineNet>,
    words: Vec<String>,
    owners: Vec<Peer>,
    seconds: Vec<Peer>,
    servers: Vec<ServerSummary>,
}

fn buddy_world() -> BuddyWorld {
    let world = World::new();
    let net = Arc::new(OnlineNet { world: world.network.clone(), online: Default::default() });
    let me = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    let created = me.core.create_identity(adult()).unwrap();
    assert!(answer(&me, &created.words, &[]).1.unwrap().ok);
    let (mut owners, mut seconds, mut servers) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..4 {
        let owner = world.peer();
        sign_up(&owner, &format!("Owner {i}"));
        let second = world.peer();
        sign_up(&second, &format!("Second {i}"));
        let server = owner.core.create_server(&format!("S{i}"), AgeRestriction::None).unwrap();
        me.core.join_server(&server.invite_link).unwrap();
        second.core.join_server(&server.invite_link).unwrap();
        owners.push(owner);
        seconds.push(second);
        servers.push(server);
        advance(&world, 1_000); // so I joined S0 first, then S1, …
    }
    *net.online.lock().unwrap() = seconds.iter().map(key_of).collect();
    BuddyWorld { world, me, net, words: created.words, owners, seconds, servers }
}

impl BuddyWorld {
    fn tag(&self) -> [u8; 32] {
        identity::RecoveryPhrase::parse(&self.words.join(" ")).unwrap().identity().backup_keys().tag()
    }

    /// Rounds until the buddy check after the next one has run.
    fn settle(&self) {
        self.me.core.sync_now().unwrap();
        advance(&self.world, api::BUDDY_CHECK_MS);
        self.me.core.sync_now().unwrap();
        self.me.core.sync_now().unwrap();
    }

    fn holding(&self) -> Vec<usize> {
        let tag = self.tag();
        (0..self.seconds.len())
            .filter(|i| self.net.world.held_by(&key_of(&self.seconds[*i])).contains(&tag))
            .collect()
    }
}

/// G-91 phase B (Tech Lead's tests): three buddies, one per owner group,
/// hold my backup; with the relay mailbox wiped, a restore on a clean
/// computer still brings every server back from them.
#[test]
fn buddies_hold_my_backup_and_a_restore_works_with_the_mailbox_wiped() {
    let b = buddy_world();
    b.settle();
    assert_eq!(b.holding(), [0, 1, 2], "the first three owner groups I joined");
    for owner in &b.owners {
        assert!(b.net.world.held_by(&key_of(owner)).is_empty(), "never seen: not picked");
    }

    b.world.network.wipe_mailbox();
    let laptop = b.world.peer();
    laptop.core.restore_identity(b.words.clone()).unwrap();
    let mut back: Vec<String> = laptop.core.list_servers().unwrap().into_iter().map(|s| s.id).collect();
    back.sort();
    let mut mine: Vec<String> = b.servers.iter().map(|s| s.id.clone()).collect();
    mine.sort();
    assert_eq!(back, mine, "every server back from the buddies alone");
}

/// G-91 phase B: a buddy kicked from the server it was picked through is
/// replaced at the next check (no daily wait), and the new buddy gets the
/// current backup.
#[test]
fn a_kicked_buddy_is_replaced() {
    let b = buddy_world();
    b.settle();
    assert_eq!(b.holding(), [0, 1, 2]);
    let kicked = key_of(&b.seconds[0]);
    b.owners[0].core.kick_member(&b.servers[0].id, &hex::encode(kicked.as_bytes())).unwrap();
    b.owners[0].core.sync_now().unwrap();
    b.settle();
    // The kicked one still has its old copy (sealed, harmless); the fourth
    // group's member now holds the current one too.
    assert_eq!(b.holding(), [0, 1, 2, 3]);
    let fresh = b.net.world.fetch_backup(b.tag());
    assert!(fresh.len() >= 4, "mailbox plus the buddies");
}

/// G-91 phase B: unchanged buddies aren't re-picked on later checks, and
/// nothing is written to them without a change.
#[test]
fn settled_buddies_stay() {
    let b = buddy_world();
    b.settle();
    let before = b.holding();
    for _ in 0..6 {
        b.settle();
    }
    assert_eq!(b.holding(), before);
}

/// G-91 (Security Lead on #457): an answer that can't be judged (peers
/// sent the log without its genesis) keeps the server waiting; the next
/// full answer brings it back. One bad round never loses a server.
#[test]
fn a_partial_answer_keeps_a_restored_server_waiting() {
    let world = World::new();
    let words = backed_up_owner(&world);
    let net = FarServers::new(&world);
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    net.partial.store(true, std::sync::atomic::Ordering::SeqCst);
    let laptop = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    laptop.core.restore_identity(words).unwrap();
    assert!(laptop.core.list_servers().unwrap().is_empty());
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Waiting, 1, 1));
    for _ in 0..30 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Waiting, 1, 1), "still waiting");
    net.partial.store(false, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..16 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Done, 1, 0));
}

/// G-91 (Security Lead on #457): the app lock drops the server secrets a
/// waiting restore holds and pauses it; after unlock the backup is fetched
/// again and the server still comes back.
#[test]
fn a_waiting_restore_pauses_while_locked_and_resumes_after() {
    let world = World::new();
    let words = backed_up_owner(&world);
    let net = FarServers::new(&world);
    let laptop = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    laptop.core.restore_identity(words).unwrap();
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Waiting, 1, 1));
    let load = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);

    laptop.core.lock_keys();
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    let tries = load(&net.server_fetches);
    for _ in 0..30 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert!(laptop.core.list_servers().unwrap().is_empty(), "nothing while locked");
    assert_eq!(load(&net.server_fetches), tries, "no tries while locked");

    let fetches = load(&net.fetches);
    laptop.core.unlock_keys();
    laptop.core.sync_now().unwrap();
    assert!(load(&net.fetches) > fetches, "the backup is fetched again after unlock");
    assert_eq!(laptop.core.list_servers().unwrap().len(), 1);
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Done, 1, 0));
}

/// G-91 (Security Lead on #457): a log that has the genesis but lacks my
/// join makes the join look refused ("invalid"), yet proves nothing: the
/// server keeps waiting, and comes back once a full log arrives. Only an
/// accepted kick or leave of me (or a close) drops it.
#[test]
fn a_log_missing_my_join_keeps_a_restored_server_waiting() {
    let world = World::new();
    let me = world.peer();
    let created = me.core.create_identity(adult()).unwrap();
    assert!(answer(&me, &created.words, &[]).1.unwrap().ok);
    let bob = world.peer();
    sign_up(&bob, "Bob");
    let server = bob.core.create_server("Bob's", AgeRestriction::None).unwrap();
    me.core.join_server(&server.invite_link).unwrap();
    me.core.sync_now().unwrap();
    let my_key = peer_key(&me);

    let net = FarServers::new(&world);
    net.reachable.store(true, std::sync::atomic::Ordering::SeqCst);
    *net.hide_joins_of.lock().unwrap() = Some(my_key);
    let laptop = world.peer_on(net.clone(), Arc::new(MemoryStore::new()), None, Arc::new(PendingGroupKeys));
    laptop.core.restore_identity(created.words).unwrap();
    for _ in 0..30 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    assert!(laptop.core.list_servers().unwrap().is_empty());
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Waiting, 1, 1), "not dropped");

    *net.hide_joins_of.lock().unwrap() = None;
    for _ in 0..16 {
        advance(&world, 2_000);
        laptop.core.sync_now().unwrap();
    }
    let back: Vec<String> = laptop.core.list_servers().unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(back, [server.id]);
    assert_eq!(laptop.core.get_server_restore(), restore(ServerRestoreState::Done, 1, 0));
}

fn peer_key(peer: &Peer) -> PublicKey {
    let id = peer.core.get_identity().unwrap().unwrap().id;
    PublicKey::from_bytes(hex::decode(id).unwrap().try_into().unwrap())
}

/// dev-identity on #517: a joiner after an earlier join's wait ran out gets
/// a wait of its own, so its first messages aren't sealed under a key it
/// never gets.
#[test]
fn a_later_joiner_gets_its_own_join_key_wait() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Later");
    let a = joiner(&world, &server, "A");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();

    // B joins with the owner away; A's wait for it runs out.
    let _b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    a.core.send_message(&channel, "for B", None).unwrap();
    advance(&world, 2 * JOIN_KEY_WAIT.as_millis() as u64);
    a.core.sync_now().unwrap();
    let sent = a.core.send_message(&channel, "B's wait is over", None).unwrap();
    assert_ne!(sent.send_state, Some(SendState::Pending), "{sent:?}");

    // C joins later: a new wait, so A holds again.
    let _c = joiner(&world, &server, "C");
    a.core.sync_now().unwrap();
    let held = a.core.send_message(&channel, "for C", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending), "{held:?}");
}

/// dev-identity on #517: messages held for a key and dropped at the app
/// lock turn `failed` with no text (`message.updated`), never left pending.
#[test]
fn held_messages_dropped_at_lock_turn_failed() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Lock");
    let a = joiner(&world, &server, "A");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();
    let _b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    let held = a.core.send_message(&channel, "secret", None).unwrap();
    assert_eq!(held.send_state, Some(SendState::Pending));
    a.events.take();
    a.core.lock_keys();
    let updated: Vec<Message> = a
        .events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::MessageUpdated(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(updated.len(), 1, "{updated:?}");
    assert_eq!(updated[0].id, held.id);
    assert_eq!(updated[0].send_state, Some(SendState::Failed));
    assert_eq!(updated[0].body, "");
    a.core.unlock_keys();
}

/// TODO #21, the PO's placeholders: a message sent after my join that this
/// device can't open keeps its place (author, time, no text). One from
/// before my join stays hidden. Neither counts as unread, and react,
/// edit and delete on a placeholder get `bad-request`.
#[test]
fn a_message_the_joiner_cant_open_is_a_placeholder_in_place() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Placeholder");
    owner.core.send_message(&channel, "before B joined", None).unwrap();
    // Over LM-2's 60 s slack: never re-sealed for a joiner.
    advance(&world, 61_000);
    let a = joiner(&world, &server, "A");
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    a.core.sync_now().unwrap();

    // B joins and A sees it, but the owner (the only re-keyer) stays away
    // past any wait for the join re-key: A's message goes out under the
    // key B never gets.
    let b = joiner(&world, &server, "B");
    a.core.sync_now().unwrap();
    a.core.send_message(&channel, "B can't open this", None).unwrap();
    advance(&world, 60_000);
    a.core.sync_now().unwrap();
    // Then the owner re-keys for B and writes under the new key.
    owner.core.sync_now().unwrap();
    owner.core.send_message(&channel, "after the re-key", None).unwrap();
    b.core.sync_now().unwrap();

    let got = b.core.get_messages(&channel, 0, 9).unwrap().messages;
    let a_id = peer_key(&a);
    // The message from before B joined is hidden, not a placeholder.
    assert_eq!(got.len(), 2, "{got:?}");
    let held = &got[0];
    assert_eq!(held.unreadable, Some(Unreadable::NoKey), "{got:?}");
    assert_eq!(held.body, "");
    assert_eq!(held.author_id, hex::encode(a_id.as_bytes()));
    assert_eq!(held.reactions, None);
    assert_eq!(got[1].body, "after the re-key");
    assert_eq!(got[1].unreadable, None);
    assert_eq!(b.core.get_message_count(&channel).unwrap(), 2);

    // Not unread: only the owner's readable message is.
    let listed = b.core.list_channels(&server.id).unwrap();
    let ch = listed.iter().find(|c| c.id == channel).unwrap();
    assert_eq!(ch.unread_count, Some(1), "{ch:?}");

    // Nothing to do on a placeholder.
    let code = |r: CoreResult<()>| r.unwrap_err().code;
    assert_eq!(code(b.core.react(&held.id, "👍", true)), ErrorCode::BadRequest);
    assert_eq!(code(b.core.edit_message(&held.id, "x")), ErrorCode::BadRequest);
    assert_eq!(code(b.core.delete_message(&held.id)), ErrorCode::BadRequest);
}

/// TODO #21, the PO: a message that opens only under a rotation authority
/// doesn't accept is a placeholder with no author, text or reactions, and
/// isn't unread.
#[test]
fn an_untrusted_message_is_a_placeholder_without_its_author() {
    let world = World::new();
    let (owner, server, channel) = keyed_server(&world, "Untrusted");
    let spy = Arc::new(Spy::new());
    let reader = world.peer_with(Arc::new(MemoryStore::new()), None, spy.clone());
    sign_up(&reader, "Reader");
    reader.core.join_server(&server.invite_link).unwrap();
    advance(&world, 100);
    owner.core.sync_now().unwrap();
    reader.core.sync_now().unwrap();
    owner.core.send_message(&channel, "hello", None).unwrap();
    reader.core.sync_now().unwrap();
    let got = reader.core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(got.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["hello"]);

    spy.distrust.store(true, std::sync::atomic::Ordering::SeqCst);
    let got = reader.core.get_messages(&channel, 0, 9).unwrap().messages;
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].unreadable, Some(Unreadable::Untrusted));
    assert_eq!(got[0].body, "");
    assert_eq!(got[0].reactions, None);
    let json = serde_json::to_value(&got[0]).unwrap();
    assert!(json.get("authorId").is_none(), "{json}");
    assert_eq!(json["unreadable"], "untrusted");
    let listed = reader.core.list_channels(&server.id).unwrap();
    let ch = listed.iter().find(|c| c.id == channel).unwrap();
    assert_eq!(ch.unread_count, Some(0), "{ch:?}");
}

/// NC-1 (b): the diagnostics file's network block and rounded fields, as
/// testers would attach it to a public issue.
#[test]
fn diagnostics_carry_only_counts_and_rounded_fields() {
    let world = World::new();
    let peer = world.peer();
    let me = sign_up(&peer, "Tester");
    let report = peer.core.export_diagnostics().unwrap();
    let v: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(v["exportedAtMs"].as_u64().unwrap() % 60_000, 0, "to the minute");
    assert_eq!(v["storageBytes"].as_u64().unwrap() % (1024 * 1024), 0, "to the MiB");
    assert_eq!(v["network"]["reachability"], "unknown", "nothing reported yet");
    for purpose in api::netdiag::PURPOSES {
        assert_eq!(v["network"]["connections"][purpose], serde_json::json!({ "total": "0" }), "a bucket, no counts");
    }
    assert!(!report.contains(&me.id) && !report.contains(&me.short_code) && !report.contains("Tester"), "{report}");
}
