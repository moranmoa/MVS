//! The core as a sidecar process: JSON lines on stdin and stdout (see
//! `api::sidecar`). Logs go to stderr and never hold words, keys or text.
//!
//! Usage: `mvs-core --data-dir <dir> [--relay <multiaddr>]... [--bootstrap <multiaddr>]... [--update-root <dir>]`.
//! `--relay` is repeatable (at most `api::syncnet::MAX_RELAYS`, distinct
//! relays, in order of preference; multi-relay part A). Until sync takes
//! several, only the first is used.
//! With a relay the core syncs through `sync` (its store and node key in
//! `<dir>/sync`); without one nothing leaves this process for sync.
//! `--bootstrap` (repeatable, at most [`MAX_BOOTSTRAP`], each pinned like
//! `--relay`) is dialled directly as well: the relay's plain TCP address, so
//! identify sees our public address for hole punching. Ignored without
//! `--relay`.
//! `--update-root` (the shell passes it only in a packaged app whose root
//! checks out) turns in-app update on: HTTPS to the channel's GitHub release
//! (B8, `api::update`). Without it the core never contacts the update host.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use api::sidecar::{self, Lines};
use api::syncnet::SyncNetwork;
use api::update::{UpdateSetup, Updates};
use api::heldnet::HeldNetwork;
use api::{Config, Core, LoopbackNetwork, MemberGate, Network, Ports, SystemClock};
use identity::OsKeychain;
use updater::source::{HttpsSource, UpdateSource};
use updater::{Baseline, UpdateDirs, Version};

/// The app version, set by release.yml (`MVS_APP_VERSION`, as the launcher's
/// `MVS_BASE_VERSION`). A build without it never updates itself.
const APP_VERSION: Option<&str> = option_env!("MVS_APP_VERSION");

/// In-app update for an install at `root`, or why it stays off.
fn updates(root: PathBuf, data_dir: PathBuf) -> Result<Updates, &'static str> {
    let installed: Version =
        APP_VERSION.and_then(|v| v.parse().ok()).ok_or("this build has no MVS_APP_VERSION")?;
    if !root.is_absolute() {
        return Err("--update-root isn't absolute");
    }
    let state = UpdateDirs::default_state_dir().ok_or("no per-user state folder")?;
    Ok(Updates::new(UpdateSetup {
        dirs: UpdateDirs::new(root, state),
        core_data: data_dir,
        // As the launcher and manifest-body.mjs name it: windows-x86_64.
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        installed,
        baseline: Baseline::default(),
        root: None,
        source: Arc::new(|channel| {
            HttpsSource::release(channel).map(|s| Box::new(s) as Box<dyn UpdateSource>)
        }),
    }))
}

/// Once the node runs: voice (piece A) over sync's member-only signalling,
/// typing (G-29) and report boxes (G-48) over their own protocols, each with
/// its delivery thread (they end with the node), and the report outbox.
fn start_net_threads(core: &'static Core, net: &Arc<SyncNetwork>, voice_p2p: bool) {
    core.set_voice(net.clone());
    core.set_voice_p2p(voice_p2p);
    if let Some(media) = net.take_media() {
        std::thread::spawn(move || api::syncnet::deliver_media(media, core));
    }
    if let Some(signals) = net.take_voice() {
        std::thread::spawn(move || api::syncnet::deliver_voice(signals, core));
    }
    core.set_typing_net(net.clone());
    if let Some(signals) = net.take_typing() {
        std::thread::spawn(move || api::syncnet::deliver_typing(signals, core));
    }
    core.set_report_net(net.clone());
    if let Some(boxes) = net.take_reports() {
        std::thread::spawn(move || api::syncnet::deliver_reports(boxes, core));
    }
    // Delivery waits for acks: never on the thread that receives.
    std::thread::spawn(move || api::syncnet::run_report_outbox(core));
}

/// `--bootstrap` addresses accepted.
const MAX_BOOTSTRAP: usize = 4;

#[derive(Debug)]
struct Args {
    data_dir: PathBuf,
    relays: Vec<String>,
    bootstrap: Vec<String>,
    update_root: Option<PathBuf>,
    /// G-81: `--voice-p2p` (no value), from the shell's voiceP2p flag.
    voice_p2p: bool,
}

fn args() -> Option<Args> {
    parse(std::env::args_os().skip(1))
}

fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Args> {
    let mut data_dir = None;
    let mut relays = Vec::new();
    let mut bootstrap = Vec::new();
    let mut update_root = None;
    let mut voice_p2p = false;
    while let Some(flag) = args.next() {
        if flag.to_str()? == "--voice-p2p" {
            voice_p2p = true;
            continue;
        }
        let value = args.next()?;
        match flag.to_str()? {
            "--data-dir" if data_dir.is_none() => data_dir = Some(PathBuf::from(value)),
            "--relay" if relays.len() < api::syncnet::MAX_RELAYS => relays.push(value.into_string().ok()?),
            "--bootstrap" if bootstrap.len() < MAX_BOOTSTRAP => bootstrap.push(value.into_string().ok()?),
            "--update-root" if update_root.is_none() => update_root = Some(PathBuf::from(value)),
            _ => return None,
        }
    }
    Some(Args { data_dir: data_dir?, relays, bootstrap, update_root, voice_p2p })
}

/// What is logged without RUST_LOG (see `init_logging`).
const DEFAULT_LOG: &str = "off,mvs::join=info";

/// Logs to stderr, which the desktop captures and redacts into mvs.log:
/// RUST_LOG if set, else [`DEFAULT_LOG`] (the join steps). A bad filter is
/// reported and ignored. Our own lines never hold IPs or IDs below debug.
fn init_logging() {
    // Without RUST_LOG: the `mvs::join` target only, at info (EnvFilter matches
    // by prefix, so not all of `mvs`). These are the join
    // steps (`api::service`, target `mvs::join`), written for a user's
    // mvs.log: counts and outcomes, never IDs, links, addresses or text.
    let from_env = std::env::var("RUST_LOG").ok();
    let spec = from_env.clone().unwrap_or_else(|| DEFAULT_LOG.to_owned());
    match tracing_subscriber::EnvFilter::try_new(&spec) {
        Ok(filter) => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(io::stderr)
                .with_ansi(false)
                .init();
            // Announced only for a RUST_LOG the user set; the default join
            // log stays quiet until a join.
            if from_env.is_some() {
                tracing::info!(version = env!("CARGO_PKG_VERSION"), "mvs-core: logging on");
            }
        }
        Err(_) => eprintln!("mvs-core: RUST_LOG isn't a valid filter; not logging"),
    }
}

fn main() -> ExitCode {
    init_logging();
    let Some(args) = args() else {
        eprintln!(
            "usage: mvs-core --data-dir <dir> [--relay <multiaddr>]... [--bootstrap <multiaddr>]... [--update-root <dir>]"
        );
        return ExitCode::from(2);
    };
    let dir = args.data_dir;
    // Owner-only, or the core doesn't start (fail closed, as sync does).
    if let Err(e) = sidecar::prepare_data_dir(&dir) {
        eprintln!("mvs-core: can't prepare the data dir: {e}");
        return ExitCode::FAILURE;
    }
    // A sign-out: its files go before anything opens them, only once the
    // keychain says the secret is gone. On failure stop (the shell
    // retries): never start with the old node key.
    let secret_present = match identity::Vault::new(OsKeychain::new()).state() {
        Ok(identity::VaultState::Empty) => Some(false),
        Ok(_) => Some(true),
        Err(_) => None,
    };
    match api::finish_sign_out(&dir.join("core.db"), &dir.join("sync"), secret_present) {
        Ok(true) => eprintln!("mvs-core: signed out; starting fresh"),
        Ok(false) => {}
        Err(e) => {
            eprintln!("mvs-core: can't finish the sign-out: {}", e.kind());
            return ExitCode::FAILURE;
        }
    }
    // A sign-out still pending (the keychain couldn't be read): offline, so
    // the network never starts with the old node key.
    let relays = if api::sign_out_pending(&dir.join("core.db")) {
        eprintln!("mvs-core: a sign-out is pending; starting offline");
        Vec::new()
    } else {
        args.relays
    };
    // The addresses are checked now (a bad one is a usage error), but the
    // node starts only once the launch gate releases it (see below).
    let sync_args = if relays.is_empty() {
        None
    } else {
        let relays = match api::syncnet::relay_addrs(&relays) {
            Ok(relays) => relays,
            Err(why) => {
                eprintln!("mvs-core: --relay {why}");
                return ExitCode::from(2);
            }
        };
        let mut bootstrap = Vec::new();
        for text in &args.bootstrap {
            match api::syncnet::relay_addr(text) {
                Ok(addr) => bootstrap.push(addr),
                Err(why) => {
                    eprintln!("mvs-core: --bootstrap {why}");
                    return ExitCode::from(2);
                }
            }
        }
        Some((relays, bootstrap))
    };
    // Until the node starts, the core talks to a held port: nothing leaves
    // this process (always-required-update.md §2.1).
    let held = Arc::new(HeldNetwork::new());
    let network: Arc<dyn Network> = match &sync_args {
        Some(_) => held.clone(),
        None => Arc::new(LoopbackNetwork::new()),
    };
    let out = Lines::new(io::stdout());
    let ports = Ports {
        secrets: Arc::new(OsKeychain::new()),
        network,
        events: out.clone(),
        clock: Arc::new(SystemClock),
        // Locked until the identity unlocks; service calls unlock/lock.
        cipher: Arc::new(api::crypto::GroupKeysCipher::locked()),
    };
    let config = Config {
        db_path: Some(dir.join("core.db")),
        app_version: APP_VERSION.unwrap_or(env!("CARGO_PKG_VERSION")).into(),
    };
    let mut core = match Core::open(config, ports) {
        Ok(core) => core,
        Err(e) => {
            eprintln!("mvs-core: can't open the core: {:?}", e.code);
            return ExitCode::FAILURE;
        }
    };
    match args.update_root.map(|root| updates(root, dir.clone())) {
        Some(Ok(updates)) => {
            core = core.with_updates(updates);
            // The launch gate (always-required-update.md §2.1): check first.
            core.hold_for_launch_check();
        }
        Some(Err(why)) => eprintln!("mvs-core: updates off: {why}"),
        None => {}
    }
    // A packaged build decides at build time that it checks (SL on #700):
    // one that can't (no or a bad `--update-root`) never syncs.
    if APP_VERSION.is_some() && !core.updates_on() {
        eprintln!("mvs-core: a packaged build can't check for updates; sync stays off");
        core.hold_unverified();
    }
    // Lives until the process ends: the update thread below is never
    // joined, so a download in progress can't hold up the exit.
    let core: &'static Core = Box::leak(Box::new(core));
    std::thread::spawn(|| core.run_update_loop());
    eprintln!("mvs-core: ready");
    // The node, once released, and a background sync beside the request
    // loop; it stops and is joined when stdin closes.
    let stop = AtomicBool::new(false);
    let started: std::sync::OnceLock<Arc<SyncNetwork>> = std::sync::OnceLock::new();
    let served = std::thread::scope(|scope| {
        if let Some((relays, bootstrap)) = sync_args {
            let (stop, started, held) = (&stop, &started, held.clone());
            let (sync_dir, db) = (dir.join("sync"), dir.join("core.db"));
            let voice_p2p = args.voice_p2p;
            scope.spawn(move || {
                if !core.wait_network_release() {
                    return;
                }
                // TODO(#64): a start failure (the node.key ACL) as a notice
                // the UI shows, not only this log line and an exit.
                // GAP-6r: the node starts with the stored relay-only setting.
                let net = match SyncNetwork::start_with_bootstrap(
                    relays,
                    bootstrap,
                    api::stored_relay_only(&db),
                    &sync_dir,
                    Arc::new(MemberGate::new()),
                ) {
                    Ok(net) => Arc::new(net),
                    Err(e) => {
                        eprintln!("mvs-core: sync didn't start: {e}");
                        std::process::exit(1);
                    }
                };
                let _ = started.set(net.clone());
                // B6-p: prunes past the held cap are re-done from the stubs.
                if held.attach(net.clone()) {
                    core.reprune_stubs();
                }
                start_net_threads(core, &net, voice_p2p);
                if let Some(hints) = net.take_hints() {
                    core.run_sync_loop(&hints, stop);
                }
            });
        }
        let served = sidecar::serve(core, io::BufReader::new(io::stdin()), &out);
        // Also lets a node still waiting for release give up.
        core.stop_updates();
        // Quitting (or a sign-out, which ends serving) removes the router
        // port mapping first, waited for (R1b, PM4; SL on #647).
        core.close_port_map();
        // Quitting leaves any call (its bye goes out).
        let _ = core.leave_call();
        stop.store(true, Ordering::SeqCst);
        if let Some(net) = started.get() {
            net.wake();
        }
        served
    });
    match served {
        Ok(n) => {
            eprintln!("mvs-core: stdin closed after {n} requests");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mvs-core: i/o error: {}", e.kind());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(list: &[&str]) -> Option<Args> {
        parse(list.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn bootstrap_is_repeatable_up_to_the_cap() {
        let args = parsed(&["--data-dir", "/d", "--relay", "/r", "--bootstrap", "/a", "--bootstrap", "/b"]).unwrap();
        assert_eq!(args.bootstrap, ["/a", "/b"]);
        assert_eq!(args.relays, ["/r"]);
        assert!(parsed(&["--data-dir", "/d"]).unwrap().bootstrap.is_empty());
        let mut many = vec!["--data-dir", "/d"];
        for _ in 0..=MAX_BOOTSTRAP {
            many.extend(["--bootstrap", "/a"]);
        }
        assert!(parsed(&many).is_none(), "more than {MAX_BOOTSTRAP} bootstrap addresses");
        assert!(parsed(&["--data-dir", "/d", "--bootstrap"]).is_none(), "a flag without its value");
    }

    #[test]
    fn relay_is_repeatable_up_to_the_cap_in_order() {
        assert!(parsed(&["--data-dir", "/d"]).unwrap().relays.is_empty());
        let two = parsed(&["--data-dir", "/d", "--relay", "/r1", "--relay", "/r2"]).unwrap();
        assert_eq!(two.relays, ["/r1", "/r2"]);
        let mut many = vec!["--data-dir", "/d"];
        for _ in 0..=api::syncnet::MAX_RELAYS {
            many.extend(["--relay", "/r"]);
        }
        assert!(parsed(&many).is_none(), "more than {} relays", api::syncnet::MAX_RELAYS);
    }
}
