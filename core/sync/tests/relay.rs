//! Relay behaviour (M2 criteria), against an in-process relay that can be
//! restarted: a peer that comes online catches up as soon as it has a relay
//! reservation, and a node gets a new reservation after the relay restarts.
//! The Docker harness can't restart the shared infra relay, hence this test.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use libp2p::{
    identify, identity, kad, noise, ping, relay, swarm::NetworkBehaviour, swarm::SwarmEvent, tcp, yamux, Multiaddr,
    PeerId, StreamProtocol, SwarmBuilder,
};
use records::{ChannelId, Draft, Kind, RecordId, Scope, ServerId, SigningKey};
use sync::netstats::{NetPath, NetPurpose};
use sync::{
    log_name, AcceptAll, Access, ControlLog, Node, NodeConfig, NodeEvent, ReadGate, Record, ReportError, ServerSecret, TypingError,
    VoiceCall, VoiceError, VoiceFrame, VoicePath,
    MAX_REPORT_BLOB, MAX_TYPING_BLOB, MAX_VOICE_BLOB,
};
use tokio::sync::mpsc;

#[derive(NetworkBehaviour)]
struct RelayBehaviour {
    relay: relay::Behaviour,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    kad: kad::Behaviour<kad::store::MemoryStore>,
}

/// A relay like `infra/relay` (circuits, identify, `/mvs/kad/1.0.0`), on a
/// fixed key and port so a restart looks the same to its clients.
fn start_relay(key: identity::Keypair, port: u16) -> tokio::task::JoinHandle<()> {
    start_relay_counting(key, port, Arc::default(), false)
}

/// Also records the destination of every circuit request (accepted or
/// denied), as the live relay's circuit counters do.
fn start_relay_counting(
    key: identity::Keypair,
    port: u16,
    circuits: Arc<std::sync::Mutex<Vec<(PeerId, bool)>>>,
    circuits_only: bool,
) -> tokio::task::JoinHandle<()> {
    let external = format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap();
    start_relay_external(key, port, circuits, circuits_only, external)
}

/// [`start_relay_counting`], announcing `external` (as infra/relay does
/// from EXTERNAL_ADDRS, e.g. a DNS name).
fn start_relay_external(
    key: identity::Keypair,
    port: u16,
    circuits: Arc<std::sync::Mutex<Vec<(PeerId, bool)>>>,
    circuits_only: bool,
    external: Multiaddr,
) -> tokio::task::JoinHandle<()> {
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(tcp::Config::default(), noise::Config::new, yamux::Config::default)
        .unwrap()
        // QUIC on the same port number, as infra/relay listens on 4001/udp.
        .with_quic()
        .with_behaviour(|key| {
            let peer_id = key.public().to_peer_id();
            let mut kad = kad::Behaviour::with_config(
                peer_id,
                kad::store::MemoryStore::new(peer_id),
                kad::Config::new(StreamProtocol::new("/mvs/kad/1.0.0")),
            );
            kad.set_mode(Some(kad::Mode::Server));
            RelayBehaviour {
                relay: relay::Behaviour::new(
                    peer_id,
                    // R11, as on the live relay.
                    relay::Config {
                        max_circuits_per_peer: 8,
                        max_circuit_duration: Duration::from_secs(3600),
                        max_circuit_bytes: 32 << 20,
                        ..relay::Config::default()
                    },
                ),
                identify: identify::Behaviour::new(identify::Config::new("/mvs/0.1.0".into(), key.public())),
                ping: ping::Behaviour::new(ping::Config::new()),
                kad,
            }
        })
        .unwrap()
        .build();
    let addr: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap();
    swarm.listen_on(addr.clone()).unwrap();
    // Reservations carry the relay's external addresses; a client refuses
    // one without (infra/relay sets them from EXTERNAL_ADDRS).
    swarm.add_external_address(external);
    // QUIC, reached only as a bootstrap address (the punch tests), so
    // reservations keep the TCP address alone. On its own free UDP port, not
    // the TCP port's number: on Windows runners that number can fall in a
    // reserved UDP range (WSAEACCES, 10013). Not fatal: only the QUIC tests
    // need it, and they read the port with `relay_quic_port`.
    let udp = free_udp_port();
    match swarm.listen_on(format!("/ip4/127.0.0.1/udp/{udp}/quic-v1").parse().unwrap()) {
        Ok(_) => {
            RELAY_QUIC_PORTS.lock().unwrap_or_else(|e| e.into_inner()).insert(port, udp);
        }
        Err(err) => eprintln!("test relay: no QUIC listener on udp/{udp}: {err}"),
    }
    tokio::spawn(async move {
        loop {
            match swarm.select_next_some().await {
                SwarmEvent::Behaviour(RelayBehaviourEvent::Identify(identify::Event::Received { peer_id, info, .. })) => {
                    for addr in info.listen_addrs {
                        if circuits_only && !addr.iter().any(|p| p == libp2p::multiaddr::Protocol::P2pCircuit) {
                            continue;
                        }
                        swarm.behaviour_mut().kad.add_address(&peer_id, addr);
                    }
                }
                SwarmEvent::Behaviour(RelayBehaviourEvent::Relay(
                    relay::Event::CircuitReqAccepted { dst_peer_id, .. },
                )) => circuits.lock().unwrap().push((dst_peer_id, true)),
                SwarmEvent::Behaviour(RelayBehaviourEvent::Relay(relay::Event::CircuitReqDenied { dst_peer_id, .. })) => {
                    circuits.lock().unwrap().push((dst_peer_id, false))
                }
                _ => {}
            }
        }
    })
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A UDP port the OS hands out as free (so never one in a reserved range).
fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The UDP port of the QUIC listener of the test relay on TCP `port`.
static RELAY_QUIC_PORTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<u16, u16>>> =
    std::sync::LazyLock::new(Default::default);

fn relay_quic_port(port: u16) -> u16 {
    let udp = RELAY_QUIC_PORTS.lock().unwrap_or_else(|e| e.into_inner()).get(&port).copied();
    udp.expect("the test relay has no QUIC listener")
}

fn test_server() -> (ServerId, ChannelId) {
    (ServerId::from_bytes([5; 32]), ChannelId::from_bytes([6; 32]))
}

fn messages(n: u64) -> Vec<Record> {
    let (server, channel) = test_server();
    let key = SigningKey::from_bytes(&[7; 32]);
    let mut out: Vec<Record> = Vec::new();
    for seq in 0..n {
        let deps: Vec<RecordId> = out.last().map(|r| vec![r.id()]).unwrap_or_default();
        let draft = Draft {
            server,
            scope: Scope::Channel(channel),
            seq,
            deps,
            auth_deps: vec![],
            ts: seq,
            kind: Kind::Message,
            body: seq.to_le_bytes().to_vec(),
        };
        out.push(draft.sign(&key).unwrap());
    }
    out
}

/// A node that knows only the relay, plus a channel of the times it got a
/// relay reservation.
async fn node(name: &str, relay: &Multiaddr) -> (Node, mpsc::UnboundedReceiver<Instant>) {
    node_lan(name, relay, true).await
}

/// Like [`node`]; with `allow_lan` off, peers on this host only meet through
/// relay circuits, as two users behind NAT do.
async fn node_lan(name: &str, relay: &Multiaddr, allow_lan: bool) -> (Node, mpsc::UnboundedReceiver<Instant>) {
    let (server, channel) = test_server();
    let dir = std::env::temp_dir().join(format!("sync-relay-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = NodeConfig {
        relay: relay.clone(),
        more_relays: vec![],
        data_dir: dir,
        logs: vec![log_name(server, Scope::Channel(channel))],
        authorizer: Arc::new(AcceptAll),
        listen: "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        bootstrap: vec![],
        allow_lan,
        relay_only: false,
    };
    let (node, mut events) = Node::start(config).await.unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if matches!(event, NodeEvent::RelayReserved) {
                let _ = tx.send(Instant::now());
            }
        }
    });
    (node, rx)
}

async fn reserved_within(rx: &mut mpsc::UnboundedReceiver<Instant>, limit: Duration) -> Instant {
    tokio::time::timeout(limit, rx.recv()).await.expect("no relay reservation in time").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_coming_online_catches_up_within_30_s_of_its_reservation() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let _relay = start_relay(relay_key, port);

    let (a, mut a_reserved) = node("a", &relay).await;
    reserved_within(&mut a_reserved, Duration::from_secs(20)).await;
    for record in messages(50) {
        a.append(record).await.unwrap();
    }

    // B was offline while A wrote; it comes online knowing only the relay.
    let (b, mut b_reserved) = node("b", &relay).await;
    let reserved = reserved_within(&mut b_reserved, Duration::from_secs(20)).await;
    let (server, channel) = test_server();
    let log = log_name(server, Scope::Channel(channel));
    while b.state(&log).await.unwrap().count < 50 {
        assert!(reserved.elapsed() < Duration::from_secs(30), "B didn't catch up within 30 s of its reservation");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("caught up 50 messages {:?} after the reservation", reserved.elapsed());
    // NC-1: B's pulls were answered over our relay's circuit, and counted.
    let stats = b.net_stats();
    assert!(
        stats.paths.iter().any(|(p, path, n)| *p == NetPurpose::Sync && *path == NetPath::OurRelay && *n > 0),
        "{stats:?}"
    );
    assert_eq!(b.state(&log).await.unwrap().hash, a.state(&log).await.unwrap().hash);
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_reserves_again_within_a_minute_of_a_relay_restart() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let running = start_relay(relay_key.clone(), port);

    let (b, mut reserved) = node("restart", &relay).await;
    reserved_within(&mut reserved, Duration::from_secs(20)).await;

    // The relay goes away for 5 s (connections drop), then comes back with
    // the same key and port.
    running.abort();
    let _ = running.await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let back = Instant::now();
    let _relay = start_relay(relay_key, port);
    let again = reserved_within(&mut reserved, Duration::from_secs(60)).await;
    eprintln!("reserved again {:?} after the relay came back", again - back);
    b.shutdown().await.unwrap();
}

/// The live relay saw circuits_denied climb: clients kept asking for
/// circuits to peers whose reservation had ended. A peer that goes offline
/// stays in the relay's DHT table, so every discovery round (Kademlia's own
/// lookups included) asked for a circuit to it. Count those requests.
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_peer_is_not_asked_for_circuits_again_and_again() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), false);

    // C reserves, so the relay's table has its circuit address; then it goes.
    let (c, mut c_reserved) = node("gone", &relay).await;
    reserved_within(&mut c_reserved, Duration::from_secs(20)).await;
    tokio::time::sleep(Duration::from_secs(2)).await; // identify reaches the relay
    let gone = c.peer_id();
    c.shutdown().await.unwrap();

    // A keeps discovering for 30 s once its reservation is up. A dial that
    // failed before then doesn't count: the first reservation clears every
    // backoff (#718: our connectivity came back), so one more dial may
    // follow at once.
    let (a, mut a_reserved) = node("stays", &relay).await;
    reserved_within(&mut a_reserved, Duration::from_secs(20)).await;
    let to_gone = || circuits.lock().unwrap().iter().filter(|(dst, _)| *dst == gone).count();
    let before = to_gone();
    tokio::time::sleep(Duration::from_secs(30)).await;
    let asked = to_gone() - before;
    eprintln!("circuit requests to the offline peer in 30 s: {asked}, {before} before A reserved");
    // A few tries are fine; one every discovery round (3 s) is not.
    // Every dial backs off, Kademlia's too (DialGuard). One every 3 s would be 10+.
    // Waits of 5, 10 and 20 s jittered by up to -20% sum to 28 s, so a 4th
    // dial may come inside 30 s (CI, run 47094229689); a 5th never does (it
    // waits 4 + 8 + 16 + 32 s at least), and the park (#718) comes at 4.
    assert!(asked <= 4, "{asked} circuit requests to a peer that went offline");
    a.shutdown().await.unwrap();
}

/// Relay circuit denials (devops, 2026-12-03): the relay's DHT table keeps a
/// gone peer for good, and every client kept asking for a circuit to it about
/// every 5 min for as long as it ran. Now a peer that fails 4 dials in a row
/// is parked for 30 min. Meanwhile two live peers that meet only through
/// circuits still find each other and sync (a parked peer never holds up
/// the dial to a live one). 90 s: without the park, a 5th request to the
/// gone peer comes at about 75 s.
#[tokio::test(flavor = "multi_thread")]
async fn a_gone_peer_is_parked_and_never_holds_up_two_live_peers() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);

    // C reserves, so the relay's table has its circuit address; then it goes.
    let (c, mut c_reserved) = node_lan("park-gone", &relay, false).await;
    reserved_within(&mut c_reserved, Duration::from_secs(20)).await;
    tokio::time::sleep(Duration::from_secs(2)).await; // identify reaches the relay
    let gone = c.peer_id();
    c.shutdown().await.unwrap();

    // Two live peers behind NAT (circuits only).
    let started = Instant::now();
    let (a, mut a_reserved) = node_lan("park-a", &relay, false).await;
    let (b, mut b_reserved) = node_lan("park-b", &relay, false).await;
    reserved_within(&mut a_reserved, Duration::from_secs(20)).await;
    reserved_within(&mut b_reserved, Duration::from_secs(20)).await;
    // A dial that fails before a peer's own reservation is up never counts
    // toward the park (the relay may be down; SL on #718), and the first
    // reservation clears the count. So only requests from here on count
    // (CI, run 47061754881: one peer dialled the gone peer just before its
    // reservation came, 9 in all).
    let before = circuits.lock().unwrap().iter().filter(|(dst, _)| *dst == gone).count();
    for record in messages(5) {
        a.append(record).await.unwrap();
    }
    let (server, channel) = test_server();
    let log = log_name(server, Scope::Channel(channel));
    let deadline = Instant::now() + Duration::from_secs(30);
    while b.state(&log).await.unwrap().count < 5 {
        assert!(Instant::now() < deadline, "the live peers never synced");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("live peers synced {:?} after start", started.elapsed());

    tokio::time::sleep(Duration::from_secs(90).saturating_sub(started.elapsed())).await;
    let all = circuits.lock().unwrap().clone();
    let to_gone = all.iter().filter(|(dst, _)| *dst == gone).count();
    let live_denied = all.iter().filter(|(dst, ok)| *dst != gone && !ok).count();
    eprintln!("in 90 s: {to_gone} circuit requests to the gone peer (both live peers together), {before} before both reserved");
    // Each live peer: at most 4 once its reservation is up, then it parks the gone one.
    assert!(to_gone - before <= 8, "{} circuit requests to a gone peer in 90 s after both reserved", to_gone - before);
    assert_eq!(live_denied, 0, "a circuit between the live peers was denied");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// TL/SL on #718: a relay restart (or our own connection dropping) fails
/// every dial for a while; none of that may park anyone. Two live peers
/// sync, the relay goes for longer than the four dials that would park,
/// comes back on the same address, and the peers sync again at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_restart_parks_nobody() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let first = start_relay_counting(relay_key.clone(), port, circuits.clone(), true);
    let (a, mut a_reserved) = node_lan("restart-a", &relay, false).await;
    let (b, mut b_reserved) = node_lan("restart-b", &relay, false).await;
    reserved_within(&mut a_reserved, Duration::from_secs(20)).await;
    reserved_within(&mut b_reserved, Duration::from_secs(20)).await;
    let chain = messages(6);
    for record in &chain[..3] {
        a.append(record.clone()).await.unwrap();
    }
    let (server, channel) = test_server();
    let log = log_name(server, Scope::Channel(channel));
    let synced = |want: u64, secs: u64| {
        let b = &b;
        let log = log.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while b.state(&log).await.unwrap().count < want {
                assert!(Instant::now() < deadline, "the live peers didn't sync {want} in {secs} s");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    synced(3, 30).await;

    // The relay goes for 45 s: past 5 + 10 + 20 s of failed dials.
    first.abort();
    let _ = first.await;
    tokio::time::sleep(Duration::from_secs(45)).await;
    let _second = start_relay_counting(relay_key, port, circuits.clone(), true);
    reserved_within(&mut a_reserved, Duration::from_secs(60)).await;
    reserved_within(&mut b_reserved, Duration::from_secs(60)).await;
    let back = Instant::now();
    for record in &chain[3..] {
        a.append(record.clone()).await.unwrap();
    }
    // Parked, they would wait 30 min; they meet again within a few rounds.
    synced(6, 30).await;
    eprintln!("synced again {:?} after both reserved", back.elapsed());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// SL on #718: a known member is never parked (DHT poisoning must not keep
/// one away for 30 min): when a bound member goes, the live members keep
/// the plain backoff (5, 10, 20, 40, 80 s …), so in 120 s each asks the
/// relay for it about five times, not the four a parked peer gets.
#[tokio::test(flavor = "multi_thread")]
async fn a_gone_member_is_never_parked() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
    let a = bound_node("member-park-a", &relay, 1, false, Arc::new(AcceptAll)).await;
    let b = bound_node("member-park-b", &relay, 2, false, Arc::new(AcceptAll)).await;
    let c = bound_node("member-park-c", &relay, 3, false, Arc::new(AcceptAll)).await;
    let gone = c.peer_id();
    // All three bound to one another: C is a known member of A and B.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let a_sees = a.peers().await.unwrap().contains(&gone);
        let b_sees = b.peers().await.unwrap().contains(&gone);
        if a_sees && b_sees {
            break;
        }
        assert!(Instant::now() < deadline, "C never met A and B");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_secs(6)).await; // a pull round binds them
    let before = circuits.lock().unwrap().iter().filter(|(dst, _)| *dst == gone).count();
    c.shutdown().await.unwrap();
    tokio::time::sleep(Duration::from_secs(120)).await;
    let to_gone = circuits.lock().unwrap().iter().filter(|(dst, _)| *dst == gone).count() - before;
    eprintln!("in 120 s: {to_gone} circuit requests to the gone member (both live members together)");
    // Parked, it would be at most 4 each (8); the plain backoff gives ~5 each.
    assert!(to_gone > 8, "a known member was parked: {to_gone} circuit requests in 120 s");
    assert!(to_gone <= 14, "{to_gone} circuit requests: the backoff isn't working");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// v0.2.0's live smoke: two users behind NAT couldn't chat, and the relay
/// denied circuits by the thousand while accepting only a few. Two peers
/// that can only meet through relay circuits must sync, and keep using the
/// circuits they have: a handful of circuit requests in total, none denied,
/// over many discovery and pull rounds.
#[tokio::test(flavor = "multi_thread")]
async fn two_peers_behind_nat_reuse_their_circuits() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    // Hands out only circuit addresses, as for users behind NAT (their own
    // addresses are private and unreachable).
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);

    let (a, mut a_reserved) = node_lan("nat-a", &relay, false).await;
    let (b, mut b_reserved) = node_lan("nat-b", &relay, false).await;
    reserved_within(&mut a_reserved, Duration::from_secs(20)).await;
    reserved_within(&mut b_reserved, Duration::from_secs(20)).await;
    for record in messages(10) {
        a.append(record).await.unwrap();
    }
    let (server, channel) = test_server();
    let log = log_name(server, Scope::Channel(channel));
    let deadline = Instant::now() + Duration::from_secs(30);
    while b.state(&log).await.unwrap().count < 10 {
        assert!(Instant::now() < deadline, "no sync through the relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // 90 s: 30 discovery rounds and 18 pull rounds on each side.
    tokio::time::sleep(Duration::from_secs(90)).await;
    let all = circuits.lock().unwrap().clone();
    let accepted = all.iter().filter(|(_, ok)| *ok).count();
    let denied = all.len() - accepted;
    eprintln!("circuits accepted {accepted}, denied {denied}");
    assert_eq!(denied, 0, "the relay denied {denied} circuits");
    assert!(accepted <= 4, "{accepted} circuits opened between two peers");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// A node of a server opened with its secret (so peers bind), meeting
/// others only through relay circuits, with "LAN allowed" (F2) as given.
async fn bound_node(name: &str, relay: &Multiaddr, key: u8, allow_lan: bool, gate: Arc<dyn ReadGate>) -> Node {
    bound_node_events(name, relay, key, allow_lan, gate).await.0
}

/// [`bound_node`] with its events.
async fn bound_node_events(name: &str, relay: &Multiaddr, key: u8, allow_lan: bool, gate: Arc<dyn ReadGate>) -> (Node, mpsc::Receiver<NodeEvent>) {
    bound_node_on_events(name, relay, key, allow_lan, gate, "/ip4/127.0.0.1/tcp/0".parse().unwrap(), vec![], false).await
}

/// [`bound_node`] listening on `listen`, dialling `bootstrap` too.
async fn bound_node_on(
    name: &str,
    relay: &Multiaddr,
    key: u8,
    allow_lan: bool,
    gate: Arc<dyn ReadGate>,
    listen: Multiaddr,
    bootstrap: Vec<Multiaddr>,
) -> Node {
    bound_node_on_events(name, relay, key, allow_lan, gate, listen, bootstrap, false).await.0
}

/// [`bound_node_on`] with its events, and `relay_only` from the start.
#[allow(clippy::too_many_arguments)]
async fn bound_node_on_events(
    name: &str,
    relay: &Multiaddr,
    key: u8,
    allow_lan: bool,
    gate: Arc<dyn ReadGate>,
    listen: Multiaddr,
    bootstrap: Vec<Multiaddr>,
    relay_only: bool,
) -> (Node, mpsc::Receiver<NodeEvent>) {
    let (server, channel) = test_server();
    let dir = std::env::temp_dir().join(format!("sync-relay-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = NodeConfig {
        relay: relay.clone(),
        more_relays: vec![],
        data_dir: dir,
        logs: vec![],
        authorizer: Arc::new(AcceptAll),
        listen,
        bootstrap,
        allow_lan,
        relay_only,
    };
    let access = Access {
        binder: Some(Arc::new(SigningKey::from_bytes(&[key; 32]))),
        read_gate: Some(gate),
        ..Access::default()
    };
    let (node, events) = Node::start_with(config, access).await.unwrap();
    node.open_server(server, ServerSecret::from_bytes([42; 32])).unwrap();
    node.open_channel(server, channel).await.unwrap();
    (node, events)
}

/// F2: two bound peers on one LAN, which first meet through the relay
/// (the DHT never carries LAN addresses), switch to a direct connection:
/// both see the other as direct while both keep running. Without
/// "LAN allowed" they stay relayed.
#[tokio::test(flavor = "multi_thread")]
async fn bound_peers_on_one_lan_switch_from_relayed_to_direct() {
    // Shown only if the test fails: what was offered, tried and refused.
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sync=debug,libp2p_swarm=debug,libp2p_tcp=debug")
        .with_test_writer()
        .try_init();
    for allow_lan in [true, false] {
        let relay_key = identity::Keypair::generate_ed25519();
        let port = free_port();
        let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
        let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
        // Circuit addresses only in the relay's DHT, like for peers behind NAT.
        let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
        let a = bound_node(&format!("lan-a-{allow_lan}"), &relay, 1, allow_lan, Arc::new(AcceptAll)).await;
        let b = bound_node(&format!("lan-b-{allow_lan}"), &relay, 2, allow_lan, Arc::new(AcceptAll)).await;
        let b_identity = records::PublicKey::from_bytes(SigningKey::from_bytes(&[2; 32]).verifying_key().to_bytes());
        let (ids, start) = ([a.peer_id(), b.peer_id()], Instant::now());
        let opened = || circuits.lock().unwrap().iter().filter(|(p, ok)| *ok && ids.contains(p)).count();
        // They meet through the relay first.
        while opened() == 0 {
            assert!(start.elapsed() < Duration::from_secs(60), "never met through the relay");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if allow_lan {
            // Driven by A's own state (B shown as direct), not by the relay
            // noticing the circuit close; generous for a loaded CI runner. The
            // LAN address is loopback, which every runner has.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !a.presence(test_server().0).await.unwrap().direct.contains(&b_identity) {
                if Instant::now() >= deadline {
                    let (la, lb) = (a.listen_addrs().await.unwrap(), b.listen_addrs().await.unwrap());
                    panic!("stayed relayed on one LAN; A listens on {la:?}, B on {lb:?}, A has {:?}", a.peers().await.unwrap());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "the direct connection is up");
        } else {
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert!(a.direct_peers().await.unwrap().is_empty(), "went direct without LAN allowed");
            // The UI indicator: B is online on A, through the relay.
            let seen = a.presence(test_server().0).await.unwrap();
            assert!(seen.online.contains(&b_identity) && seen.direct.is_empty(), "{seen:?}");
        }
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }
    // "LAN allowed" but not bound (no shared server secret): stay relayed.
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
    let (a, _) = node_lan("lan-unbound-a", &relay, true).await;
    let (b, _) = node_lan("lan-unbound-b", &relay, true).await;
    let ids = [a.peer_id(), b.peer_id()];
    let start = Instant::now();
    while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
        assert!(start.elapsed() < Duration::from_secs(30), "unbound peers never met through the relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(), "an unbound peer was dialled at its LAN address");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();

    // Bound, but neither side's read gate counts the other as a member (a
    // non-member with the secret, or a kicked member): no LAN dial, relayed.
    struct Nobody;
    impl ReadGate for Nobody {
        fn may_read(&self, _: &records::PublicKey, _: &ControlLog<'_>) -> bool {
            false
        }
    }
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
    let a = bound_node("lan-nonmember-a", &relay, 3, true, Arc::new(Nobody)).await;
    let b = bound_node("lan-nonmember-b", &relay, 4, true, Arc::new(Nobody)).await;
    let ids = [a.peer_id(), b.peer_id()];
    let start = Instant::now();
    while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
        assert!(start.elapsed() < Duration::from_secs(30), "non-members never met through the relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(), "a bound non-member was dialled at its LAN address");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();


    // "Relay only" (GAP-6) on one side: even two members on one LAN, with
    // LAN allowed, stay relayed, and that side listens on its circuit only.
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
    let a = bound_node("relay-only-a", &relay, 5, true, Arc::new(AcceptAll)).await;
    a.set_relay_only(true).unwrap();
    let b = bound_node("relay-only-b", &relay, 6, true, Arc::new(AcceptAll)).await;
    let ids = [a.peer_id(), b.peer_id()];
    let start = Instant::now();
    while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
        assert!(start.elapsed() < Duration::from_secs(30), "relay-only peers never met through the relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(), "a relay-only peer went direct");
    let listening = a.listen_addrs().await.unwrap();
    assert!(
        listening.iter().all(|addr| addr.iter().any(|p| p == libp2p::multiaddr::Protocol::P2pCircuit)),
        "relay only, yet listening directly: {listening:?}"
    );
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();

    // The other side's turn: the smaller peer ID dials first, but here it
    // can't (as if a firewall blocked it). The larger one dials once after
    // waiting its turn, and the connection still goes direct.
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
    let a = bound_node("turn-a", &relay, 9, true, Arc::new(AcceptAll)).await;
    let b = bound_node("turn-b", &relay, 10, true, Arc::new(AcceptAll)).await;
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let ((smaller, _), (larger, smaller_id)) =
        if a.peer_id() < b.peer_id() { ((&a, id(10)), (&b, id(9))) } else { ((&b, id(9)), (&a, id(10))) };
    // F2 on its own: a hole punch would go direct before the larger turn.
    a.test_no_hole_punch().unwrap();
    b.test_no_hole_punch().unwrap();
    smaller.test_no_direct_dials().unwrap();
    let start = Instant::now();
    // The larger side shows the smaller one as direct: its own dial worked.
    while !larger.presence(test_server().0).await.unwrap().direct.contains(&smaller_id) {
        assert!(start.elapsed() < Duration::from_secs(60), "the larger side never took its turn");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(start.elapsed() >= Duration::from_secs(5), "went direct before the larger side's turn");
    assert_eq!(larger.peers().await.unwrap(), vec![smaller.peer_id()]);
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// DCUtR (#184): two members who meet only through the relay, neither
/// making the F2 direct dial, hole-punch to a direct connection, and both
/// show the other as direct (the UI indicator). Here the observed address
/// the relay reports is loopback, so this needs "LAN allowed"; without it
/// there is nothing to punch to and the pair falls back cleanly: still
/// connected and online through the relay.
#[tokio::test(flavor = "multi_thread")]
async fn members_hole_punch_from_relayed_to_direct_or_stay_relayed() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sync=debug,libp2p_dcutr=debug")
        .with_test_writer()
        .try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    for allow_lan in [true, false] {
        let relay_key = identity::Keypair::generate_ed25519();
        let port = free_port();
        let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
        let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let _relay = start_relay_counting(relay_key, port, circuits.clone(), true);
        let a = bound_node(&format!("punch-a-{allow_lan}"), &relay, 11, allow_lan, Arc::new(AcceptAll)).await;
        let b = bound_node(&format!("punch-b-{allow_lan}"), &relay, 12, allow_lan, Arc::new(AcceptAll)).await;
        // No F2 dial from either side: only a hole punch can go direct.
        a.test_no_direct_dials().unwrap();
        b.test_no_direct_dials().unwrap();
        let start = Instant::now();
        if allow_lan {
            // Windows never completes the TCP simultaneous open that a DCUtR
            // punch is (see `try_direct`), so there the punch may fail. That is
            // still a pass, as long as it fails cleanly: the pair stays
            // connected and online through the relay. Elsewhere it must punch.
            let punched = loop {
                let (sa, sb) = (a.presence(test_server().0).await.unwrap(), b.presence(test_server().0).await.unwrap());
                if sa.direct.contains(&id(12)) && sb.direct.contains(&id(11)) {
                    break true;
                }
                if start.elapsed() >= Duration::from_secs(60) {
                    assert!(cfg!(windows), "never punched: A sees {sa:?}, B sees {sb:?}");
                    assert!(sa.online.contains(&id(12)) && sb.online.contains(&id(11)), "a failed punch dropped the link: A sees {sa:?}, B sees {sb:?}");
                    break false;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            };
            if punched {
                assert_eq!(a.direct_peers().await.unwrap(), vec![b.peer_id()]);
            } else {
                assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "a failed punch closed the relayed connection");
            }
        } else {
            let ids = [a.peer_id(), b.peer_id()];
            while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
                assert!(start.elapsed() < Duration::from_secs(30), "never met through the relay");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert!(a.direct_peers().await.unwrap().is_empty(), "went direct with nothing to punch to");
            let seen = a.presence(test_server().0).await.unwrap();
            assert!(seen.online.contains(&id(12)) && seen.direct.is_empty(), "not online through the relay: {seen:?}");
            assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "the relayed connection went");
        }
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }
}

// ---- voice signalling (voice v1, piece A) ----------------------------------

fn voice_id(n: u8) -> records::PublicKey {
    records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes())
}

/// A read gate whose refused identities can change (a member kicked, or a
/// non-member admitted), as the control log would make them.
#[derive(Clone, Default)]
struct Refusing(Arc<std::sync::Mutex<std::collections::HashSet<records::PublicKey>>>);

impl Refusing {
    fn set(&self, who: records::PublicKey, refused: bool) {
        let mut set = self.0.lock().unwrap();
        if refused {
            set.insert(who);
        } else {
            set.remove(&who);
        }
    }
}

impl ReadGate for Refusing {
    fn may_read(&self, who: &records::PublicKey, _: &ControlLog<'_>) -> bool {
        !self.0.lock().unwrap().contains(who)
    }
}

/// A fresh in-process relay that only knows circuit addresses.
fn voice_relay() -> (Multiaddr, tokio::task::JoinHandle<()>) {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let handle = start_relay_counting(relay_key, port, Arc::default(), true);
    (relay, handle)
}

/// Until each side has the other bound (online), and direct when asked.
async fn voice_meet(a: &Node, b: &Node, ida: records::PublicKey, idb: records::PublicKey, direct: bool) {
    let start = Instant::now();
    loop {
        let (sa, sb) = (a.presence(test_server().0).await.unwrap(), b.presence(test_server().0).await.unwrap());
        let online = sa.online.contains(&idb) && sb.online.contains(&ida);
        if online && (!direct || (sa.direct.contains(&idb) && sb.direct.contains(&ida))) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "never met: A sees {sa:?}, B sees {sb:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The voice signals that arrive within `wait`.
async fn voice_signals(events: &mut mpsc::Receiver<NodeEvent>, wait: Duration) -> Vec<(records::PublicKey, Vec<u8>)> {
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
        if let NodeEvent::VoiceSignal { from, bytes } = event {
            got.push((from, bytes));
        }
    }
    got
}

/// The next voice signal, within 20 s.
async fn next_voice_signal(events: &mut mpsc::Receiver<NodeEvent>) -> (records::PublicKey, Vec<u8>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(NodeEvent::VoiceSignal { from, bytes })) => return (from, bytes),
            Ok(Some(_)) => {}
            other => panic!("no voice signal: {other:?}"),
        }
    }
}

/// Two members exchange blobs through the relay and over a direct
/// connection; the sender is the identity the peer is bound to. A blob over
/// 16 KiB, or one to an identity nobody connected is bound to, isn't sent.
#[tokio::test(flavor = "multi_thread")]
async fn members_exchange_voice_signals_relayed_and_direct() {
    for direct in [false, true] {
        let (relay, _relay) = voice_relay();
        let (a, mut ea) = bound_node_events(&format!("voice-a-{direct}"), &relay, 21, direct, Arc::new(AcceptAll)).await;
        let (b, mut eb) = bound_node_events(&format!("voice-b-{direct}"), &relay, 22, direct, Arc::new(AcceptAll)).await;
        voice_meet(&a, &b, voice_id(21), voice_id(22), direct).await;

        let offer = vec![1u8; MAX_VOICE_BLOB];
        a.voice_send(voice_id(22), offer.clone()).await.unwrap();
        b.voice_send(voice_id(21), b"answer".to_vec()).await.unwrap();
        assert_eq!(next_voice_signal(&mut eb).await, (voice_id(21), offer));
        assert_eq!(next_voice_signal(&mut ea).await, (voice_id(22), b"answer".to_vec()));
        if direct {
            assert_eq!(a.direct_peers().await.unwrap(), vec![b.peer_id()]);
        } else {
            assert!(a.direct_peers().await.unwrap().is_empty(), "the relayed run went direct");
        }

        assert_eq!(a.voice_send(voice_id(22), vec![0; MAX_VOICE_BLOB + 1]).await, Err(VoiceError::TooLarge));
        assert_eq!(a.voice_send(voice_id(99), b"x".to_vec()).await, Err(VoiceError::NotMember));
        assert!(voice_signals(&mut eb, Duration::from_secs(2)).await.is_empty(), "something else arrived");
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }
}

/// A peer bound to a non-member, then to a kicked member, is refused both
/// ways: its signals are dropped unanswered, and none go to it.
#[tokio::test(flavor = "multi_thread")]
async fn voice_signals_go_between_current_members_only() {
    let (relay, _relay) = voice_relay();
    let gate = Refusing::default();
    // B doesn't count A as a member: A has the secret, but no membership.
    gate.set(voice_id(23), true);
    let (a, _ea) = bound_node_events("voice-gate-a", &relay, 23, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("voice-gate-b", &relay, 24, false, Arc::new(gate.clone())).await;
    voice_meet(&a, &b, voice_id(23), voice_id(24), false).await;

    // A thinks B a member and sends; B drops it.
    a.voice_send(voice_id(24), b"from a non-member".to_vec()).await.unwrap();
    assert!(voice_signals(&mut eb, Duration::from_secs(3)).await.is_empty(), "a non-member's signal arrived");
    assert_eq!(b.voice_send(voice_id(23), b"to a non-member".to_vec()).await, Err(VoiceError::NotMember));

    // Admitted: it goes through.
    gate.set(voice_id(23), false);
    a.voice_send(voice_id(24), b"member".to_vec()).await.unwrap();
    assert_eq!(next_voice_signal(&mut eb).await, (voice_id(23), b"member".to_vec()));
    b.voice_send(voice_id(23), b"to a member".to_vec()).await.unwrap();

    // Kicked: dropped again, and nothing goes to it.
    gate.set(voice_id(23), true);
    a.voice_send(voice_id(24), b"from a kicked member".to_vec()).await.unwrap();
    assert!(voice_signals(&mut eb, Duration::from_secs(3)).await.is_empty(), "a kicked member's signal arrived");
    assert_eq!(b.voice_send(voice_id(23), b"to a kicked member".to_vec()).await, Err(VoiceError::NotMember));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// A member's flood: at most a burst of 20, then 5 a second, reaches the
/// app; the rest is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn the_voice_rate_cap_holds() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("voice-rate-a", &relay, 25, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("voice-rate-b", &relay, 26, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(25), voice_id(26), false).await;
    let start = Instant::now();
    for n in 0..100u32 {
        a.voice_send(voice_id(26), n.to_le_bytes().to_vec()).await.unwrap();
    }
    let got = voice_signals(&mut eb, Duration::from_secs(3)).await;
    let allowed = 20 + 5 * start.elapsed().as_secs_f64().ceil() as usize;
    assert!(got.len() >= 20, "only {} arrived", got.len());
    assert!(got.len() <= allowed, "{} arrived, at most {allowed} allowed", got.len());
    assert!(got.iter().all(|(from, _)| *from == voice_id(25)));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

// ---- voice media (G-81, `/mvs/voice-media/1`) -----------------------------

/// A call with `others` (all of them targets).
fn voice_call(id: u8, others: &[records::PublicKey]) -> VoiceCall {
    VoiceCall { call_id: [id; 16], participants: others.to_vec(), targets: others.to_vec() }
}

fn vframe(call: u8, seq: u32) -> VoiceFrame {
    VoiceFrame { call_id: [call; 16], seq, ts: seq.wrapping_mul(1920), opus: vec![seq as u8; 80] }
}

/// The voice frames that arrive within `wait`, and the paths reported.
async fn voice_media(events: &mut mpsc::Receiver<NodeEvent>, wait: Duration) -> (Vec<(records::PublicKey, VoiceFrame)>, Vec<VoicePath>) {
    let (mut frames, mut paths) = (Vec::new(), Vec::new());
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
        match event {
            NodeEvent::VoiceFrame { from, frame } => frames.push((from, frame)),
            NodeEvent::VoicePath { path, .. } => paths.push(path),
            _ => {}
        }
    }
    (frames, paths)
}

/// Sends frames from `seq` on at 25 a second until `events` has one (the
/// substream is up), within 20 s; returns the next seq to send.
async fn voice_until_flowing(from: &Node, events: &mut mpsc::Receiver<NodeEvent>, call: u8, mut seq: u32) -> u32 {
    let start = Instant::now();
    loop {
        from.voice_frame(vframe(call, seq));
        seq += 1;
        let (got, _) = voice_media(events, Duration::from_millis(40)).await;
        if !got.is_empty() {
            return seq;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "voice media never flowed");
    }
}

/// Two participants exchange frames through our relay's circuit, and on a
/// LAN on the direct connection (a call that starts relayed moves to it):
/// in order, from the right identity, the path reported, nothing lost
/// beyond the jitter budget once it flows.
#[tokio::test(flavor = "multi_thread")]
async fn call_participants_exchange_voice_frames_relayed_and_on_a_lan() {
    for lan in [false, true] {
        let (relay, _relay) = voice_relay();
        let (a, mut ea) = bound_node_events(&format!("media-a-{lan}"), &relay, 31, lan, Arc::new(AcceptAll)).await;
        let (b, mut eb) = bound_node_events(&format!("media-b-{lan}"), &relay, 32, lan, Arc::new(AcceptAll)).await;
        voice_meet(&a, &b, voice_id(31), voice_id(32), false).await;
        a.set_voice_call(Some(voice_call(1, &[voice_id(32)]))).unwrap();
        b.set_voice_call(Some(voice_call(1, &[voice_id(31)]))).unwrap();

        let mut seq = voice_until_flowing(&a, &mut eb, 1, 1).await;
        // Then 5 s at 25 a second: the LAN run moves to direct meanwhile.
        let first = seq;
        for _ in 0..125 {
            a.voice_frame(vframe(1, seq));
            seq += 1;
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let (got, _) = voice_media(&mut eb, Duration::from_secs(2)).await;
        let seqs: Vec<u32> = got.iter().filter(|(_, f)| f.seq >= first).map(|(_, f)| f.seq).collect();
        assert!(got.iter().all(|(from, f)| *from == voice_id(31) && f.call_id == [1; 16]));
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "out of order or repeated: {seqs:?}");
        let missing = (seq - first) as usize - seqs.len();
        // Make-before-break (TL fix 2): nothing lost, even across the move.
        assert_eq!(missing, 0, "{missing} frames lost of {}", seq - first);

        let (_, paths) = voice_media(&mut ea, Duration::from_millis(200)).await;
        let want = if lan { VoicePath::Lan } else { VoicePath::Circuit };
        assert_eq!(paths.last(), Some(&want), "paths reported: {paths:?}");
        // NC-1: the call's media path is counted.
        let counted = if lan { NetPath::DirectLan } else { NetPath::OurRelay };
        let stats = a.net_stats();
        assert!(stats.paths.iter().any(|(p, path, _)| *p == NetPurpose::Call && *path == counted), "{stats:?}");
        if !lan {
            assert!(a.direct_peers().await.unwrap().is_empty(), "the relayed run went direct");
        }
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }
}

/// QA V3.5: relay-only promises no direct listener, so the LAN beacon's UDP
/// socket isn't bound at all while it's on (not just silent): asked for
/// while relay-only, nothing is bound and the port is free; relay-only off
/// binds it; on again unbinds it and frees the port.
#[tokio::test(flavor = "multi_thread")]
async fn relay_only_binds_no_lan_beacon_socket() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let _relay = start_relay(relay_key, port);
    let (a, _) = node_lan("beacon-ro", &relay, true).await;
    a.set_relay_only(true).unwrap();
    let udp = free_udp_port();
    assert!(a.start_lan_beacon(udp).await.unwrap());
    assert!(!a.test_beacon_bound().await.unwrap(), "bound while relay-only");
    let free = || std::net::UdpSocket::bind(("0.0.0.0", udp)).is_ok();
    assert!(free(), "the beacon port is taken while relay-only");

    a.set_relay_only(false).unwrap();
    assert!(a.test_beacon_bound().await.unwrap(), "not bound again once relay-only is off");

    a.set_relay_only(true).unwrap();
    assert!(!a.test_beacon_bound().await.unwrap());
    let start = Instant::now();
    while !free() {
        assert!(start.elapsed() < Duration::from_secs(5), "relay-only on left the beacon port bound");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    a.shutdown().await.unwrap();
}

/// Relay-only (SL B5): voice stays on our relay's circuit, never direct,
/// even on one LAN.
#[tokio::test(flavor = "multi_thread")]
async fn relay_only_voice_never_goes_direct() {
    let (relay, _relay) = voice_relay();
    let listen: Multiaddr = "/ip4/127.0.0.1/tcp/0".parse().unwrap();
    let (a, mut ea) = bound_node_on_events("media-ro-a", &relay, 33, true, Arc::new(AcceptAll), listen.clone(), vec![], true).await;
    let (b, mut eb) = bound_node_on_events("media-ro-b", &relay, 34, true, Arc::new(AcceptAll), listen, vec![], true).await;
    voice_meet(&a, &b, voice_id(33), voice_id(34), false).await;
    a.set_voice_call(Some(voice_call(2, &[voice_id(34)]))).unwrap();
    b.set_voice_call(Some(voice_call(2, &[voice_id(33)]))).unwrap();
    voice_until_flowing(&a, &mut eb, 2, 1).await;
    let (_, paths) = voice_media(&mut ea, Duration::from_millis(500)).await;
    assert!(paths.iter().all(|p| *p == VoicePath::Circuit), "relay-only paths: {paths:?}");
    assert!(a.direct_peers().await.unwrap().is_empty());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// The gate (SL B1): frames come only from participants of my current call
/// who are current members, and only under my call ID. A member outside
/// the call, another call, and a kicked member get nothing through.
#[tokio::test(flavor = "multi_thread")]
async fn voice_frames_come_from_my_calls_participants_only() {
    let (relay, _relay) = voice_relay();
    let gate = Refusing::default();
    let (a, _ea) = bound_node_events("media-gate-a", &relay, 35, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-gate-b", &relay, 36, false, Arc::new(gate.clone())).await;
    let (c, _ec) = bound_node_events("media-gate-c", &relay, 37, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(35), voice_id(36), false).await;
    voice_meet(&c, &b, voice_id(37), voice_id(36), false).await;
    // B's call has A only; C thinks B is in its call.
    b.set_voice_call(Some(voice_call(3, &[voice_id(35)]))).unwrap();
    a.set_voice_call(Some(voice_call(3, &[voice_id(36)]))).unwrap();
    c.set_voice_call(Some(voice_call(3, &[voice_id(36)]))).unwrap();
    voice_until_flowing(&a, &mut eb, 3, 1).await;
    for seq in 100..125 {
        c.voice_frame(vframe(3, seq));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(1)).await;
    assert!(got.iter().all(|(from, _)| *from == voice_id(35)), "a non-participant's frame arrived");

    // A under another call ID: dropped.
    a.set_voice_call(Some(voice_call(4, &[voice_id(36)]))).unwrap();
    for seq in 200..225 {
        a.voice_frame(vframe(4, seq));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(1)).await;
    assert!(got.is_empty(), "another call's frame arrived");

    // Back in the call, then kicked: nothing more.
    a.set_voice_call(Some(voice_call(3, &[voice_id(36)]))).unwrap();
    voice_until_flowing(&a, &mut eb, 3, 300).await;
    gate.set(voice_id(35), true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _ = voice_media(&mut eb, Duration::from_millis(100)).await;
    for seq in 400..425 {
        a.voice_frame(vframe(3, seq));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(1)).await;
    assert!(got.is_empty(), "a kicked member's frame arrived");
    for node in [a, b, c] {
        node.shutdown().await.unwrap();
    }
}

/// The sequence rules (SL #530) and the caps (SL B2): an old or repeated
/// seq is dropped, and so is a jump over 2^16; a flood gets at most the caps.
#[tokio::test(flavor = "multi_thread")]
async fn voice_frames_keep_their_sequence_rules_and_caps() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("media-seq-a", &relay, 38, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-seq-b", &relay, 39, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(38), voice_id(39), false).await;
    a.set_voice_call(Some(voice_call(5, &[voice_id(39)]))).unwrap();
    b.set_voice_call(Some(voice_call(5, &[voice_id(38)]))).unwrap();
    let next = voice_until_flowing(&a, &mut eb, 5, 1000).await;
    let _ = voice_media(&mut eb, Duration::from_millis(300)).await;
    for seq in [next, next - 5, next, next + (1 << 16) + 1, next + 1] {
        a.voice_frame(vframe(5, seq));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(1)).await;
    let seqs: Vec<u32> = got.iter().map(|(_, f)| f.seq).collect();
    assert_eq!(seqs, vec![next, next + 1]);

    // A flood: my own cap sends at most 60 in a burst; B takes 60 a second.
    let start = Instant::now();
    for n in 0..300 {
        a.voice_frame(vframe(5, next + 2 + n));
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(2)).await;
    let allowed = 60 + 60 * start.elapsed().as_secs_f64().ceil() as usize;
    assert!(!got.is_empty() && got.len() <= allowed, "{} arrived, at most {allowed}", got.len());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// Relay-only switched on mid-call (TL fix 1, SL B5): a LAN call leaves its
/// direct path at once and goes on over our relay's circuit.
#[tokio::test(flavor = "multi_thread")]
async fn relay_only_mid_call_moves_voice_off_the_direct_path() {
    let (relay, _relay) = voice_relay();
    let (a, mut ea) = bound_node_events("media-mid-a", &relay, 40, true, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-mid-b", &relay, 41, true, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(40), voice_id(41), true).await;
    a.set_voice_call(Some(voice_call(6, &[voice_id(41)]))).unwrap();
    b.set_voice_call(Some(voice_call(6, &[voice_id(40)]))).unwrap();
    let mut seq = voice_until_flowing(&a, &mut eb, 6, 1).await;
    let (_, paths) = voice_media(&mut ea, Duration::from_millis(300)).await;
    assert_eq!(paths.last(), Some(&VoicePath::Lan), "{paths:?}");

    a.set_relay_only(true).unwrap();
    let start = Instant::now();
    let mut circuit = false;
    while !circuit {
        assert!(start.elapsed() < Duration::from_secs(20), "never moved to the circuit");
        let (_, paths) = voice_media(&mut ea, Duration::from_millis(200)).await;
        circuit = paths.last() == Some(&VoicePath::Circuit);
    }
    assert!(a.direct_peers().await.unwrap().is_empty(), "relay-only kept a direct link");
    seq = voice_until_flowing(&a, &mut eb, 6, seq + 10).await;
    let (_, paths) = voice_media(&mut ea, Duration::from_millis(300)).await;
    assert!(paths.iter().all(|p| *p == VoicePath::Circuit), "{paths:?} after seq {seq}");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// TL fix 4: a participant who leaves and rejoins the same call is heard at
/// once, though its sequence starts again from 1.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejoin_to_the_same_call_is_heard_at_once() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("media-rejoin-a", &relay, 42, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-rejoin-b", &relay, 43, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(42), voice_id(43), false).await;
    a.set_voice_call(Some(voice_call(7, &[voice_id(43)]))).unwrap();
    b.set_voice_call(Some(voice_call(7, &[voice_id(42)]))).unwrap();
    voice_until_flowing(&a, &mut eb, 7, 5000).await;

    // A leaves; B's call goes on without A; then A comes back.
    a.set_voice_call(None).unwrap();
    b.set_voice_call(Some(voice_call(7, &[]))).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = voice_media(&mut eb, Duration::from_millis(200)).await;
    b.set_voice_call(Some(voice_call(7, &[voice_id(42)]))).unwrap();
    a.set_voice_call(Some(voice_call(7, &[voice_id(43)]))).unwrap();
    let start = Instant::now();
    voice_until_flowing(&a, &mut eb, 7, 1).await;
    assert!(start.elapsed() < Duration::from_secs(5), "silence after the rejoin: {:?}", start.elapsed());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// TL fix 3: a flooding participant doesn't crowd out another's frames.
#[tokio::test(flavor = "multi_thread")]
async fn a_flooding_participant_does_not_silence_another() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("media-flood-a", &relay, 44, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-flood-b", &relay, 45, false, Arc::new(AcceptAll)).await;
    let (c, _ec) = bound_node_events("media-flood-c", &relay, 46, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(44), voice_id(45), false).await;
    voice_meet(&c, &b, voice_id(46), voice_id(45), false).await;
    b.set_voice_call(Some(voice_call(8, &[voice_id(44), voice_id(46)]))).unwrap();
    a.set_voice_call(Some(voice_call(8, &[voice_id(45)]))).unwrap();
    c.set_voice_call(Some(voice_call(8, &[voice_id(45)]))).unwrap();
    let mut seq = voice_until_flowing(&a, &mut eb, 8, 1).await;
    voice_until_flowing(&c, &mut eb, 8, 1).await;
    let _ = voice_media(&mut eb, Duration::from_millis(300)).await;

    // C floods for 2 s while A talks at 25 a second.
    let first = seq;
    for tick in 0..50u32 {
        for n in 0..40 {
            c.voice_frame(vframe(8, 1000 + tick * 40 + n));
        }
        a.voice_frame(vframe(8, seq));
        seq += 1;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let (got, _) = voice_media(&mut eb, Duration::from_secs(1)).await;
    let from_a = got.iter().filter(|(from, f)| *from == voice_id(44) && f.seq >= first).count();
    assert!(from_a >= 48, "only {from_a} of 50 of A's frames arrived during C's flood");
    for node in [a, b, c] {
        node.shutdown().await.unwrap();
    }
}

/// SL nit on #554: a sender whose engine restarts mid-call (its seq back to
/// 1 on the same substream) is heard again at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_senders_restart_mid_call_is_heard_at_once() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("media-restart-a", &relay, 47, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("media-restart-b", &relay, 48, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(47), voice_id(48), false).await;
    a.set_voice_call(Some(voice_call(9, &[voice_id(48)]))).unwrap();
    b.set_voice_call(Some(voice_call(9, &[voice_id(47)]))).unwrap();
    voice_until_flowing(&a, &mut eb, 9, 200_000).await;
    let _ = voice_media(&mut eb, Duration::from_millis(300)).await;
    let start = Instant::now();
    voice_until_flowing(&a, &mut eb, 9, 1).await;
    assert!(start.elapsed() < Duration::from_secs(2), "the restart went unheard for {:?}", start.elapsed());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

// ---- relay in the app, R1: reachability by dial-back ----------------------

/// Until `cond` holds for `node`'s reachability, within `wait`.
async fn reachable_within(node: &Node, wait: Duration) -> Option<Multiaddr> {
    let start = Instant::now();
    loop {
        if let Some(addr) = node.relay_reachable().await.unwrap() {
            return Some(addr);
        }
        if start.elapsed() >= wait {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// SL RR1 and TL 4: a node a member can't dial back at a global address
/// (here: loopback, as behind NAT) never counts as reachable, so it never
/// offers itself as a member relay, though its relay is on.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_not_publicly_reachable_never_offers_itself_as_a_relay() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("r1-nat-a", &relay, 50, true, Arc::new(AcceptAll)).await;
    let (b, _eb) = bound_node_events("r1-nat-b", &relay, 51, true, Arc::new(AcceptAll)).await;
    // A opens the direct connection (so B observes A's address).
    b.test_no_direct_dials().unwrap();
    b.set_relay_presence_scope([voice_id(50)].into_iter().collect()).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    voice_meet(&a, &b, voice_id(50), voice_id(51), true).await;
    assert_eq!(reachable_within(&a, Duration::from_secs(5)).await, None, "loopback was taken as public");
    assert!(!b.test_relay_offers().await.unwrap().contains(&a.peer_id()), "a NAT'd node offered itself");
    // Relay health (#663): a member that isn't publicly reachable (NAT,
    // CGNAT) never counts.
    let got = b.relay_presence().await.unwrap().unwrap();
    assert!(got.relays.is_empty(), "{got:?}");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// R1's working path (on one machine, loopback allowed for the test): a
/// member dials A back at the address it observed, A is confirmed
/// reachable there, and only then offers itself, with that address alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_dials_back_and_only_then_the_relay_is_offered() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("r1-ok-a", &relay, 52, true, Arc::new(AcceptAll)).await;
    let (b, _eb) = bound_node_events("r1-ok-b", &relay, 53, true, Arc::new(AcceptAll)).await;
    a.test_no_direct_dials().unwrap();
    // Not about punching (the forged-answer test is): a recent punch
    // would hold the answer back 30 s.
    a.test_no_hole_punch().unwrap();
    b.test_no_hole_punch().unwrap();
    a.test_local_dialback().unwrap();
    b.test_local_dialback().unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    voice_meet(&a, &b, voice_id(52), voice_id(53), true).await;
    let addr = reachable_within(&a, Duration::from_secs(60)).await.expect("never confirmed");
    let a_ports: Vec<Multiaddr> = a.listen_addrs().await.unwrap();
    assert!(
        a_ports.iter().any(|l| l.iter().nth(1) == addr.iter().nth(1)),
        "confirmed {addr} isn't one of A's listen ports {a_ports:?}"
    );
    // Relay health (#663, #667): B collects only once the core sets a scope,
    // and only for members in it.
    assert_eq!(b.relay_presence().await.unwrap(), None, "collected before the core set a scope");
    b.set_relay_presence_scope([voice_id(52)].into_iter().collect()).unwrap();
    let start = Instant::now();
    while !b.test_relay_offers().await.unwrap().contains(&a.peer_id()) {
        assert!(start.elapsed() < Duration::from_secs(30), "the confirmed relay was never offered");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // The offer, seen in the answers B gets anyway, marks A present now.
    let start = Instant::now();
    loop {
        let got = b.relay_presence().await.unwrap().unwrap();
        if let Some(stat) = got.relays.first() {
            assert_eq!((stat.member, stat.current, stat.buckets_present), (voice_id(52), true, 1), "{got:?}");
            assert_eq!(got.relays.len(), 1);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "offer not counted: {got:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // A leaves the scope (B lost staff there, or A left): dropped at once.
    b.set_relay_presence_scope([voice_id(99)].into_iter().collect()).unwrap();
    assert!(b.relay_presence().await.unwrap().unwrap().relays.is_empty());
    // Sign-out deletes the log.
    b.clear_relay_presence().await.unwrap();
    assert_eq!(b.relay_presence().await.unwrap(), None);
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// TL 4: a dial-back is for members only. A helper that doesn't count the
/// asker as a member declines, untried, so the asker stays unconfirmed.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_member_is_never_dialled_back() {
    let (relay, _relay) = voice_relay();
    let gate = Refusing::default();
    gate.set(voice_id(54), true);
    let (a, _ea) = bound_node_events("r1-gate-a", &relay, 54, true, Arc::new(AcceptAll)).await;
    let (b, _eb) = bound_node_events("r1-gate-b", &relay, 55, true, Arc::new(gate.clone())).await;
    b.test_no_direct_dials().unwrap();
    a.test_local_dialback().unwrap();
    b.test_local_dialback().unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    // A sees B as a member, B doesn't see A as one: wait until A is online
    // for B's peer at least (A's presence of B).
    let start = Instant::now();
    loop {
        let sa = a.presence(test_server().0).await.unwrap();
        if sa.online.contains(&voice_id(55)) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "never met");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(reachable_within(&a, Duration::from_secs(8)).await, None, "a non-member was dialled back");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// TL and SL on #565: a helper that forges "reached" (it dials nothing) is
/// never believed: not for a stranger's address, and not even for one of
/// my own, since no probe of its came in.
#[tokio::test(flavor = "multi_thread")]
async fn a_forged_dial_back_answer_is_never_believed() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("r1-forge-a", &relay, 56, true, Arc::new(AcceptAll)).await;
    let (b, _eb) = bound_node_events("r1-forge-b", &relay, 57, true, Arc::new(AcceptAll)).await;
    // A dials B: no inbound from B ever reaches A, so a forged answer has
    // nothing to match. (An ordinary inbound from B on A's port would be
    // a real reachability proof, not a forgery.)
    b.test_no_direct_dials().unwrap();
    a.test_local_dialback().unwrap();
    b.test_local_dialback().unwrap();
    // B claims to have reached A at A's own listen address, or at a victim's.
    let own = a.listen_addrs().await.unwrap().into_iter().find(|l| l.to_string().contains("/tcp/") && !l.to_string().contains("p2p-circuit")).unwrap();
    b.test_dialback_lie(own).unwrap();
    // B holds its forged answer 2 s, so A's wait on it is long enough to see.
    b.test_dialback_delay(Duration::from_secs(2)).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    voice_meet(&a, &b, voice_id(56), voice_id(57), true).await;
    // Wait on the ask itself, not on the gate (CI on #726): a punch at
    // meeting delays the ask by up to 30 s (no ask within 30 s of a punch
    // event with that helper).
    let start = Instant::now();
    while !a.test_dialback_waiting(b.peer_id()).await.unwrap() {
        assert_eq!(a.relay_reachable().await.unwrap(), None, "reachable before A even asked");
        assert!(start.elapsed() < Duration::from_secs(45), "A never asked B within 45 s");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // While A's ask to B is pending, A punches nothing with B (SL on #565),
    // so no punched connection can pass for B's probe.
    let asked = Instant::now();
    while a.test_dialback_waiting(b.peer_id()).await.unwrap() {
        assert!(!a.test_punch_open(b.peer_id()).await.unwrap(), "A punched with the helper it asked");
        assert_eq!(a.relay_reachable().await.unwrap(), None, "a forged answer was believed");
        assert!(asked.elapsed() < Duration::from_secs(60), "A never stopped waiting on B");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // B's answer came and was settled: dropped, never believed.
    assert_eq!(reachable_within(&a, Duration::from_secs(5)).await, None, "a forged answer was believed");
    assert!(!b.test_relay_offers().await.unwrap().contains(&a.peer_id()));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// SL on #565: a slow helper stays "waited on", punch gate closed, past
/// 10 s until its answer settles. A new relayed connection to it at 11 s
/// (here: the same `try_punch` it triggers) opens nothing, and its honest
/// answer at 12 s is still taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_helper_keeps_the_punch_gate_closed_until_its_answer_settles() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("r1-slow-a", &relay, 62, true, Arc::new(AcceptAll)).await;
    let (b, _eb) = bound_node_events("r1-slow-b", &relay, 63, true, Arc::new(AcceptAll)).await;
    a.test_no_direct_dials().unwrap();
    a.test_no_hole_punch().unwrap();
    b.test_no_hole_punch().unwrap();
    a.test_local_dialback().unwrap();
    b.test_local_dialback().unwrap();
    b.test_dialback_delay(Duration::from_secs(12)).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    voice_meet(&a, &b, voice_id(62), voice_id(63), true).await;
    let start = Instant::now();
    while !a.test_dialback_waiting(b.peer_id()).await.unwrap() {
        assert!(start.elapsed() < Duration::from_secs(30), "A never asked B");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let asked = Instant::now();
    tokio::time::sleep(Duration::from_secs(11)).await;
    a.test_try_punch(b.peer_id()).unwrap();
    // Still waiting on B, whose answer is due at 12 s: the gate stays shut.
    while asked.elapsed() < Duration::from_millis(11_800) {
        assert!(a.test_dialback_waiting(b.peer_id()).await.unwrap(), "A stopped waiting on B before its answer");
        assert!(!a.test_punch_open(b.peer_id()).await.unwrap(), "A opened the punch gate with the helper it asked");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    reachable_within(&a, Duration::from_secs(30)).await.expect("the slow helper's answer was never taken");
    assert!(!a.test_dialback_waiting(b.peer_id()).await.unwrap(), "still waiting after the answer settled");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// R1b: a map request a fake gateway saw: internal port, lifetime asked (0
/// deletes), and the PCP nonce (zeros for NAT-PMP).
type MapSeen = Arc<std::sync::Mutex<Vec<((u8, u16), u32, [u8; 12])>>>;

/// R1b: a fake gateway on loopback, from 203.0.113.9. `pcp`: it speaks PCP
/// (else NAT-PMP only). `lease`: the lifetime it grants (0: as asked).
/// `refuse_renewals`: a second map of a port it already granted (a renewal)
/// is refused; deletes always pass.
fn fake_gateway(pcp: bool, lease: u32, refuse_renewals: bool) -> (std::net::SocketAddr, MapSeen) {
    fake_gateway_udp(pcp, lease, refuse_renewals, false, false)
}

/// As [`fake_gateway`]; `refuse_udp`: every UDP map is refused.
fn fake_gateway_udp(pcp: bool, lease: u32, refuse_renewals: bool, refuse_udp: bool, silent_renewals: bool) -> (std::net::SocketAddr, MapSeen) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let at = socket.local_addr().unwrap();
    let seen: MapSeen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 128];
        let mut granted_ports = std::collections::HashSet::new();
        while let Ok((len, from)) = socket.recv_from(&mut buf) {
            let reply: Vec<u8> = match (len, buf[0], buf[1]) {
                (60, 2, 1) if pcp => {
                    let lifetime = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
                    let nonce: [u8; 12] = buf[24..36].try_into().unwrap();
                    log.lock().unwrap().push(((buf[36], u16::from_be_bytes([buf[40], buf[41]])), lifetime, nonce));
                    let port = (buf[36], u16::from_be_bytes([buf[40], buf[41]]));
                    let refuse = lifetime > 0 && ((refuse_udp && buf[36] == 17) || (!granted_ports.insert(port) && refuse_renewals));
                    let granted = if lease == 0 || lifetime == 0 { lifetime } else { lease };
                    let mut a = vec![2, 0x81, 0, if refuse { 2 } else { 0 }];
                    a.extend_from_slice(&granted.to_be_bytes());
                    a.extend_from_slice(&[0; 16]);
                    a.extend_from_slice(&buf[24..42]);
                    a.extend_from_slice(&buf[40..42]);
                    a.extend_from_slice(&std::net::Ipv4Addr::new(203, 0, 113, 9).to_ipv6_mapped().octets());
                    a
                }
                (60, 2, _) => vec![0, 129, 0, 1],
                (2, 0, 0) => vec![0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 9],
                (12, 0, op @ (1 | 2)) => {
                    let internal = u16::from_be_bytes([buf[4], buf[5]]);
                    let lifetime = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
                    log.lock().unwrap().push(((if op == 1 { 17 } else { 6 }, internal), lifetime, [0; 12]));
                    let port = (buf[1], u16::from_be_bytes([buf[4], buf[5]]));
                    let renewal = lifetime > 0 && !granted_ports.insert(port);
                    if renewal && silent_renewals {
                        continue;
                    }
                    let refuse = lifetime > 0 && ((refuse_udp && op == 1) || (renewal && refuse_renewals));
                    let granted = if lease == 0 || lifetime == 0 { lifetime } else { lease };
                    let mut a = vec![0, 128 + op, 0, if refuse { 2 } else { 0 }, 0, 0, 0, 1];
                    a.extend_from_slice(&buf[4..6]);
                    a.extend_from_slice(&buf[4..6]);
                    a.extend_from_slice(&granted.to_be_bytes());
                    a
                }
                _ => continue,
            };
            let _ = socket.send_to(&reply, from);
        }
    });
    (at, seen)
}

/// R1b: a NAT-PMP-only gateway that grants everything as asked.
fn fake_natpmp_gateway() -> (std::net::SocketAddr, MapSeen) {
    fake_gateway(false, 0, false)
}

/// R1b (TL B2-B4, SL on #646): a PCP delete carries the mapping's own
/// nonce; a renewal the router refuses drops the mapping; shutdown deletes
/// what is mapped.
#[tokio::test(flavor = "multi_thread")]
async fn port_mappings_are_deleted_with_their_nonce_dropped_when_lapsed_and_at_shutdown() {
    use sync::PortMapState;
    let (relay, _relay) = voice_relay();
    // PCP: the delete reuses the map's nonce.
    let (a, _ea) = bound_node_events("r1b-pcp", &relay, 65, true, Arc::new(AcceptAll)).await;
    let (gateway, seen) = fake_gateway(true, 0, false);
    a.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    a.set_port_map(true).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "never mapped over PCP").await;
    a.set_member_relay(false, 1024, true).unwrap();
    let start = Instant::now();
    while !seen.lock().unwrap().iter().any(|(_, lifetime, _)| *lifetime == 0) {
        assert!(start.elapsed() < Duration::from_secs(5), "no PCP delete");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    {
        let seen = seen.lock().unwrap();
        // TCP and UDP (QUIC) may share a port number: each delete must
        // carry the nonce of a map of its transport and port.
        for (port, _, nonce) in seen.iter().filter(|(_, l, _)| *l == 0) {
            assert!(
                seen.iter().any(|(p, l, n)| *l > 0 && p == port && n == nonce),
                "a delete without its mapping's nonce"
            );
        }
    }

    // A 4 s lease, then the router refuses the renewal: the mapping goes.
    let (gateway, _seen) = fake_gateway(false, 4, true);
    a.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "never mapped with a short lease").await;
    port_map_becomes(&a, |s| matches!(s, PortMapState::Refused { port: Some(_) }), "kept a mapping whose renewal was refused").await;

    // TL B3: UDP (QUIC) always refused. That must not hold TCP's renewal
    // back: TCP stays "on" while live, and goes once its renewal fails.
    a.set_member_relay(false, 1024, true).unwrap();
    port_map_becomes(&a, |s| s == PortMapState::Off, "not stopped").await;
    let (gateway, _seen) = fake_gateway_udp(false, 4, true, true, false);
    a.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "a refused UDP hid the TCP mapping").await;
    port_map_becomes(&a, |s| matches!(s, PortMapState::Refused { port: Some(_) }), "a refused UDP held back TCP's renewal").await;

    // SL on #646: a lease that lapses while its renewal goes unanswered is
    // dropped on time (not when the renewal gives up), and not "on".
    a.set_member_relay(false, 1024, true).unwrap();
    port_map_becomes(&a, |s| s == PortMapState::Off, "not stopped").await;
    let (gateway, _seen) = fake_gateway_udp(false, 4, false, true, true);
    a.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "never mapped").await;
    port_map_becomes(&a, |s| !matches!(s, PortMapState::On { .. }), "a lapsed lease stayed on").await;
    assert_eq!(a.relay_reachable().await.unwrap(), None);

    // Shutdown deletes what is mapped.
    let (b, _eb) = bound_node_events("r1b-exit", &relay, 66, true, Arc::new(AcceptAll)).await;
    let (gateway, seen) = fake_natpmp_gateway();
    b.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    b.set_port_map(true).unwrap();
    b.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&b, |s| matches!(s, PortMapState::On { .. }), "never mapped").await;
    b.shutdown().await.unwrap();
    assert!(seen.lock().unwrap().iter().any(|(_, lifetime, _)| *lifetime == 0), "no delete at shutdown");
    a.shutdown().await.unwrap();
}

async fn port_map_becomes(node: &Node, want: impl Fn(sync::PortMapState) -> bool, why: &str) {
    let start = Instant::now();
    while !want(node.port_map_state().await.unwrap()) {
        assert!(start.elapsed() < Duration::from_secs(15), "{why}: {:?}", node.port_map_state().await.unwrap());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// R1b (PM1, PM4, PM5): a node maps its listen port only while it is meant
/// to relay and the core asked; relaying off, or relay-only, deletes it at
/// once, and nothing is mapped while relay-only. A mapping alone confirms
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_router_port_is_mapped_only_while_relaying_and_removed_after() {
    use sync::PortMapState;
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("r1b-map", &relay, 64, true, Arc::new(AcceptAll)).await;
    let (gateway, seen) = fake_natpmp_gateway();
    a.test_port_map_gateway(gateway, std::net::Ipv4Addr::LOCALHOST).unwrap();
    let deletes = || seen.lock().unwrap().iter().filter(|(_, lifetime, _)| *lifetime == 0).count();

    // Asked for, but not relaying: nothing.
    a.set_port_map(true).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(seen.lock().unwrap().is_empty(), "mapped while not relaying");

    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "never mapped").await;
    assert!(seen.lock().unwrap().iter().all(|(_, lifetime, _)| *lifetime == 3600));
    assert_eq!(a.relay_reachable().await.unwrap(), None, "a mapping alone is no proof (PM5)");

    // Relaying off: deleted.
    a.set_member_relay(false, 1024, true).unwrap();
    port_map_becomes(&a, |s| s == PortMapState::Off, "still mapped with relaying off").await;
    let start = Instant::now();
    while deletes() == 0 {
        assert!(start.elapsed() < Duration::from_secs(5), "no delete sent");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Relay-only: deleted, and nothing is mapped while it lasts.
    a.set_member_relay(true, 1024, true).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "not mapped again").await;
    let before = deletes();
    a.set_relay_only(true).unwrap();
    port_map_becomes(&a, |s| s == PortMapState::Off, "still mapped while relay-only").await;
    // "On" follows TCP; a UDP (QUIC) map asked in the same tick may still be
    // in flight when relay-only starts. Its grant is undone with a delete as
    // it lands (PM4), so wait until every map has its delete, per transport and port, and
    // only then require silence.
    let settled = || {
        let seen = seen.lock().unwrap();
        let mut balance = std::collections::HashMap::<(u8, u16), i32>::new();
        for (key, lifetime, _) in seen.iter() {
            *balance.entry(*key).or_default() += if *lifetime > 0 { 1 } else { -1 };
        }
        balance.values().all(|b| *b <= 0)
    };
    let start = Instant::now();
    while deletes() == before || !settled() {
        assert!(start.elapsed() < Duration::from_secs(5), "a mapping not deleted on relay-only");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let maps = seen.lock().unwrap().len();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(seen.lock().unwrap().len(), maps, "asked the router while relay-only");
    assert_eq!(a.port_map_state().await.unwrap(), PortMapState::Off);

    // Quitting or signing out (SL on #647): removed, waited for, and not
    // asked for again.
    a.set_relay_only(false).unwrap();
    port_map_becomes(&a, |s| matches!(s, PortMapState::On { .. }), "not mapped again").await;
    let before = deletes();
    a.close_port_map().await.unwrap();
    assert!(deletes() > before, "close_port_map returned before the delete");
    let maps = seen.lock().unwrap().len();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(seen.lock().unwrap().len(), maps, "asked the router again after closing");
    assert_eq!(a.port_map_state().await.unwrap(), PortMapState::Off);
    a.shutdown().await.unwrap();
}

/// RR2: a relay-only node never asks, never serves, and never offers itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_only_node_never_becomes_a_relay() {
    let (relay, _relay) = voice_relay();
    let listen: Multiaddr = "/ip4/127.0.0.1/tcp/0".parse().unwrap();
    let (a, _ea) = bound_node_on_events("r1-ro-a", &relay, 58, true, Arc::new(AcceptAll), listen.clone(), vec![], true).await;
    let (b, _eb) = bound_node_events("r1-ro-b", &relay, 59, true, Arc::new(AcceptAll)).await;
    a.test_local_dialback().unwrap();
    b.test_local_dialback().unwrap();
    a.set_member_relay(true, 1024, true).unwrap();
    voice_meet(&a, &b, voice_id(58), voice_id(59), false).await;
    assert_eq!(reachable_within(&a, Duration::from_secs(10)).await, None, "relay-only asked or was confirmed");
    assert!(!b.test_relay_offers().await.unwrap().contains(&a.peer_id()));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// Required update (#577 RU1): a quiet node signs, syncs and serves nothing
/// for the rest of the process. It drops its member peers, closes any new
/// connection at once (so a reachable quiet node answers nothing), and
/// appends nothing of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_node_takes_and_serves_nothing() {
    let (relay, _relay) = voice_relay();
    let a = bound_node("quiet-a", &relay, 60, true, Arc::new(AcceptAll)).await;
    let b = bound_node("quiet-b", &relay, 61, true, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(60), voice_id(61), false).await;
    a.set_quiet().unwrap();
    let start = Instant::now();
    while a.peers().await.unwrap().contains(&b.peer_id()) {
        assert!(start.elapsed() < Duration::from_secs(20), "the quiet node kept its member peer");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // B keeps trying (discovery, pulls): nothing sticks.
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(!a.peers().await.unwrap().contains(&b.peer_id()), "a quiet node took a connection");
    assert!(a.append(messages(1).remove(0)).await.is_err(), "a quiet node appended a record");
    // Nothing signed goes to the relay's mailboxes, or to a member (SL on #593).
    assert!(a.put_backup(vec![1; 64]).await.is_err(), "a quiet node put a backup");
    assert!(a.put_notice(vec![1; 64]).await.is_err(), "a quiet node put a notice");
    assert!(a.report_send(voice_id(61), vec![1; 64]).await.is_err(), "a quiet node sent a report");
    // A record B writes never reaches A.
    b.append(messages(2).remove(0)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let log = log_name(test_server().0, Scope::Channel(test_server().1));
    assert!(a.heads(&log).await.unwrap_or_default().is_empty(), "a quiet node took a record");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// G-29: `/mvs/typing/1` between members through the relay, with its own
/// caps (a burst of 3, then one every 2 s), never arriving as voice; a
/// non-member's is dropped and none go to one; 512 bytes at most.
#[tokio::test(flavor = "multi_thread")]
async fn typing_signals_go_between_members_with_their_own_caps() {
    let (relay, _relay) = voice_relay();
    let gate = Refusing::default();
    let (a, _ea) = bound_node_events("typing-a", &relay, 27, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("typing-b", &relay, 28, false, Arc::new(gate.clone())).await;
    voice_meet(&a, &b, voice_id(27), voice_id(28), false).await;

    let start = Instant::now();
    for n in 0..10u8 {
        a.typing_send(voice_id(28), vec![n; MAX_TYPING_BLOB]).await.unwrap();
    }
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, eb.recv()).await {
        match event {
            NodeEvent::TypingSignal { from, bytes } => got.push((from, bytes)),
            NodeEvent::VoiceSignal { .. } => panic!("typing arrived as voice"),
            _ => {}
        }
    }
    let allowed = 3 + (start.elapsed().as_secs_f64() / 2.0).ceil() as usize;
    assert!(got.len() >= 3 && got.len() <= allowed, "{} arrived, {allowed} allowed", got.len());
    assert!(got.iter().all(|(from, bytes)| *from == voice_id(27) && bytes.len() == MAX_TYPING_BLOB));
    assert_eq!(a.typing_send(voice_id(28), vec![0; MAX_TYPING_BLOB + 1]).await, Err(TypingError::TooLarge));
    assert_eq!(a.typing_send(voice_id(99), b"x".to_vec()).await, Err(TypingError::NotMember));

    // Not a member to B: dropped there, and B sends it none.
    gate.set(voice_id(27), true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    a.typing_send(voice_id(28), b"from a non-member".to_vec()).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, eb.recv()).await {
        assert!(!matches!(event, NodeEvent::TypingSignal { .. }), "a non-member's typing arrived");
    }
    assert_eq!(b.typing_send(voice_id(27), b"to a non-member".to_vec()).await, Err(TypingError::NotMember));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}


/// G-48: report boxes go between members over `/mvs/report/1`, acked only
/// once they arrive, with their own caps (a burst of 3, then one every
/// 10 s), never as voice or typing; a non-member's is dropped unanswered
/// (so never acked) and none go to one; 20 KiB at most.
#[tokio::test(flavor = "multi_thread")]
async fn report_boxes_go_between_members_acked_with_their_own_caps() {
    let (relay, _relay) = voice_relay();
    let gate = Refusing::default();
    let (a, _ea) = bound_node_events("report-a", &relay, 32, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("report-b", &relay, 33, false, Arc::new(gate.clone())).await;
    voice_meet(&a, &b, voice_id(32), voice_id(33), false).await;

    // Five at once: the burst of 3 is acked; past it, a box is dropped
    // unanswered and times out unacked (a token comes back only every 10 s).
    let start = Instant::now();
    let sends = (0..5u8).map(|n| a.report_send(voice_id(33), vec![n; MAX_REPORT_BLOB]));
    let results = futures::future::join_all(sends).await;
    let acked = results.iter().filter(|r| r.is_ok()).count();
    let allowed = 3 + (start.elapsed().as_secs_f64() / 10.0).floor() as usize;
    assert!(acked >= 3 && acked <= allowed.min(4), "{acked} acked, {allowed} allowed");
    assert!(results.iter().all(|r| matches!(r, Ok(()) | Err(ReportError::NotAcked))), "{results:?}");
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, eb.recv()).await {
        match event {
            NodeEvent::ReportBox { from, bytes } => got.push((from, bytes)),
            NodeEvent::VoiceSignal { .. } | NodeEvent::TypingSignal { .. } => panic!("a report arrived as voice or typing"),
            _ => {}
        }
    }
    assert_eq!(got.len(), acked, "exactly the acked ones arrived");
    assert!(got.iter().all(|(from, bytes)| *from == voice_id(32) && bytes.len() == MAX_REPORT_BLOB));
    assert_eq!(a.report_send(voice_id(33), vec![0; MAX_REPORT_BLOB + 1]).await, Err(ReportError::TooLarge));
    assert_eq!(a.report_send(voice_id(99), b"x".to_vec()).await, Err(ReportError::NotMember));

    // Not a member to B: dropped unanswered there, and B sends it none.
    gate.set(voice_id(32), true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(a.report_send(voice_id(33), b"from a non-member".to_vec()).await, Err(ReportError::NotAcked));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, eb.recv()).await {
        assert!(!matches!(event, NodeEvent::ReportBox { .. }), "a non-member's report arrived");
    }
    assert_eq!(b.report_send(voice_id(32), b"to a non-member".to_vec()).await, Err(ReportError::NotMember));
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// G-48 (the Tech Lead's #515 review): with a report sink, a box is acked
/// only once it is in the sink. A stalled receiver (a full sink nobody
/// drains) leaves boxes unacked, so the sender's outbox keeps them; once it
/// drains, the next one is acked. Nothing acked is ever lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_report_inbox_never_acks() {
    let (relay, _relay) = voice_relay();
    let (a, _ea) = bound_node_events("report-stall-a", &relay, 34, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("report-stall-b", &relay, 35, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(34), voice_id(35), false).await;
    let (sink, inbox) = std::sync::mpsc::sync_channel(1);
    b.set_report_sink(sink).unwrap();

    assert_eq!(a.report_send(voice_id(35), b"first".to_vec()).await, Ok(()), "room for one");
    assert_eq!(
        a.report_send(voice_id(35), b"second".to_vec()).await,
        Err(ReportError::NotAcked),
        "the inbox is full: not acked, so the sender keeps it"
    );
    assert_eq!(inbox.try_recv().unwrap(), (voice_id(34), b"first".to_vec()));
    assert!(inbox.try_recv().is_err(), "the unacked box never went in");
    // Drained: acked again (a token is back after 10 s).
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(a.report_send(voice_id(35), b"third".to_vec()).await, Ok(()));
    assert_eq!(inbox.try_recv().unwrap().1, b"third".to_vec());
    // With a sink, boxes never travel the event stream.
    while let Ok(event) = eb.try_recv() {
        assert!(!matches!(event, NodeEvent::ReportBox { .. }));
    }
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}
/// T8-02 piece 3: a member's invite publication reaches the other members
/// (`/mvs/invite-pub/1`), also one that binds later; anyone, a stranger
/// with no server secret included, can ask for its envelope handle
/// (`/mvs/invite/1`) and gets it, or the same empty answer for a handle
/// nobody serves or one that was dropped.
#[tokio::test(flavor = "multi_thread")]
async fn invite_publications_reach_members_and_answer_anyone() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits, true);
    let server = test_server().0;
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());

    let (a, _a_events) = bound_node_events("invite-a", &relay, 21, false, Arc::new(AcceptAll)).await;
    let (b, mut b_events) = bound_node_events("invite-b", &relay, 22, false, Arc::new(AcceptAll)).await;
    let start = Instant::now();
    while !a.presence(server).await.unwrap().online.contains(&id(22)) {
        assert!(start.elapsed() < Duration::from_secs(60), "the members never bound");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Served and announced: B, a member, gets it as an event.
    let (handle, publication) = ([0xab; 32], vec![0x5a; 300]);
    assert!(a.serve_invite(server, handle, publication.clone(), true).await.unwrap());
    let got = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(NodeEvent::InvitePublication { server: s, from, bytes }) = b_events.recv().await {
                return (s, from, bytes);
            }
        }
    })
    .await
    .expect("B never got the publication");
    assert_eq!(got, (server, id(21), publication.clone()));
    // First wins; over the size cap, empty, or a server we don't hold: refused.
    assert!(!a.serve_invite(server, handle, vec![1; 10], false).await.unwrap());
    assert!(!a.serve_invite(server, [1; 32], vec![1; sync::MAX_INVITE_PUBLICATION + 1], false).await.unwrap());
    assert!(!a.serve_invite(server, [1; 32], vec![], false).await.unwrap());
    assert!(!a.serve_invite(ServerId::from_bytes([3; 32]), [1; 32], vec![1; 10], false).await.unwrap());

    // A member that binds later catches up, unannounced.
    let (c, mut c_events) = bound_node_events("invite-c", &relay, 23, false, Arc::new(AcceptAll)).await;
    let got = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(NodeEvent::InvitePublication { bytes, .. }) = c_events.recv().await {
                return bytes;
            }
        }
    })
    .await
    .expect("a late member never caught up");
    assert_eq!(got, publication);

    // A stranger (no secret, not bound) asks by handle.
    let (stranger, _) = node_lan("invite-stranger", &relay, false).await;
    let start = Instant::now();
    loop {
        let answers = stranger.fetch_invite(handle).await.unwrap();
        if answers.contains(&publication) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "the stranger never got the envelope");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(stranger.fetch_invite([0xcd; 32]).await.unwrap().is_empty(), "nobody serves that handle");
    a.drop_invite(handle).unwrap();
    b.drop_invite(handle).unwrap();
    c.drop_invite(handle).unwrap();
    assert!(!stranger.fetch_invite(handle).await.unwrap().contains(&publication), "served after it was dropped");

    for node in [a, b, c, stranger] {
        node.shutdown().await.unwrap();
    }
}

/// The QUIC punch: as above, but both peers listen on QUIC only and also
/// reach the relay over QUIC (a bootstrap address, as devops' config lists
/// it), so identify observes their QUIC address. A TCP candidate has nobody
/// listening behind it, so going direct means a QUIC punch. QUIC dials leave
/// from the listening socket, which is what makes this work on Windows too;
/// a clean relayed fallback is still accepted there (CI runners' loopback
/// firewall), as for TCP.
#[tokio::test(flavor = "multi_thread")]
async fn members_hole_punch_over_quic_or_stay_relayed() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sync=debug,libp2p_dcutr=debug")
        .with_test_writer()
        .try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let relay_key = identity::Keypair::generate_ed25519();
    let relay_peer = PeerId::from(relay_key.public());
    let port = free_port();
    let _relay = start_relay_counting(relay_key, port, Arc::default(), true);
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{relay_peer}").parse().unwrap();
    let relay_quic: Multiaddr =
        format!("/ip4/127.0.0.1/udp/{}/quic-v1/p2p/{relay_peer}", relay_quic_port(port)).parse().unwrap();
    let quic = || "/ip4/127.0.0.1/udp/0/quic-v1".parse::<Multiaddr>().unwrap();
    let a = bound_node_on("quic-punch-a", &relay, 13, true, Arc::new(AcceptAll), quic(), vec![relay_quic.clone()]).await;
    let b = bound_node_on("quic-punch-b", &relay, 14, true, Arc::new(AcceptAll), quic(), vec![relay_quic]).await;
    // No F2 dial from either side: only a hole punch can go direct.
    a.test_no_direct_dials().unwrap();
    b.test_no_direct_dials().unwrap();
    let start = Instant::now();
    let punched = loop {
        let (sa, sb) = (a.presence(test_server().0).await.unwrap(), b.presence(test_server().0).await.unwrap());
        if sa.direct.contains(&id(14)) && sb.direct.contains(&id(13)) {
            break true;
        }
        if start.elapsed() >= Duration::from_secs(60) {
            assert!(cfg!(windows), "never punched over QUIC: A sees {sa:?}, B sees {sb:?}");
            assert!(
                sa.online.contains(&id(14)) && sb.online.contains(&id(13)),
                "a failed punch dropped the link: A sees {sa:?}, B sees {sb:?}"
            );
            break false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if punched {
        assert_eq!(a.direct_peers().await.unwrap(), vec![b.peer_id()]);
        eprintln!("punched over QUIC in {:?}", start.elapsed());
    } else {
        assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "a failed punch closed the relayed connection");
    }
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// QUIC listens on the TCP port (#200: one rule, one NAT mapping) and goes
/// with TCP while relay-only; a non-member or a relay-only peer never goes
/// direct over QUIC, even with the relay's QUIC address to learn its own.
#[tokio::test(flavor = "multi_thread")]
async fn quic_follows_tcp_and_punches_only_members_off_relay_only() {
    use libp2p::multiaddr::Protocol;
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    struct Nobody;
    impl ReadGate for Nobody {
        fn may_read(&self, _: &records::PublicKey, _: &ControlLog<'_>) -> bool {
            false
        }
    }
    let start_relay_here = || {
        let relay_key = identity::Keypair::generate_ed25519();
        let peer = PeerId::from(relay_key.public());
        let port = free_port();
        let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let handle = start_relay_counting(relay_key, port, circuits.clone(), true);
        let tcp: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer}").parse().unwrap();
        let quic: Multiaddr = format!("/ip4/127.0.0.1/udp/{}/quic-v1/p2p/{peer}", relay_quic_port(port)).parse().unwrap();
        (handle, circuits, tcp, quic)
    };
    let ports = |addrs: &[Multiaddr]| {
        let (mut tcp, mut udp) = (None, None);
        for a in addrs.iter().filter(|a| !a.iter().any(|p| p == Protocol::P2pCircuit)) {
            for p in a.iter() {
                match p {
                    Protocol::Tcp(port) => tcp = Some(port),
                    Protocol::Udp(port) if a.iter().any(|p| p == Protocol::QuicV1) => udp = Some(port),
                    _ => {}
                }
            }
        }
        (tcp, udp)
    };
    let direct_listening = |addrs: &[Multiaddr]| addrs.iter().any(|a| !a.iter().any(|p| p == Protocol::P2pCircuit));

    // TCP config: QUIC comes up beside it on the same port; relay-only drops
    // both, and turning it off brings both back.
    let (_relay, _, relay, _) = start_relay_here();
    let a = bound_node("quic-port-a", &relay, 15, true, Arc::new(AcceptAll)).await;
    let (tcp, udp) = wait_ports(&a, ports).await;
    assert_same_port_or_taken(tcp, udp, "at start");
    a.set_relay_only(true).unwrap();
    let start = Instant::now();
    while direct_listening(&a.listen_addrs().await.unwrap()) {
        assert!(start.elapsed() < Duration::from_secs(10), "relay only, yet listening directly");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    a.set_relay_only(false).unwrap();
    let (tcp2, udp2) = wait_ports(&a, ports).await;
    // (On a first run TCP may take a new random port here; QUIC follows it.)
    assert_same_port_or_taken(tcp2, udp2, "after relay-only");
    a.shutdown().await.unwrap();

    // QUIC-only peers that learn their QUIC address from the relay: neither
    // non-members nor a relay-only member go direct.
    let quic = || "/ip4/127.0.0.1/udp/0/quic-v1".parse::<Multiaddr>().unwrap();
    for case in ["non-member", "relay-only"] {
        let (_relay, circuits, relay, relay_quic) = start_relay_here();
        let gate = || -> Arc<dyn ReadGate> { if case == "non-member" { Arc::new(Nobody) } else { Arc::new(AcceptAll) } };
        let a = bound_node_on(&format!("quic-{case}-a"), &relay, 16, true, gate(), quic(), vec![relay_quic.clone()]).await;
        if case == "relay-only" {
            a.set_relay_only(true).unwrap();
        }
        let b = bound_node_on(&format!("quic-{case}-b"), &relay, 17, true, gate(), quic(), vec![relay_quic]).await;
        // Only a punch could go direct.
        a.test_no_direct_dials().unwrap();
        b.test_no_direct_dials().unwrap();
        let ids = [a.peer_id(), b.peer_id()];
        let start = Instant::now();
        while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
            assert!(start.elapsed() < Duration::from_secs(30), "{case}: never met through the relay");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(
            a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(),
            "{case}: punched over QUIC"
        );
        assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "{case}: the relayed connection went");
        if case == "relay-only" {
            let listening = a.listen_addrs().await.unwrap();
            assert!(!direct_listening(&listening), "relay only, yet listening directly: {listening:?}");
        }
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }
}

/// The TCP and QUIC ports `node` listens on directly, once it has both.
/// QUIC listens on the TCP port number when that UDP port is free. On
/// Windows a random TCP port can fall in a UDP range the OS reserves (or
/// another process holds it): then QUIC takes another port, by design. So a
/// different port passes only if the TCP port can't be bound for UDP now
/// (the CI flake on #408's run).
fn assert_same_port_or_taken(tcp: u16, udp: u16, when: &str) {
    if tcp != udp {
        let free = std::net::UdpSocket::bind(("127.0.0.1", tcp)).is_ok();
        assert!(!free, "QUIC on port {udp}, not on the free TCP port {tcp} ({when})");
    }
}

async fn wait_ports(node: &Node, ports: impl Fn(&[Multiaddr]) -> (Option<u16>, Option<u16>)) -> (u16, u16) {
    let start = Instant::now();
    loop {
        let addrs = node.listen_addrs().await.unwrap();
        if let (Some(tcp), Some(udp)) = ports(&addrs) {
            return (tcp, udp);
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no QUIC listener beside TCP: {addrs:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// GAP-6r: relay-only from the start (`NodeConfig::relay_only`) never listens
/// directly, never dials its bootstrap addresses and never goes direct; and
/// turning relay-only on closes direct connections already open, the peers
/// staying connected through the relay.
#[tokio::test(flavor = "multi_thread")]
async fn relay_only_from_start_never_goes_direct_and_turning_it_on_closes_direct_links() {
    use libp2p::multiaddr::Protocol;
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let only_circuits = |addrs: &[Multiaddr]| addrs.iter().all(|a| a.iter().any(|p| p == Protocol::P2pCircuit));
    let relay_here = || {
        let relay_key = identity::Keypair::generate_ed25519();
        let port = free_port();
        let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
        let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let handle = start_relay_counting(relay_key, port, circuits.clone(), true);
        (handle, circuits, relay)
    };

    // From the start: a bootstrap address that counts every connection to it.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    probe.set_nonblocking(true).unwrap();
    let bootstrap: Multiaddr =
        format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", probe.local_addr().unwrap().port(), PeerId::random()).parse().unwrap();
    let (_relay, circuits, relay) = relay_here();
    let tcp = || "/ip4/127.0.0.1/tcp/0".parse::<Multiaddr>().unwrap();
    let (a, _) = bound_node_on_events("ro-start-a", &relay, 30, true, Arc::new(AcceptAll), tcp(), vec![bootstrap], true).await;
    let listening = a.listen_addrs().await.unwrap();
    assert!(only_circuits(&listening), "relay only from the start, yet listening directly: {listening:?}");
    // B is a member with LAN allowed, so it reports its direct (loopback)
    // address to A. A relay-only A must never dial it: closing such a
    // connection on arrival would be too late to hide A's IP from B. B's
    // events show any direct connection from A, outbound or inbound.
    let (b, mut b_events) = bound_node_events("ro-start-b", &relay, 31, true, Arc::new(AcceptAll)).await;
    let a_peer = a.peer_id();
    let saw_direct = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = {
        let saw_direct = saw_direct.clone();
        tokio::spawn(async move {
            while let Some(event) = b_events.recv().await {
                if matches!(event, NodeEvent::Link { peer, direct: true } if peer == a_peer) {
                    saw_direct.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        })
    };
    let ids = [a.peer_id(), b.peer_id()];
    let start = Instant::now();
    while !circuits.lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)) {
        assert!(start.elapsed() < Duration::from_secs(30), "relay-only peer never met through the relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(), "went direct");
    assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "not connected through the relay");
    let seen = a.presence(test_server().0).await.unwrap();
    assert!(seen.online.contains(&id(31)) && seen.direct.is_empty(), "{seen:?}");
    let listening = a.listen_addrs().await.unwrap();
    assert!(only_circuits(&listening), "relay only, yet listening directly: {listening:?}");
    let mut dialled = 0;
    while probe.accept().is_ok() {
        dialled += 1;
    }
    assert_eq!(dialled, 0, "a relay-only node dialled its bootstrap address");
    assert!(!saw_direct.load(std::sync::atomic::Ordering::SeqCst), "B saw a direct connection from the relay-only A");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
    watch.abort();

    // Turned on later: two members on one LAN go direct, then relay-only on
    // one side closes that link and both stay connected through the relay.
    let (_relay, _, relay) = relay_here();
    let a = bound_node("ro-switch-a", &relay, 32, true, Arc::new(AcceptAll)).await;
    let b = bound_node("ro-switch-b", &relay, 33, true, Arc::new(AcceptAll)).await;
    let start = Instant::now();
    while a.direct_peers().await.unwrap() != vec![b.peer_id()] {
        assert!(start.elapsed() < Duration::from_secs(60), "never went direct on one LAN");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    a.set_relay_only(true).unwrap();
    let start = Instant::now();
    loop {
        let (da, db) = (a.direct_peers().await.unwrap(), b.direct_peers().await.unwrap());
        let seen = a.presence(test_server().0).await.unwrap();
        if da.is_empty() && db.is_empty() && a.peers().await.unwrap() == vec![b.peer_id()] && seen.online.contains(&id(33)) && seen.direct.is_empty() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "still direct or not relayed: A direct {da:?}, B direct {db:?}, A sees {seen:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // And it stays that way: B's F2 dial finds no listener, a late direct
    // connection is closed on arrival.
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(a.direct_peers().await.unwrap().is_empty() && b.direct_peers().await.unwrap().is_empty(), "went direct again");
    assert_eq!(a.peers().await.unwrap(), vec![b.peer_id()], "the relayed link went");
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

/// A server-list backup as the api makes it (`api::backup`): the header,
/// an opaque body, and the write key's signature. `seed` makes the key.
fn backup_blob(seed: u8, version: u64) -> ([u8; 32], Vec<u8>) {
    use ed25519_dalek::Signer;
    let w = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let w_pub = w.verifying_key().to_bytes();
    let tag = blake3::derive_key("mvs/backup-tag/v1", &w_pub);
    let mut blob = b"mvsb1".to_vec();
    blob.extend_from_slice(&tag);
    blob.extend_from_slice(&w_pub);
    blob.extend_from_slice(&version.to_le_bytes());
    blob.extend_from_slice(&[7; 24]);
    blob.extend_from_slice(&[9; 4096 + 16]);
    let sig = w.sign(&blob).to_bytes();
    blob.extend_from_slice(&sig);
    (tag, blob)
}

/// G-91 (restore phase A): my device keeps my backup and announces it; my
/// other device (the same identity) gets a copy and keeps it after the
/// first goes; a fresh device with no server secret finds it by its tag
/// (connected peers and the tag's DHT providers) and gets it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_device_gets_the_backup_back_by_its_tag() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits, true);
    let server = test_server().0;
    let me = records::PublicKey::from_bytes(SigningKey::from_bytes(&[41; 32]).verifying_key().to_bytes());

    // Two devices of one identity (the same binder key), on one server.
    let a = bound_node("backup-a", &relay, 41, false, Arc::new(AcceptAll)).await;
    let a2 = bound_node("backup-a2", &relay, 41, false, Arc::new(AcceptAll)).await;
    // (Presence never lists my own identity: wait for the connection.)
    let start = Instant::now();
    while !a.peers().await.unwrap().contains(&a2.peer_id()) {
        assert!(start.elapsed() < Duration::from_secs(60), "my devices never met");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = (server, me);
    let (tag, blob) = backup_blob(5, 1);
    // A malformed blob is refused outright.
    let mut forged = blob.clone();
    forged[100] ^= 1;
    assert!(!a.put_backup(forged).await.unwrap());
    // My other device takes the copy once it has bound A (pulls carry the
    // bindings): put a few times, as the api does on each change and login
    // (well under the 12 writes an hour per tag).
    for _ in 0..6 {
        assert!(a.put_backup(blob.clone()).await.unwrap());
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    a.shutdown().await.unwrap();
    assert!(a2.fetch_backup(tag).await.unwrap().contains(&blob), "my other device didn't keep it");

    // A clean machine: no server, no secret, only the tag (from the words).
    let (fresh, _) = node_lan("backup-fresh", &relay, false).await;
    let start = Instant::now();
    loop {
        let answers = fresh.fetch_backup(tag).await.unwrap();
        if answers.contains(&blob) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(90), "the fresh device never found it");
    }
    // An unknown tag: the same empty answer.
    assert!(fresh.fetch_backup([0xee; 32]).await.unwrap().is_empty());
    for node in [a2, fresh] {
        node.shutdown().await.unwrap();
    }
}

/// A node whose events the test reads itself.
async fn node_events(name: &str, relay: &Multiaddr) -> (Node, mpsc::Receiver<NodeEvent>) {
    let dir = std::env::temp_dir().join(format!("sync-relay-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = NodeConfig {
        relay: relay.clone(),
        more_relays: vec![],
        data_dir: dir,
        logs: vec![],
        authorizer: Arc::new(AcceptAll),
        listen: "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        bootstrap: vec![],
        allow_lan: true,
        relay_only: false,
    };
    Node::start(config).await.unwrap()
}

async fn next_link_event(events: &mut mpsc::Receiver<NodeEvent>) -> sync::DeviceLinkInbound {
    let wait = async {
        loop {
            if let Some(NodeEvent::DeviceLink(inbound)) = events.recv().await {
                return inbound;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait).await.expect("no device link event")
}

/// The node's own direct TCP address, with its peer ID.
async fn direct_addr(node: &Node) -> Multiaddr {
    use libp2p::multiaddr::Protocol;
    let addr = node
        .listen_addrs()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.iter().any(|p| matches!(p, Protocol::Tcp(_))) && !a.iter().any(|p| p == Protocol::P2pCircuit))
        .expect("a direct TCP listener");
    addr.with(Protocol::P2p(node.peer_id()))
}

/// Device link: the new device is found by its code and answers one
/// signed-in device, through the relay circuit only. Direct dials either
/// way are refused while the link lives, though the same kind of dial
/// reaches a node that is no link peer; a stranger is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_link_is_found_by_its_code_and_stays_on_the_relay_circuit() {
    use sync::{device_link_rendezvous, DeviceLinkError, DeviceLinkInbound};
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let _relay = start_relay(relay_key, port);
    let (new, mut new_events) = node_events("link-new", &relay).await;
    let (old, _) = node_events("link-old", &relay).await;
    let (other, _) = node_events("link-other", &relay).await;

    let rv = device_link_rendezvous("ABCDEFGHJK");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (peer, circuit) = loop {
        if let Some(open) = new.device_link_open(rv, [7; 32]).await.unwrap() {
            break open;
        }
        assert!(Instant::now() < deadline, "the link never opened (no reservation)");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(peer, new.peer_id());
    assert!(circuit.iter().any(|p| p == libp2p::multiaddr::Protocol::P2pCircuit), "{circuit}");

    let deadline = Instant::now() + Duration::from_secs(40);
    let found = loop {
        match old.device_link_find(rv).await {
            Ok(found) => break found,
            Err(err) => assert!(Instant::now() < deadline, "the code was never found: {err:?}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(found, new.peer_id());
    assert_eq!(old.device_link_find(device_link_rendezvous("ZZZZZZZZZZ")).await, Err(DeviceLinkError::NotFound));

    assert_eq!(old.device_link_hello(found, [1; 32]).await, Ok([7; 32]));
    assert_eq!(next_link_event(&mut new_events).await, DeviceLinkInbound::Hello { e_old_pub: [1; 32] });

    // Direct dials both ways are refused; the same dial to a node that is
    // no link peer goes through (so the refusal is the link's).
    old.test_dial(direct_addr(&new).await);
    new.test_dial(direct_addr(&old).await);
    old.test_dial(direct_addr(&other).await);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !old.direct_peers().await.unwrap().contains(&other.peer_id()) {
        assert!(Instant::now() < deadline, "a plain direct dial never connected");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!old.direct_peers().await.unwrap().contains(&new.peer_id()), "the link went direct (old side)");
    assert!(!new.direct_peers().await.unwrap().contains(&old.peer_id()), "the link went direct (new side)");

    // One session: another device is refused, before and after the transfer.
    assert_eq!(other.device_link_hello(new.peer_id(), [2; 32]).await, Err(DeviceLinkError::Refused));
    assert_eq!(old.device_link_send(found, vec![9; 100]).await, Ok(()));
    assert_eq!(next_link_event(&mut new_events).await, DeviceLinkInbound::Sealed { ciphertext: vec![9; 100] });
    assert_eq!(old.device_link_send(found, vec![9; 100]).await, Err(DeviceLinkError::NotFound));
    assert!(old.peers().await.unwrap().contains(&new.peer_id()));
    assert!(!old.direct_peers().await.unwrap().contains(&new.peer_id()));

    new.device_link_close().unwrap();
    // Closed: "not found" now, not "refused" (QA, 0.4.6).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match other.device_link_hello(new.peer_id(), [3; 32]).await {
            Err(DeviceLinkError::NotFound) => break,
            got => assert!(Instant::now() < deadline, "a closed link answered {got:?}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for node in [new, old, other] {
        node.shutdown().await.unwrap();
    }
}

/// Member relays (#368 slice 2, the relaying side): a member relay takes a
/// reservation and carries a circuit for bound members only. Off, it offers
/// nothing; on, a stranger (unbound) still gets no reservation.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_relay_serves_bound_members_only() {
    use libp2p::multiaddr::Protocol;
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let _relay = start_relay(relay_key, port);
    let a = bound_node("mr-a", &relay, 21, false, Arc::new(AcceptAll)).await;
    let b = bound_node("mr-b", &relay, 22, false, Arc::new(AcceptAll)).await;
    let c = bound_node("mr-c", &relay, 23, false, Arc::new(AcceptAll)).await;
    let (stranger, _) = node_events("mr-stranger", &relay).await;
    let a_direct = direct_addr(&a).await;
    let via_a = a_direct.clone().with(Protocol::P2pCircuit);
    // R1: A serves only once a member dialled it back (loopback allowed
    // for this test only).
    for node in [&a, &b, &c] {
        node.test_local_dialback().unwrap();
        node.test_no_hole_punch().unwrap();
    }
    for node in [&b, &c, &stranger] {
        node.test_dial(a_direct.clone());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let online = a.presence(test_server().0).await.unwrap().online;
        if online.contains(&id(22)) && online.contains(&id(23)) {
            break;
        }
        assert!(Instant::now() < deadline, "the members never bound to A: {online:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Off: nobody gets a reservation.
    b.test_listen(via_a.clone());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!reserved_via(&b, &via_a).await, "a node that doesn't relay took a reservation");
    assert_eq!(a.test_member_relay_counts().await.unwrap(), (0, 0));

    // On: a member reserves (retrying while the gate opens), a stranger never.
    a.set_member_relay(true, sync::MEMBER_RELAY_DEFAULT_CAP_MB, true).unwrap();
    reachable_within(&a, Duration::from_secs(60)).await.expect("A was never dialled back");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !reserved_via(&b, &via_a).await {
        assert!(Instant::now() < deadline, "a member never reserved on the member relay");
        b.test_listen(via_a.clone());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for _ in 0..4 {
        stranger.test_listen(via_a.clone());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(!reserved_via(&stranger, &via_a).await, "a stranger reserved on a member relay");
    assert_eq!(a.test_member_relay_counts().await.unwrap().0, 1, "only the member's reservation");

    // A circuit through A from member C to member B.
    c.test_dial(via_a.clone().with(Protocol::P2p(b.peer_id())));
    let deadline = Instant::now() + Duration::from_secs(20);
    while a.test_member_relay_counts().await.unwrap().1 == 0 {
        assert!(Instant::now() < deadline, "no circuit through the member relay");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The stranger can't use it to reach B either.
    let before = a.test_member_relay_counts().await.unwrap().1;
    stranger.test_dial(via_a.clone().with(Protocol::P2p(b.peer_id())));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(a.test_member_relay_counts().await.unwrap().1, before, "a stranger got a circuit");

    for node in [a, b, c, stranger] {
        node.shutdown().await.unwrap();
    }
}

/// Whether `node` listens through the relay at `via` (holds a reservation).
async fn reserved_via(node: &Node, via: &Multiaddr) -> bool {
    let via = via.to_string();
    node.listen_addrs().await.unwrap().iter().any(|l| l.to_string().starts_with(&via))
}

/// Member relays, slice 2b (design #368 §2): while our relay is up nobody
/// uses a member relay. Once it has been down for a minute, members reserve
/// on the member relay they learned of in pull answers and meet again
/// through it; a relay-only member never does.
#[tokio::test(flavor = "multi_thread")]
async fn members_fall_back_to_a_member_relay_when_our_relay_is_down() {
    use libp2p::multiaddr::Protocol;
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let our_relay = start_relay(relay_key, port);
    let listen = || "/ip4/127.0.0.1/tcp/0".parse::<Multiaddr>().unwrap();
    let a = bound_node("fb-a", &relay, 31, true, Arc::new(AcceptAll)).await;
    let b = bound_node("fb-b", &relay, 32, true, Arc::new(AcceptAll)).await;
    b.test_no_direct_dials().unwrap();
    b.test_no_hole_punch().unwrap();
    let c = bound_node("fb-c", &relay, 33, true, Arc::new(AcceptAll)).await;
    // B and C only ever meet through a relay: no F2 dial, no hole punch,
    // from the moment each starts.
    for node in [&b, &c] {
        node.test_no_direct_dials().unwrap();
        node.test_no_hole_punch().unwrap();
    }
    let (d, _) = bound_node_on_events("fb-d", &relay, 34, true, Arc::new(AcceptAll), listen(), vec![], true).await;
    // R1: A offers itself only once a member dialled it back (loopback is
    // allowed for this test only).
    for node in [&a, &b, &c, &d] {
        node.test_local_dialback().unwrap();
    }
    a.set_member_relay(true, sync::MEMBER_RELAY_DEFAULT_CAP_MB, true).unwrap();

    // Everyone meets through our relay and binds; A's offer reaches them.
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let (sb, sc) = (b.presence(test_server().0).await.unwrap(), c.presence(test_server().0).await.unwrap());
        if sb.online.contains(&id(31)) && sb.online.contains(&id(33)) && sc.online.contains(&id(32)) {
            break;
        }
        assert!(Instant::now() < deadline, "the members never met: B sees {sb:?}, C sees {sc:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // A is confirmed reachable, and offers that address.
    let confirmed = reachable_within(&a, Duration::from_secs(90)).await.expect("A was never dialled back");
    let via_a = confirmed.with(Protocol::P2p(a.peer_id())).with(Protocol::P2pCircuit);
    // Our relay is up: nobody reserves on the member relay.
    tokio::time::sleep(Duration::from_secs(5)).await;
    for node in [&b, &c, &d] {
        assert!(!reserved_via(node, &via_a).await, "a member relay used while our relay is up");
    }

    // Our relay goes down: B and C reserve on A and meet again through it.
    assert!(!c.direct_peers().await.unwrap().contains(&b.peer_id()), "B and C went direct before our relay went down");
    our_relay.abort();
    let deadline = Instant::now() + Duration::from_secs(150);
    while !(reserved_via(&b, &via_a).await && reserved_via(&c, &via_a).await) {
        assert!(Instant::now() < deadline, "the members never reserved on the member relay");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    while !(c.peers().await.unwrap().contains(&b.peer_id()) && a.test_member_relay_counts().await.unwrap().1 > 0) {
        if Instant::now() >= deadline {
            panic!(
                "the members never met through the member relay: B={} C={} A={} D={}; C peers {:?}, C direct {:?}, B peers {:?}, A counts {:?}",
                b.peer_id(),
                c.peer_id(),
                a.peer_id(),
                d.peer_id(),
                c.peers().await.unwrap(),
                c.direct_peers().await.unwrap(),
                b.peers().await.unwrap(),
                a.test_member_relay_counts().await.unwrap()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(!c.direct_peers().await.unwrap().contains(&b.peer_id()), "B and C went direct");
    // Relay-only never uses a member relay (no member sees its IP).
    assert!(!reserved_via(&d, &via_a).await, "a relay-only member used a member relay");

    for node in [a, b, c, d] {
        node.shutdown().await.unwrap();
    }
}

/// A bound member like [`bound_node`] (LAN allowed, every member accepted),
/// in the folder `name` names: wiped first, or kept (a restart).
async fn member_in(name: &str, relay: &Multiaddr, key: u8, wipe: bool) -> (Node, std::path::PathBuf) {
    let (server, channel) = test_server();
    let dir = std::env::temp_dir().join(format!("sync-relay-{}-{name}", std::process::id()));
    if wipe {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let config = NodeConfig {
        relay: relay.clone(),
        more_relays: vec![],
        data_dir: dir.clone(),
        logs: vec![],
        authorizer: Arc::new(AcceptAll),
        listen: "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        bootstrap: vec![],
        allow_lan: true,
        relay_only: false,
    };
    let access = Access {
        binder: Some(Arc::new(SigningKey::from_bytes(&[key; 32]))),
        read_gate: Some(Arc::new(AcceptAll)),
        ..Access::default()
    };
    let (node, _events) = Node::start_with(config, access).await.unwrap();
    node.open_server(server, ServerSecret::from_bytes([42; 32])).unwrap();
    node.open_channel(server, channel).await.unwrap();
    (node, dir)
}

/// What a node remembers, read from its store.
fn remembered(dir: &std::path::Path) -> usize {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let Ok(store) = sync::Store::open_read_only(dir.join("store.db")) else { return 0 };
    store.remembered_peers(now, 3600).map(|rows| rows.len()).unwrap_or(0)
}

/// Relay-down resilience (1): two members on one LAN who met through our
/// relay remember each other's direct address. The relay goes down and one
/// of them restarts: it redials the other at the remembered address, and
/// they sync again. Turning relay-only on purges what it remembers.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_with_the_relay_down_reconnects_to_a_remembered_member() {
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let id = |n: u8| records::PublicKey::from_bytes(SigningKey::from_bytes(&[n; 32]).verifying_key().to_bytes());
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let our_relay = start_relay(relay_key, port);
    let (a, a_dir) = member_in("rem-a", &relay, 41, true).await;
    let (b, _) = member_in("rem-b", &relay, 42, true).await;
    let deadline = Instant::now() + Duration::from_secs(40);
    while !(a.presence(test_server().0).await.unwrap().online.contains(&id(42)) && remembered(&a_dir) > 0) {
        assert!(Instant::now() < deadline, "A never bound B or never remembered its address");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Our relay goes down, and A restarts in the same folder.
    our_relay.abort();
    a.shutdown().await.unwrap();
    let (a, a_dir) = member_in("rem-a", &relay, 41, false).await;
    let deadline = Instant::now() + Duration::from_secs(40);
    while !a.presence(test_server().0).await.unwrap().online.contains(&id(42)) {
        assert!(Instant::now() < deadline, "the restarted member never reached the remembered one");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(a.direct_peers().await.unwrap().contains(&b.peer_id()), "not a direct connection");
    // And they sync: a record B writes now reaches A.
    let (server, channel) = test_server();
    let log = log_name(server, Scope::Channel(channel));
    b.append(messages(1).remove(0)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while a.state(&log).await.unwrap().count < 1 {
        assert!(Instant::now() < deadline, "B's record never reached A");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Relay-only: everything remembered goes.
    a.set_relay_only(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while remembered(&a_dir) > 0 {
        assert!(Instant::now() < deadline, "relay-only kept remembered addresses");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for node in [a, b] {
        node.shutdown().await.unwrap();
    }
}

/// A notice as the core makes it (`notice-slot-spec.md`): the header, a
/// fixed-size opaque body, and the `w_n` signature. `seed` makes `w_n`.
fn notice_blob(seed: u8, at: u64) -> Vec<u8> {
    use ed25519_dalek::Signer;
    let w = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let w_pub = w.verifying_key().to_bytes();
    let mut blob = b"mvsn1".to_vec();
    blob.extend_from_slice(&sync::notice_tag(&w_pub));
    blob.extend_from_slice(&w_pub);
    blob.extend_from_slice(&at.to_le_bytes());
    blob.extend_from_slice(&[7; 24]);
    blob.extend_from_slice(&[9; sync::NOTICE_BODY]);
    let sig = w.sign(&blob).to_bytes();
    blob.extend_from_slice(&sig);
    assert_eq!(blob.len(), sync::NOTICE_LEN);
    blob
}

/// Holder notice slot, relay only: my device puts a notice, my other
/// device keeps it, and a third device of mine that never got the put
/// fetches it with a signed fetch, all over relay circuits. A fetch signed
/// by another key gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn my_other_device_fetches_a_notice_through_the_relay() {
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(relay_key.public())).parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_counting(relay_key, port, circuits, true);
    let listen: Multiaddr = "/ip4/127.0.0.1/tcp/0".parse().unwrap();
    let device = |name: &'static str| {
        let (relay, listen) = (relay.clone(), listen.clone());
        async move {
            let node = bound_node_on_events(name, &relay, 43, false, Arc::new(AcceptAll), listen, vec![], true).await.0;
            let w_n: Arc<dyn sync::NoticeSigner> = Arc::new(ed25519_dalek::SigningKey::from_bytes(&[6; 32]));
            node.set_notice_signer(Some(w_n)).unwrap();
            node
        }
    };
    let a = device("notice-a").await;
    let a2 = device("notice-a2").await;
    let start = Instant::now();
    while !a.peers().await.unwrap().contains(&a2.peer_id()) {
        assert!(start.elapsed() < Duration::from_secs(60), "my devices never met");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let notice = notice_blob(6, now);
    let mut forged = notice.clone();
    forged[100] ^= 1;
    assert!(!a.put_notice(forged).await.unwrap(), "a malformed notice is refused");
    assert!(!a.put_notice(notice[..100].to_vec()).await.unwrap(), "so is a wrong size");
    // A2 keeps it once it has bound A (at most 4 writes an hour per tag).
    for _ in 0..3 {
        assert!(a.put_notice(notice.clone()).await.unwrap());
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert!(a2.fetch_notices().await.unwrap().contains(&notice), "my other device didn't keep it");

    // A third device of mine, which never got the put, fetches it.
    let a3 = device("notice-a3").await;
    let start = Instant::now();
    loop {
        if a3.fetch_notices().await.unwrap().contains(&notice) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(90), "my third device never fetched it");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // Another key's fetch: nothing (the same empty answer as "none").
    let other: Arc<dyn sync::NoticeSigner> = Arc::new(ed25519_dalek::SigningKey::from_bytes(&[8; 32]));
    a3.set_notice_signer(Some(other)).unwrap();
    assert!(a3.fetch_notices().await.unwrap().is_empty());
    // No signer: no fetch.
    a3.set_notice_signer(None).unwrap();
    assert!(a3.fetch_notices().await.unwrap().is_empty());
    for node in [a, a2, a3] {
        node.shutdown().await.unwrap();
    }
}

/// The member-only LAN beacon (relay-down resilience, part 2): with the
/// relay unreachable and nothing remembered (fresh data folders), two
/// members of one server on one LAN find each other by beacon and connect
/// directly. Without "LAN allowed" they don't.
#[tokio::test(flavor = "multi_thread")]
async fn members_on_one_lan_find_each_other_by_beacon_with_no_relay() {
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    // A relay nobody listens on.
    let dead = free_port();
    let relay: Multiaddr =
        format!("/ip4/127.0.0.1/tcp/{dead}/p2p/{}", PeerId::from(identity::Keypair::generate_ed25519().public()))
            .parse()
            .unwrap();
    // Every interface: the beacon is dialled at its packet's source address.
    let listen: Multiaddr = "/ip4/0.0.0.0/tcp/0".parse().unwrap();
    for allow_lan in [true, false] {
        let beacon_port = free_udp_port();
        let node = |name: String, key: u8| {
            let (relay, listen) = (relay.clone(), listen.clone());
            async move {
                let gate: Arc<dyn ReadGate> = Arc::new(AcceptAll);
                let node = bound_node_on_events(&name, &relay, key, allow_lan, gate, listen, vec![], false).await.0;
                assert!(node.start_lan_beacon(beacon_port).await.unwrap(), "no beacon socket");
                node
            }
        };
        let a = node(format!("beacon-a-{allow_lan}"), 61).await;
        let b = node(format!("beacon-b-{allow_lan}"), 62).await;
        let start = Instant::now();
        let met = loop {
            if a.peers().await.unwrap().contains(&b.peer_id()) {
                break true;
            }
            if start.elapsed() > Duration::from_secs(if allow_lan { 90 } else { 40 }) {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(met, allow_lan, "LAN allowed: {allow_lan}");
        for node in [a, b] {
            node.shutdown().await.unwrap();
        }
    }
}

/// P0 on #416: the relay named by DNS (its external address and our
/// configured one both `/dns4/localhost/...`, as the live relay and QA's
/// join-matrix use): two members meet through it.
#[tokio::test(flavor = "multi_thread")]
async fn members_meet_through_a_relay_named_by_dns() {
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let relay_key = identity::Keypair::generate_ed25519();
    let port = free_port();
    let relay_id = PeerId::from(relay_key.public());
    let relay: Multiaddr = format!("/dns4/localhost/tcp/{port}/p2p/{relay_id}").parse().unwrap();
    let external: Multiaddr = format!("/dns4/localhost/tcp/{port}").parse().unwrap();
    let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _relay = start_relay_external(relay_key, port, circuits, true, external);
    let a = bound_node("dns-relay-a", &relay, 71, false, Arc::new(AcceptAll)).await;
    let b = bound_node("dns-relay-b", &relay, 72, false, Arc::new(AcceptAll)).await;
    let start = Instant::now();
    while !a.peers().await.unwrap().contains(&b.peer_id()) {
        assert!(start.elapsed() < Duration::from_secs(60), "members never met through a DNS-named relay");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for node in [a, b] {
        node.shutdown().await.unwrap();
    }
}

/// Multi-relay part B: two members, each configured with both of our
/// relays and relay-only (so every path is a relay circuit), meet; when the
/// first relay goes away they meet again through the second, with no
/// member relay involved.
#[tokio::test(flavor = "multi_thread")]
async fn members_keep_meeting_when_one_of_two_relays_dies() {
    let _ = tracing_subscriber::fmt().with_env_filter("sync=debug").with_test_writer().try_init();
    let mut relays = Vec::new();
    let mut handles = Vec::new();
    let mut counts = Vec::new();
    for _ in 0..2 {
        let key = identity::Keypair::generate_ed25519();
        let port = free_port();
        relays.push(format!("/ip4/127.0.0.1/tcp/{port}/p2p/{}", PeerId::from(key.public())).parse::<Multiaddr>().unwrap());
        let circuits = Arc::new(std::sync::Mutex::new(Vec::new()));
        handles.push(start_relay_counting(key, port, circuits.clone(), true));
        counts.push(circuits);
    }
    let member = |name: &'static str, key: u8| {
        let relays = relays.clone();
        async move {
            let (server, channel) = test_server();
            let dir = std::env::temp_dir().join(format!("sync-relay-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let config = NodeConfig {
                relay: relays[0].clone(),
                more_relays: relays[1..].to_vec(),
                data_dir: dir,
                logs: vec![],
                authorizer: Arc::new(AcceptAll),
                listen: "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
                bootstrap: vec![],
                allow_lan: false,
                relay_only: true,
            };
            let access = Access {
                binder: Some(Arc::new(SigningKey::from_bytes(&[key; 32]))),
                read_gate: Some(Arc::new(AcceptAll)),
                ..Access::default()
            };
            let (node, _events) = Node::start_with(config, access).await.unwrap();
            node.open_server(server, ServerSecret::from_bytes([42; 32])).unwrap();
            node.open_channel(server, channel).await.unwrap();
            node
        }
    };
    let a = member("multi-a", 81).await;
    let b = member("multi-b", 82).await;
    let meet = |deadline: Duration| {
        let (a, b) = (&a, &b);
        async move {
            let start = Instant::now();
            while !a.peers().await.unwrap().contains(&b.peer_id()) {
                assert!(start.elapsed() < deadline, "the members never met");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    meet(Duration::from_secs(60)).await;
    // The first relay goes away: they meet again through the second.
    handles.remove(0).abort();
    let start = Instant::now();
    while a.peers().await.unwrap().contains(&b.peer_id()) && start.elapsed() < Duration::from_secs(30) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    meet(Duration::from_secs(90)).await;
    let ids = [a.peer_id(), b.peer_id()];
    assert!(
        counts[1].lock().unwrap().iter().any(|(p, ok)| *ok && ids.contains(p)),
        "the second relay carried no circuit between them"
    );
    for node in [a, b] {
        node.shutdown().await.unwrap();
    }
}

/// Latency probe (devops' latency hunt, 2026-12-02): two bound members on
/// one relayed connection take turns appending; each delivery's time and
/// path (gossip push or pull) is printed. The relay is `MVS_PROBE_RELAY`
/// (a multiaddr with /p2p/), else an in-process one. Run by hand:
/// `cargo test -p sync --test relay -- --ignored --nocapture latency_probe`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn latency_probe_over_one_relayed_connection() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("PROBE_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let (relay, _keep) = match std::env::var("MVS_PROBE_RELAY") {
        Ok(addr) => (addr.parse::<Multiaddr>().unwrap(), None),
        Err(_) => {
            let (addr, handle) = voice_relay();
            (addr, Some(handle))
        }
    };
    let (a, mut ea) = bound_node_events("probe-a", &relay, 81, false, Arc::new(AcceptAll)).await;
    let (b, mut eb) = bound_node_events("probe-b", &relay, 82, false, Arc::new(AcceptAll)).await;
    voice_meet(&a, &b, voice_id(81), voice_id(82), false).await;
    let met = Instant::now();
    let records = messages(20);
    let mut rows = Vec::new();
    for (i, record) in records.into_iter().enumerate() {
        let (from, to, rx, dir) = if i % 2 == 0 { (&a, &b, &mut eb, "A->B") } else { (&b, &a, &mut ea, "B->A") };
        let _ = to;
        let id = record.id();
        let sent = Instant::now();
        from.append(record).await.unwrap();
        let via = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match rx.recv().await {
                    Some(NodeEvent::Stored { record, via, .. }) if record.id() == id => return via,
                    Some(_) => {}
                    None => panic!("events closed"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{dir} #{i} not delivered in 15 s"));
        let row = format!("{dir} #{i:02} t+{:>5} ms  {:>5} ms  {via:?}", met.elapsed().as_millis(), sent.elapsed().as_millis());
        eprintln!("PROBE {row}");
        rows.push(row);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    eprintln!("PROBE direct A: {:?}", a.direct_peers().await.unwrap());
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}
