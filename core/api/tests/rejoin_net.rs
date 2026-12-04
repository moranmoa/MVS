#![cfg(feature = "test-hooks")]
//! G-53r (QA's G-53 on 0.7.0, TL/SL acceptance), over two real `SyncNetwork`
//! nodes and the real group cipher (so a kick rotates the server's secret,
//! T17): a member the owner kicked and then let back (`undoKick`) rejoins and
//! never sees `removed` for the undone kick; a kick with no undo still ends
//! the rejoin as `removed` once the owner's log confirms it. No relay: the
//! member's node dials the owner's directly.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::crypto::GroupKeysCipher;
use api::syncnet::SyncNetwork;
use api::*;
use identity::MemoryStore;

/// A relay address nothing listens on: these nodes reach each other directly.
const NO_RELAY: &str = "/ip4/127.0.0.1/tcp/9/p2p/12D3KooWBVzkbuxE3TA4LU7zEeMBM87G4Ns1KQoPdAc4MR8R3GTc";

struct Peer {
    core: Core,
    events: Arc<CollectingSink>,
    _net: Arc<SyncNetwork>,
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mvs-rejoin-net-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn peer(dir: &Path, net: SyncNetwork, name: &str) -> Peer {
    let net = Arc::new(net);
    let events = Arc::new(CollectingSink::new());
    let core = Core::open(
        Config { db_path: Some(dir.join("core.db")), app_version: "test".into() },
        Ports {
            secrets: Arc::new(MemoryStore::new()),
            network: net.clone(),
            events: events.clone(),
            clock: Arc::new(SystemClock),
            cipher: Arc::new(GroupKeysCipher::locked()),
        },
    )
    .unwrap();
    let input = NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() };
    let created = core.create_identity(input).unwrap();
    let positions = core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(core.check_recovery_words(answers).unwrap().ok);
    let profile = ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None };
    core.update_profile(profile).unwrap();
    Peer { core, events, _net: net }
}

/// An owner with a server and a member in it (joined with the first invite).
struct World {
    owner: Peer,
    member: Peer,
    member_id: String,
    server: ServerSummary,
    first_link: String,
    dirs: [PathBuf; 2],
}

impl World {
    fn new(tag: &str) -> World {
        let owner_dir = temp_dir(&format!("{tag}-owner"));
        let owner_net =
            SyncNetwork::start(vec![NO_RELAY.parse().unwrap()], &owner_dir, Arc::new(MemberGate::new())).unwrap();
        let owner_addr = owner_net.test_direct_addr();
        let owner = peer(&owner_dir, owner_net, "Owner");
        let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
        let member_dir = temp_dir(&format!("{tag}-member"));
        let member_net = SyncNetwork::start_with_bootstrap(
            vec![NO_RELAY.parse().unwrap()],
            vec![owner_addr],
            false,
            &member_dir,
            Arc::new(MemberGate::new()),
        )
        .unwrap();
        let member = peer(&member_dir, member_net, "Member");
        let member_id = member.core.get_identity().unwrap().unwrap().id;
        let first_link = server.invite_link.clone();
        let world = World { owner, member, member_id, server, first_link, dirs: [owner_dir, member_dir] };
        assert!(world.rejoin(&world.first_link.clone(), 60), "the first join");
        world
    }

    /// Sync rounds on both sides until `done`, or fails after `secs`.
    fn rounds_until(&self, what: &str, secs: u64, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            self.owner.core.sync_now().unwrap();
            self.member.core.sync_now().unwrap();
            if done() {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn member_in(&self) -> bool {
        self.member.core.list_servers().unwrap().iter().any(|s| s.id == self.server.id)
    }

    /// Kicks the member and waits until it has left on its side. As in QA's
    /// run, the member still writes as the kick lands: its node keeps the
    /// server's log past the close (the GAP-27 flush window), so a rejoin
    /// finds that copy, kick and all.
    fn kick(&self) {
        let channel = self.member.core.list_channels(&self.server.id).unwrap()[0].id.clone();
        self.owner.core.kick_member(&self.server.id, &self.member_id).unwrap();
        let _ = self.member.core.send_message(&channel, "still here", None);
        self.rounds_until("the kick to reach the member", 60, || !self.member_in());
    }

    fn undo_kick(&self) {
        self.owner.core.undo_kick(&self.server.id, &self.member_id).unwrap();
        self.owner.core.sync_now().unwrap();
    }

    /// The member joins with `link`: true once it is in, false on `removed`.
    fn rejoin(&self, link: &str, secs: u64) -> bool {
        self.member.events.take();
        self.member.core.join_server(link).unwrap();
        let removed = |events: Vec<Event>| events.iter().any(|e| matches!(e, Event::JoinStatus(JoinStatus::Removed { .. })));
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            self.owner.core.sync_now().unwrap();
            self.member.core.sync_now().unwrap();
            if self.member_in() {
                assert!(!removed(self.member.events.take()), "joined, but `removed` was said first");
                return true;
            }
            if removed(self.member.events.take()) {
                return false;
            }
            assert!(Instant::now() < deadline, "the rejoin neither joined nor said removed");
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// G-53r-2: the member joins with `link` and gets its final answer
    /// (`joined`, `removed` or `invalid`), syncing both sides meanwhile.
    fn final_status(&self, link: &str, secs: u64) -> JoinStatus {
        self.member.events.take();
        self.member.core.join_server(link).unwrap();
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let last = self.member.events.take().into_iter().rev().find_map(|e| match e {
                Event::JoinStatus(
                    status @ (JoinStatus::Joined { .. } | JoinStatus::Removed { .. } | JoinStatus::Invalid { .. }),
                ) => Some(status),
                _ => None,
            });
            if let Some(status) = last {
                return status;
            }
            assert!(Instant::now() < deadline, "the join gave no final answer");
            self.owner.core.sync_now().unwrap();
            self.member.core.sync_now().unwrap();
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// The owner's current invite (re-issued once a kick rotated the secret).
    fn current_link(&self) -> String {
        self.owner.core.list_servers().unwrap().into_iter().find(|s| s.id == self.server.id).unwrap().invite_link
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for dir in &self.dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// G-53r: let back, the member rejoins with the owner's current invite, from
/// a node that still holds its own copy of the server's log (the kick in it,
/// the undo not): the join asks the owner first. Kicked and not let back,
/// the rejoin ends as `removed`, and the member stays out.
#[test]
fn a_member_let_back_rejoins_and_a_kept_kick_still_says_removed() {
    let world = World::new("current");
    world.kick();
    world.undo_kick();
    assert!(world.rejoin(&world.current_link(), 90), "the current invite after the undo said removed");

    world.kick();
    assert!(!world.rejoin(&world.current_link(), 90), "a kicked member got back in");
    assert!(!world.member_in());

    // SL 5: a `removed` purges nothing a retry needs: let back, the next
    // rejoin pulls the log fresh and joins.
    world.undo_kick();
    assert!(world.rejoin(&world.current_link(), 90), "a rejoin after `removed` didn't recover");
}

/// G-53r-2 (TL decision; SL and PO sign-off) with the member's first invite.
/// The kick rotated the server's secret (T17): for the old one the owner
/// serves the frozen prefix only, which holds the kick and the rotation and
/// never the undo. The rotation names the secret it replaced, so the old
/// invite answers the plain `invalid`, never `removed` and never `joined`,
/// whether the kick was kept or undone. Let back, the member rejoins with
/// the owner's current invite.
#[test]
fn a_member_let_back_rejoins_with_its_old_invite() {
    let world = World::new("old");
    world.kick();
    let kept = world.final_status(&world.first_link, 90);
    assert!(matches!(kept, JoinStatus::Invalid { .. }), "a kept kick, the old invite: {kept:?}");
    assert!(!world.member_in());

    world.undo_kick();
    let undone = world.final_status(&world.first_link, 90);
    assert!(matches!(undone, JoinStatus::Invalid { .. }), "an undone kick, the old invite: {undone:?}");
    assert!(!world.member_in());
    assert!(world.rejoin(&world.current_link(), 90), "the current invite after the undo said removed");
}

/// GAP-29 RA-12 (#748), two real nodes. While the kick stands, the owner's
/// personal invite for the member answers `removed`, like any current
/// invite. After the undo it lets the member back once, and the member reads
/// what's sent from then on (the join re-key). Its first invite is still
/// `invalid` afterwards.
#[test]
fn a_member_let_back_rejoins_through_its_personal_invite() {
    readmit("personal", false);
}

/// RA-7: the returner never reads a message from the kicked window. It
/// fails today: the join re-key seals the channel's current epoch to the
/// returner, and that epoch covers the kicked window (reported to the
/// manager and SL with GAP-29 PR 2; the fix belongs to the key rotation).
#[test]
#[ignore = "RA-7 gap: the join re-key hands the returner the kicked-window epoch"]
fn a_returner_never_reads_the_kicked_window() {
    readmit("kicked-window", true);
}

fn readmit(tag: &str, check_kicked_window: bool) {
    let world = World::new(tag);
    let channel = world.owner.core.list_channels(&world.server.id).unwrap()[0].id.clone();
    world.kick();
    world.owner.core.send_message(&channel, "said while you were out", None).unwrap();
    let personal = world.owner.core.create_personal_invite(&world.server.id, &world.member_id, None).unwrap();
    let kept = world.final_status(&personal.short_link, 90);
    assert!(matches!(kept, JoinStatus::Removed { .. }), "a kept kick, the personal invite: {kept:?}");
    assert!(!world.member_in());

    world.undo_kick();
    assert!(world.rejoin(&personal.short_link, 90), "the personal invite after the undo");
    let uses = || {
        let listed = world.owner.core.list_invites(&world.server.id).unwrap();
        listed.iter().find(|i| i.id == personal.id).unwrap().uses
    };
    world.rounds_until("the owner to count the use", 60, || uses() == 1);

    world.owner.core.send_message(&channel, "welcome back", None).unwrap();
    let bodies = || -> Vec<String> {
        world.member.core.get_messages(&channel, 0, 50).map(|p| p.messages.into_iter().map(|m| m.body).collect()).unwrap_or_default()
    };
    world.rounds_until("the member to read a message sent after its rejoin", 90, || {
        bodies().iter().any(|b| b == "welcome back")
    });
    if check_kicked_window {
        assert!(!bodies().iter().any(|b| b == "said while you were out"), "RA-7: the member read the kicked window");
    }

    // The old link stays dead after all of this (RA-4, RA-10).
    world.member.core.leave_server(&world.server.id).unwrap();
    world.rounds_until("the member to leave", 60, || !world.member_in());
    let old = world.final_status(&world.first_link, 90);
    assert!(matches!(old, JoinStatus::Invalid { .. }), "the first invite after the re-admission: {old:?}");
}
