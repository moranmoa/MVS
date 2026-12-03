//! GAP-27 on the real node (TL B1, SL 2 on #712/#720): the startup reconcile
//! the core sends while the launch gate holds the network is replayed when
//! the node attaches, and a server closed while held is then purged from
//! sync's store.db (a G-77 age purge firing while held, say). No relay is
//! needed: nothing is dialled.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use api::crypto::GroupKeysCipher;
use api::heldnet::HeldNetwork;
use api::syncnet::SyncNetwork;
use api::*;
use identity::MemoryStore;
use records::{Scope, ServerId};

/// A relay address nothing listens on.
const NO_RELAY: &str = "/ip4/127.0.0.1/tcp/9/p2p/12D3KooWBVzkbuxE3TA4LU7zEeMBM87G4Ns1KQoPdAc4MR8R3GTc";

fn adult() -> NewIdentityInput {
    NewIdentityInput { locale: Locale::He, country: "IL".into(), birth_date: "1990-05-01".into() }
}

fn sid(server: &ServerSummary) -> ServerId {
    ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap())
}

/// Records sync's store.db holds for `server`.
fn stored(sync_dir: &Path, server: &ServerSummary) -> i64 {
    let control = sync::log_name(sid(server), Scope::Control);
    let prefix = control.trim_end_matches("control");
    let db = rusqlite::Connection::open(sync_dir.join("store.db")).unwrap();
    db.query_row("SELECT count(*) FROM records WHERE log LIKE ?1", [format!("{prefix}%")], |r| r.get(0)).unwrap()
}

#[test]
fn a_server_closed_while_held_is_purged_once_the_node_attaches() {
    let dir = std::env::temp_dir().join(format!("mvs-held-reconcile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sync_dir = dir.join("sync");
    std::fs::create_dir_all(&sync_dir).unwrap();
    let secrets = Arc::new(MemoryStore::new());
    let open_core = |network: Arc<dyn Network>| {
        Core::open(
            Config { db_path: Some(dir.join("core.db")), app_version: "test".into() },
            Ports {
                secrets: secrets.clone(),
                network,
                events: Arc::new(CollectingSink::new()),
                clock: Arc::new(SystemClock),
                cipher: Arc::new(GroupKeysCipher::locked()),
            },
        )
        .unwrap()
    };
    let start_node =
        || Arc::new(SyncNetwork::start(vec![NO_RELAY.parse().unwrap()], &sync_dir, Arc::new(MemberGate::new())).unwrap());

    // A first run, live: two servers in store.db.
    let net = start_node();
    let core = open_core(net.clone());
    let created = core.create_identity(adult()).unwrap();
    let positions = core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(core.check_recovery_words(answers).unwrap().ok);
    let kept = core.create_server("Kept", AgeRestriction::None).unwrap();
    let gone = core.create_server("Gone", AgeRestriction::None).unwrap();
    assert!(stored(&sync_dir, &kept) > 0 && stored(&sync_dir, &gone) > 0);
    drop(core);
    drop(net);
    std::thread::sleep(Duration::from_secs(1));

    // The next start, held: the core's own reconcile (both servers kept) is
    // kept. Then "Gone" closes the way a local close reaches the network
    // (a G-77 age purge, say): `close_server`, nothing published (a send
    // while held fails in debug builds, #712).
    let held = Arc::new(HeldNetwork::new());
    let core = open_core(held.clone());
    held.close_server(sid(&gone));
    assert!(stored(&sync_dir, &gone) > 0, "nothing reaches store.db while held");

    // The launch check releases: the node starts and attaches.
    let net = start_node();
    assert!(!held.attach(net.clone()));
    let deadline = Instant::now() + Duration::from_secs(20);
    while stored(&sync_dir, &gone) > 0 {
        assert!(Instant::now() < deadline, "the server closed while held was never purged");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(stored(&sync_dir, &kept) > 0, "a kept server was purged");
    drop(core);
    drop(net);
    let _ = std::fs::remove_dir_all(&dir);
}
