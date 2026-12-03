//! In-app update through the api (B8-5), with an in-memory `UpdateSource`:
//! the commands and events of CONFORMANCE.md "Proposed: in-app update".
//! The verification itself is `updater`'s; these check it is wired in.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use api::update::{manifest_channel, next_interval, UpdateSetup, Updates, CHECK_EVERY, CHECK_JITTER};
use api::*;
use common::{Peer, World, NOW_MS};
use serde_json::{json, Value};
use updater::source::{SourceError, UpdateSource};
use updater::{
    hash_reader, Artifact, Baseline, ManifestBody, SignedManifest, SigningKey, TrustRoot, UpdateDirs, Version, APP_EXE,
    FORMAT,
};

const PLATFORM: &str = "windows-x86_64";
const NOW: u64 = NOW_MS / 1000;

fn v(s: &str) -> Version {
    s.parse().unwrap()
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

/// A zip with the app exe, as release.yml packs the unpacked app folder.
fn payload() -> (Vec<u8>, u64) {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file(APP_EXE, zip::write::SimpleFileOptions::default()).unwrap();
    w.write_all(b"new app").unwrap();
    (w.finish().unwrap().into_inner(), 7)
}

/// One published release: a signed manifest and its payload.
#[derive(Clone)]
struct Release {
    manifest: Vec<u8>,
    payload: Vec<u8>,
}

fn release(channel: &str, version: &str, signer: &SigningKey) -> Release {
    let (payload, unpacked) = payload();
    let (sha256, size) = hash_reader(Cursor::new(&payload)).unwrap();
    let mut artifacts = BTreeMap::new();
    artifacts.insert(PLATFORM.to_string(), Artifact { sha256, size, unpacked_bytes: Some(unpacked) });
    let body = ManifestBody {
        format: FORMAT,
        channel: channel.into(),
        version: v(version),
        issued_at: NOW - 60,
        expires_at: NOW + 86_400,
        artifacts,
        revoked: Default::default(),
        notes: BTreeMap::from([("en".to_string(), "Fixes".to_string()), ("he".to_string(), "תיקונים".to_string())]),
    };
    let mut m = SignedManifest::new(&body).unwrap();
    m.sign(signer);
    Release { manifest: m.to_json().into_bytes(), payload }
}

/// The update host: one release per manifest channel, and a log of which
/// channel each source was built for.
#[derive(Clone, Default)]
struct Host {
    releases: Arc<Mutex<BTreeMap<String, Release>>>,
    built_for: Arc<Mutex<Vec<String>>>,
    /// `flags.json` (slice 3b), the same for every channel here.
    flags: Arc<Mutex<Option<Vec<u8>>>>,
}

impl Host {
    fn publish(&self, r: Release, channel: &str) {
        self.releases.lock().unwrap().insert(channel.into(), r);
    }
}

/// `HttpsSource::release(channel)`'s stand-in: bound to one channel.
struct Fake {
    host: Host,
    channel: String,
}

impl UpdateSource for Fake {
    fn flags(&self) -> Result<Vec<u8>, SourceError> {
        self.host.flags.lock().unwrap().clone().ok_or(SourceError::NotFound)
    }
    fn manifest(&self, channel: &str) -> Result<Vec<u8>, SourceError> {
        assert_eq!(channel, self.channel, "a source only serves its own channel");
        let releases = self.host.releases.lock().unwrap();
        releases.get(channel).map(|r| r.manifest.clone()).ok_or(SourceError::NotFound)
    }
    fn root_updates(&self) -> Result<Vec<Vec<u8>>, SourceError> {
        Ok(vec![])
    }
    fn artifact(&self, _v: Version, _p: &str, max_len: u64, out: &mut dyn Write) -> Result<(), SourceError> {
        let releases = self.host.releases.lock().unwrap();
        let r = releases.get(&self.channel).ok_or(SourceError::NotFound)?;
        if r.payload.len() as u64 > max_len {
            return Err(SourceError::TooLarge);
        }
        out.write_all(&r.payload).map_err(|e| SourceError::Offline(e.to_string()))
    }
}

struct Install {
    dir: PathBuf,
    host: Host,
    peer: Peer,
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A core running `installed`, with updates on and the shipped root being
/// `key(1)`.
fn install(tag: &str, installed: &str) -> Install {
    let dir = std::env::temp_dir().join(format!("mvs-api-update-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("install")).unwrap();
    fs::write(dir.join("install").join(APP_EXE), b"base").unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    let host = Host::default();
    let peer = core_at(&dir, &host, installed);
    Install { dir, host, peer }
}

/// A core running `installed` in the install at `dir`.
fn core_at(dir: &std::path::Path, host: &Host, installed: &str) -> Peer {
    let dirs = UpdateDirs::new(dir.join("install"), dir.join("state"));
    let h = host.clone();
    let setup = UpdateSetup {
        dirs,
        core_data: dir.join("data"),
        platform: PLATFORM.into(),
        installed: v(installed),
        baseline: Baseline::default(),
        root: Some(TrustRoot::single(key(1).verifying_key()).unwrap()),
        source: Arc::new(move |channel| {
            h.built_for.lock().unwrap().push(channel.to_string());
            Ok(Box::new(Fake { host: h.clone(), channel: channel.into() }) as Box<dyn UpdateSource>)
        }),
    };
    let mut peer = World::new().peer();
    peer.core = peer.core.with_updates(Updates::new(setup));
    peer
}

fn call(peer: &Peer, cmd: &str) -> Result<Value, ErrorCode> {
    peer.core.handle_value(cmd, Value::Null).map_err(|e| e.code)
}

/// `update.ready` for the test release, with its Hebrew notes (no profile).
fn hebrew_ready(version: &str) -> UpdateInfo {
    UpdateInfo { version: version.into(), waiting_for_call: false, notes: Some("תיקונים".into()) }
}

fn ready_events(peer: &Peer) -> Vec<UpdateInfo> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::UpdateReady(info) => Some(info),
            _ => None,
        })
        .collect()
}

#[test]
fn a_newer_signed_version_is_offered_downloaded_and_staged() {
    let i = install("offered", "1.0.0");
    i.host.publish(release("alpha", "1.1.0", &key(1)), "alpha");

    assert_eq!(
        call(&i.peer, "checkForUpdate"),
        Ok(json!({ "status": "available", "current": "1.0.0", "available": "1.1.0", "freshness": "fresh" }))
    );
    assert_eq!(call(&i.peer, "applyUpdate"), Err(ErrorCode::NothingStaged));

    assert_eq!(call(&i.peer, "downloadUpdate"), Ok(json!({ "version": "1.1.0" })));
    // update.progress in steps while downloading, then update.ready with the
    // notes in the profile's language (none yet: Hebrew).
    let events = i.peer.events.take();
    let progress: Vec<Option<u8>> = events
        .iter()
        .filter_map(|e| match e {
            Event::UpdateProgress { version, percent } if version == "1.1.0" => Some(*percent),
            _ => None,
        })
        .collect();
    assert_eq!(progress.first(), Some(&Some(0)));
    assert_eq!(progress.last(), Some(&Some(100)));
    assert!(progress.iter().all(|p| p.is_some_and(|p| p % 25 == 0)));
    let ready: Vec<&Event> = events.iter().filter(|e| matches!(e, Event::UpdateReady(_))).collect();
    assert_eq!(ready, vec![&Event::UpdateReady(hebrew_ready("1.1.0"))]);
    assert_eq!(fs::read(i.dir.join("install/versions/1.1.0").join(APP_EXE)).unwrap(), b"new app");
    assert_eq!(call(&i.peer, "checkForUpdate").unwrap()["status"], "staged");

    // "Restart to update": main relaunches through the launcher on ok.
    assert_eq!(call(&i.peer, "applyUpdate"), Ok(json!({ "version": "1.1.0" })));
    // Still the old version running, and it was never a trial: nothing to commit.
    assert_eq!(call(&i.peer, "markHealthy"), Ok(json!({ "committed": null })));
}

#[test]
fn the_background_loop_downloads_once_the_ui_is_up() {
    let i = install("background", "1.0.0");
    i.host.publish(release("alpha", "1.1.0", &key(1)), "alpha");
    let core = &i.peer.core;
    std::thread::scope(|s| {
        let looping = s.spawn(|| core.run_update_loop());
        // The first markHealthy (UI loaded) starts the first check at once,
        // not after FIRST_CHECK_AFTER.
        assert_eq!(call(&i.peer, "markHealthy"), Ok(json!({ "committed": null })));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut seen = vec![];
        while seen.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            seen = ready_events(&i.peer);
        }
        assert_eq!(seen, vec![hebrew_ready("1.1.0")]);
        core.stop_updates();
        looping.join().unwrap();
    });
}

/// Slice 3b: the owner's signed `flags.json` turns member relays off for
/// everyone, with reason `global-off`, through the update loop only.
#[test]
fn the_signed_global_switch_turns_member_relays_off() {
    let i = install("global-off", "1.0.0");
    let mut flags = updater::flags::SignedFlags::new(&updater::flags::FlagsBody {
        v: 1,
        issued_at: NOW_MS / 1000,
        member_relay_off: true,
    })
    .unwrap();
    flags.sign(&key(1));
    *i.host.flags.lock().unwrap() = Some(flags.to_json().into_bytes());
    let reason = || call(&i.peer, "getMemberRelay").unwrap()["reason"].clone();
    assert_ne!(reason(), json!("global-off"));
    let core = &i.peer.core;
    std::thread::scope(|s| {
        let looping = s.spawn(|| core.run_update_loop());
        assert!(call(&i.peer, "markHealthy").is_ok());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while reason() != json!("global-off") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        core.stop_updates();
        looping.join().unwrap();
    });
    let now = call(&i.peer, "getMemberRelay").unwrap();
    assert_eq!((now["reason"].clone(), now["effective"].clone()), (json!("global-off"), json!(false)));
}

#[test]
fn the_trial_version_commits_and_announces_its_notes() {
    let i = install("commit", "1.0.0");
    i.host.publish(release("alpha", "1.1.0", &key(1)), "alpha");
    call(&i.peer, "downloadUpdate").unwrap();
    // Relaunch: the launcher picks the staged version as a trial.
    let dirs = UpdateDirs::new(i.dir.join("install"), i.dir.join("state"));
    let plan = updater::launcher::plan(&dirs, &i.dir.join("data"), v("1.0.0"), PLATFORM).unwrap();
    assert_eq!(plan.boot, updater::Boot::Trial(v("1.1.0")));

    let new = core_at(&i.dir, &i.host, "1.1.0");
    assert_eq!(call(&new, "markHealthy"), Ok(json!({ "committed": "1.1.0" })));
    // No profile yet: Hebrew notes, as text.
    let installed: Vec<_> = new.events.take().into_iter().filter(|e| matches!(e, Event::UpdateInstalled { .. })).collect();
    assert_eq!(installed, vec![Event::UpdateInstalled { version: "1.1.0".into(), notes: Some("תיקונים".into()) }]);
    // Once only.
    assert_eq!(call(&new, "markHealthy"), Ok(json!({ "committed": null })));
}

#[test]
fn a_bad_signature_is_rejected_and_nothing_is_staged() {
    let i = install("forged", "1.0.0");
    i.host.publish(release("alpha", "1.1.0", &key(2)), "alpha");

    assert_eq!(call(&i.peer, "checkForUpdate"), Err(ErrorCode::InvalidUpdate));
    assert_eq!(call(&i.peer, "downloadUpdate"), Err(ErrorCode::InvalidUpdate));
    assert!(ready_events(&i.peer).is_empty());
    assert!(!i.dir.join("install/versions/1.1.0").exists());
    assert_eq!(call(&i.peer, "applyUpdate"), Err(ErrorCode::NothingStaged));
}

#[test]
fn a_tampered_payload_is_rejected() {
    let i = install("tampered", "1.0.0");
    let mut r = release("alpha", "1.1.0", &key(1));
    let last = r.payload.len() - 1;
    r.payload[last] ^= 1;
    i.host.publish(r, "alpha");

    assert_eq!(call(&i.peer, "downloadUpdate"), Err(ErrorCode::InvalidUpdate));
    assert!(ready_events(&i.peer).is_empty());
    assert_eq!(call(&i.peer, "applyUpdate"), Err(ErrorCode::NothingStaged));
}

#[test]
fn a_manifest_for_another_channel_is_rejected() {
    // The beta manifest served where the stable one should be.
    let i = install("swapped", "1.0.0");
    i.host.publish(release("beta", "1.1.0", &key(1)), "alpha");
    assert_eq!(call(&i.peer, "checkForUpdate"), Err(ErrorCode::InvalidUpdate));
}

#[test]
fn beta_gets_pre_releases_and_stable_does_not() {
    let i = install("channels", "1.0.0");
    // A pre-release on beta only; stable has nothing newer than what runs.
    i.host.publish(release("alpha", "1.0.0", &key(1)), "alpha");
    i.host.publish(release("beta", "1.1.0", &key(1)), "beta");

    assert_eq!(call(&i.peer, "checkForUpdate").unwrap()["status"], "up-to-date");
    assert_eq!(call(&i.peer, "downloadUpdate"), Err(ErrorCode::NothingToDownload));

    i.peer.core.set_update_channel(UpdateChannel::Beta).unwrap();
    assert_eq!(
        call(&i.peer, "checkForUpdate").unwrap(),
        json!({ "status": "available", "current": "1.0.0", "available": "1.1.0", "freshness": "fresh" })
    );
    assert_eq!(call(&i.peer, "downloadUpdate"), Ok(json!({ "version": "1.1.0" })));

    // Each channel has its own fixed-tag release (`update-<channel>`).
    assert_eq!(*i.host.built_for.lock().unwrap(), ["alpha", "beta"]);
}

#[test]
fn switching_back_to_stable_never_downgrades() {
    // A beta user on 0.3.0 switches to stable, which is still at 0.2.5.
    let i = install("no-downgrade", "0.3.0");
    i.host.publish(release("beta", "0.3.0", &key(1)), "beta");
    i.host.publish(release("alpha", "0.2.5", &key(1)), "alpha");
    i.peer.core.set_update_channel(UpdateChannel::Beta).unwrap();
    assert_eq!(call(&i.peer, "checkForUpdate").unwrap()["status"], "up-to-date");

    i.peer.core.set_update_channel(UpdateChannel::Stable).unwrap();
    // The running version is the floor: the older stable is refused (logged
    // only), never offered, downloaded or staged.
    assert_eq!(call(&i.peer, "checkForUpdate"), Err(ErrorCode::InvalidUpdate));
    assert_eq!(call(&i.peer, "downloadUpdate"), Err(ErrorCode::InvalidUpdate));
    assert!(ready_events(&i.peer).is_empty());
    assert!(!i.dir.join("install/versions/0.2.5").exists());
    assert_eq!(call(&i.peer, "applyUpdate"), Err(ErrorCode::NothingStaged));

    // Once stable passes 0.3.0, it updates as usual.
    i.host.publish(release("alpha", "0.4.0", &key(1)), "alpha");
    assert_eq!(call(&i.peer, "checkForUpdate").unwrap()["available"], "0.4.0");
}

#[test]
fn ui_channels_map_to_manifest_channels() {
    // Closed alpha: the UI's "stable" is the `alpha` manifest (§0).
    assert_eq!(manifest_channel(UpdateChannel::Stable), "alpha");
    assert_eq!(manifest_channel(UpdateChannel::Beta), "beta");
}

#[test]
fn nothing_published_is_up_to_date_and_never_checked_is_reported() {
    let i = install("empty", "1.0.0");
    assert_eq!(
        call(&i.peer, "checkForUpdate"),
        Ok(json!({ "status": "up-to-date", "current": "1.0.0", "available": null, "freshness": "never" }))
    );
}

#[test]
fn without_an_update_root_updates_are_off() {
    let peer = World::new().peer();
    for cmd in ["checkForUpdate", "downloadUpdate", "applyUpdate", "markHealthy"] {
        assert_eq!(call(&peer, cmd), Err(ErrorCode::NotImplemented), "{cmd}");
    }
    // No loop either: it returns at once.
    peer.core.run_update_loop();
}

#[test]
fn the_loop_stops_when_asked() {
    let i = install("stop", "1.0.0");
    i.peer.core.stop_updates();
    // Returns at once instead of waiting for the first check.
    i.peer.core.run_update_loop();
}

#[test]
fn checks_are_an_hour_apart_with_five_minutes_of_jitter() {
    // Owner, 2026-11-11: a published update should show within about an hour.
    assert_eq!((CHECK_EVERY.as_secs(), CHECK_JITTER.as_secs()), (3600, 300));
    let lo = CHECK_EVERY - CHECK_JITTER;
    let hi = CHECK_EVERY + CHECK_JITTER;
    let spread: std::collections::BTreeSet<_> = (0..50).map(|_| next_interval()).collect();
    assert!(spread.iter().all(|d| *d >= lo && *d <= hi));
    assert!(spread.len() > 1, "jittered");
}

#[test]
fn update_error_codes_and_events_match_conformance() {
    let codes = [
        (ErrorCode::Offline, "offline"),
        (ErrorCode::InvalidUpdate, "invalid-update"),
        (ErrorCode::CheckClock, "check-clock"),
        (ErrorCode::NothingToDownload, "nothing-to-download"),
        (ErrorCode::NothingStaged, "nothing-staged"),
        (ErrorCode::DiskFull, "disk-full"),
    ];
    for (code, text) in codes {
        assert_eq!(serde_json::to_value(code).unwrap(), json!(text));
    }
    let ready = Event::UpdateReady(UpdateInfo { version: "1.1.0".into(), waiting_for_call: false, notes: Some("Fixes".into()) });
    assert_eq!(
        serde_json::to_value(ready).unwrap(),
        json!({ "event": "update.ready", "payload": { "version": "1.1.0", "waitingForCall": false, "notes": "Fixes" } })
    );
    let progress = Event::UpdateProgress { version: "1.1.0".into(), percent: Some(25) };
    assert_eq!(
        serde_json::to_value(progress).unwrap(),
        json!({ "event": "update.progress", "payload": { "version": "1.1.0", "percent": 25 } })
    );
    let stopped = Event::UpdateProgress { version: "1.1.0".into(), percent: None };
    assert_eq!(
        serde_json::to_value(stopped).unwrap(),
        json!({ "event": "update.progress", "payload": { "version": "1.1.0", "percent": null } })
    );
    let installed = Event::UpdateInstalled { version: "1.1.0".into(), notes: Some("Fixes".into()) };
    assert_eq!(
        serde_json::to_value(installed).unwrap(),
        json!({ "event": "update.installed", "payload": { "version": "1.1.0", "notes": "Fixes" } })
    );
    let rolled = Event::UpdateRolledBack { failed: "1.1.0".into(), running: "1.0.0".into() };
    assert_eq!(
        serde_json::to_value(rolled).unwrap(),
        json!({ "event": "update.rolledBack", "payload": { "failed": "1.1.0", "running": "1.0.0" } })
    );
}

/// A 1.1.0 release whose manifest revokes `revoked` (`--require-from`).
fn required_release(channel: &str, revoked: &[&str]) -> Release {
    let (payload, unpacked) = payload();
    let (sha256, size) = hash_reader(Cursor::new(&payload)).unwrap();
    let mut artifacts = BTreeMap::new();
    artifacts.insert(PLATFORM.to_string(), Artifact { sha256, size, unpacked_bytes: Some(unpacked) });
    let body = ManifestBody {
        format: FORMAT,
        channel: channel.into(),
        version: v("1.1.0"),
        issued_at: NOW - 60,
        expires_at: NOW + 86_400,
        artifacts,
        revoked: revoked.iter().map(|r| v(r)).collect(),
        notes: BTreeMap::from([("en".to_string(), "Required".to_string())]),
    };
    let mut m = SignedManifest::new(&body).unwrap();
    m.sign(&key(1));
    Release { manifest: m.to_json().into_bytes(), payload }
}

/// `core_at`, on a shared `world`, so other peers can reach it.
fn core_in(world: &World, dir: &std::path::Path, host: &Host, installed: &str) -> Peer {
    core_with_root(world, dir, host, installed, TrustRoot::single(key(1).verifying_key()).unwrap())
}

/// `core_in`, trusting `root`.
fn core_with_root(world: &World, dir: &std::path::Path, host: &Host, installed: &str, root: TrustRoot) -> Peer {
    let dirs = UpdateDirs::new(dir.join("install"), dir.join("state"));
    let h = host.clone();
    let setup = UpdateSetup {
        dirs,
        core_data: dir.join("data"),
        platform: PLATFORM.into(),
        installed: v(installed),
        baseline: Baseline::default(),
        root: Some(root),
        source: Arc::new(move |channel| {
            Ok(Box::new(Fake { host: h.clone(), channel: channel.into() }) as Box<dyn UpdateSource>)
        }),
    };
    // The real cipher, so a message gets as far as signing.
    let mut peer = world.peer_with(
        Arc::new(identity::MemoryStore::new()),
        None,
        Arc::new(api::crypto::GroupKeysCipher::locked()),
    );
    peer.core = peer.core.with_updates(Updates::new(setup));
    peer
}

fn signed_up(peer: &Peer, name: &str) {
    let created = peer
        .core
        .create_identity(NewIdentityInput { locale: Locale::En, country: "IL".into(), birth_date: "1990-05-01".into() })
        .unwrap();
    let positions = peer.core.get_recovery_challenge().unwrap().positions;
    let answers = positions.iter().map(|p| (*p, created.words[p - 1].clone())).collect();
    assert!(peer.core.check_recovery_words(answers).unwrap().ok);
    peer.core
        .update_profile(ProfileInput { display_name: name.into(), bio: None, avatar_data_url: None, avatar_small: None, color: None })
        .unwrap();
}

fn required_events(peer: &Peer) -> Vec<Option<String>> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::UpdateRequired(r) => Some(r.version),
            _ => None,
        })
        .collect()
}

/// Required updates (§2) and RU1: a manifest revoking the running version
/// turns `updateRequired` on (once, and again after a restart). From then
/// on the core signs nothing and sends nothing: a join that arrives is
/// neither accepted nor answered with a re-key, and commands that would
/// sign are `update-required`.
#[test]
fn a_required_core_signs_and_sends_nothing() {
    let dir = std::env::temp_dir().join(format!("mvs-api-update-required-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("install")).unwrap();
    fs::write(dir.join("install").join(APP_EXE), b"base").unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    let world = World::new();
    let host = Host::default();
    let owner = core_in(&world, &dir, &host, "1.0.0");
    signed_up(&owner, "Owner");
    let server = owner.core.create_server("Old", AgeRestriction::None).unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    assert_eq!(owner.core.get_app_info().unwrap().update_required, None);

    host.publish(required_release("alpha", &["1.0.0"]), "alpha");
    owner.events.take();
    call(&owner, "checkForUpdate").unwrap();
    assert_eq!(required_events(&owner), [Some("1.1.0".to_string())], "once");
    assert_eq!(
        owner.core.get_app_info().unwrap().update_required,
        Some(UpdateRequired { version: Some("1.1.0".into()) })
    );
    let info = owner.core.handle_value("getAppInfo", Value::Null).unwrap();
    assert_eq!(info["updateRequired"], json!({ "version": "1.1.0" }));
    call(&owner, "checkForUpdate").unwrap();
    assert!(required_events(&owner).is_empty(), "not again");

    // Someone joins: their records arrive, but the owner signs nothing.
    let key_of = |id: &str| records::ServerId::from_bytes(hex::decode(id).unwrap().try_into().unwrap());
    let records_by_owner = || {
        let me = owner.core.get_identity().unwrap().unwrap().id;
        world
            .network
            .fetch(key_of(&server.id))
            .iter()
            .filter(|r| hex::encode(r.author().as_bytes()) == me)
            .count()
    };
    let before = records_by_owner();
    let guest = world.peer();
    signed_up(&guest, "Guest");
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(records_by_owner(), before, "no acceptance, re-key or rotation signed or sent");

    // Commands that would sign are refused, with nothing signed.
    let code = |r: CoreResult<ServerSummary>| r.unwrap_err().code;
    assert_eq!(code(owner.core.create_server("New", AgeRestriction::None)), ErrorCode::UpdateRequired);
    assert_eq!(owner.core.send_message(&channel, "hi", None).unwrap_err().code, ErrorCode::UpdateRequired);
    assert_eq!(records_by_owner(), before);
    assert_eq!(serde_json::to_value(ErrorCode::UpdateRequired).unwrap(), "update-required");

    // A restart keeps it, before any check.
    drop(owner);
    let again = core_in(&world, &dir, &host, "1.0.0");
    assert_eq!(
        again.core.get_app_info().unwrap().update_required,
        Some(UpdateRequired { version: Some("1.1.0".into()) })
    );
    // Running the newer version: not required.
    let newer = core_in(&world, &dir, &host, "1.1.0");
    assert_eq!(newer.core.get_app_info().unwrap().update_required, None);
    let _ = fs::remove_dir_all(&dir);
}

/// The whole chain as a release makes it (`.github/scripts/e2e-required-update.sh`
/// builds the inputs with a throwaway key: `updater keygen` and `make-root`,
/// `manifest-body.mjs --require-from`, `updater sign-manifest`). Ignored
/// unless that script hands over `MVS_E2E_MANIFEST` and `MVS_E2E_ROOT`.
#[test]
#[ignore = "run by .github/scripts/e2e-required-update.sh"]
fn required_update_end_to_end() {
    let manifest = fs::read(std::env::var("MVS_E2E_MANIFEST").expect("MVS_E2E_MANIFEST")).unwrap();
    let root_json = fs::read(std::env::var("MVS_E2E_ROOT").expect("MVS_E2E_ROOT")).unwrap();
    let root_file: updater::TrustRootFile = serde_json::from_slice(&root_json).unwrap();
    let root = TrustRoot::from_file(&root_file).unwrap();

    let dir = std::env::temp_dir().join(format!("mvs-api-update-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("install")).unwrap();
    fs::write(dir.join("install").join(APP_EXE), b"base").unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    // The manifest was signed just now: the core's clock is now too.
    let world = World::new();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    *world.clock.0.lock().unwrap() = now;
    let host = Host::default();
    host.publish(Release { manifest, payload: vec![] }, "alpha");

    // 1.0.0, revoked by the signed manifest: required, once.
    let owner = core_with_root(&world, &dir, &host, "1.0.0", root.clone());
    signed_up(&owner, "Owner");
    let server = owner.core.create_server("Old", AgeRestriction::None).unwrap();
    owner.events.take();
    call(&owner, "checkForUpdate").unwrap();
    assert_eq!(required_events(&owner), [Some("1.1.0".to_string())]);
    let info = owner.core.handle_value("getAppInfo", Value::Null).unwrap();
    assert_eq!(info["updateRequired"], json!({ "version": "1.1.0" }));

    // RU1: a join arrives; the owner signs and sends nothing.
    let id = |s: &str| records::ServerId::from_bytes(hex::decode(s).unwrap().try_into().unwrap());
    let me = owner.core.get_identity().unwrap().unwrap().id;
    let mine = || world.network.fetch(id(&server.id)).iter().filter(|r| hex::encode(r.author().as_bytes()) == me).count();
    let before = mine();
    let guest = world.peer();
    signed_up(&guest, "Guest");
    guest.core.join_server(&server.invite_link).unwrap();
    owner.core.sync_now().unwrap();
    assert_eq!(mine(), before, "nothing signed or sent while required");
    assert_eq!(owner.core.create_server("New", AgeRestriction::None).unwrap_err().code, ErrorCode::UpdateRequired);

    // A restart keeps it; the newer version clears it.
    drop(owner);
    let again = core_with_root(&world, &dir, &host, "1.0.0", root.clone());
    assert!(again.core.get_app_info().unwrap().update_required.is_some());
    let updated = core_with_root(&world, &dir, &host, "1.1.0", root);
    assert_eq!(updated.core.get_app_info().unwrap().update_required, None);
    let _ = fs::remove_dir_all(&dir);
}

/// `core_in` that keeps its data (database and secrets) across a restart,
/// as an update does.
fn lasting_core(world: &World, dir: &std::path::Path, host: &Host, installed: &str, secrets: Arc<identity::MemoryStore>) -> Peer {
    let dirs = UpdateDirs::new(dir.join("install"), dir.join("state"));
    let h = host.clone();
    let setup = UpdateSetup {
        dirs,
        core_data: dir.join("data"),
        platform: PLATFORM.into(),
        installed: v(installed),
        baseline: Baseline::default(),
        root: Some(TrustRoot::single(key(1).verifying_key()).unwrap()),
        source: Arc::new(move |channel| {
            Ok(Box::new(Fake { host: h.clone(), channel: channel.into() }) as Box<dyn UpdateSource>)
        }),
    };
    let mut peer =
        world.peer_with(secrets, Some(dir.join("core.db")), Arc::new(api::crypto::GroupKeysCipher::locked()));
    peer.core = peer.core.with_updates(Updates::new(setup));
    peer
}

/// T17-W1 with 0.7.0 required (#700 §3.1): a member still on a revoked
/// version (a 0.6.0 core follows the new secret but can't move its sync)
/// never stalls silently through a rotation. It is told `update-required`
/// and syncs nothing; once updated, it moves to the new secret and reads
/// what was sent after the rotation.
#[test]
fn a_revoked_member_is_told_to_update_through_a_rotation_and_catches_up_after() {
    let dir = std::env::temp_dir().join(format!("mvs-api-t17-required-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("install")).unwrap();
    fs::write(dir.join("install").join(APP_EXE), b"base").unwrap();
    fs::create_dir_all(dir.join("data")).unwrap();
    let world = World::new();
    let host = Host::default();
    let cipher = || Arc::new(api::crypto::GroupKeysCipher::locked());
    let owner = world.peer_with(Arc::new(identity::MemoryStore::new()), None, cipher());
    signed_up(&owner, "Owner");
    let leaver = world.peer_with(Arc::new(identity::MemoryStore::new()), None, cipher());
    signed_up(&leaver, "Leaver");
    let secrets = Arc::new(identity::MemoryStore::new());
    let old = lasting_core(&world, &dir, &host, "1.0.0", secrets.clone());
    signed_up(&old, "Old");
    let server = owner.core.create_server("Team", AgeRestriction::None).unwrap();
    let channel = owner.core.list_channels(&server.id).unwrap().remove(0).id;
    for peer in [&leaver, &old] {
        peer.core.join_server(&server.invite_link).unwrap();
    }
    for peer in [&owner, &leaver, &old, &owner] {
        peer.core.sync_now().unwrap();
    }
    let link_of = |peer: &Peer| peer.core.list_servers().unwrap().into_iter().find(|s| s.id == server.id).unwrap().invite_link;
    let first_link = link_of(&old);

    // The release that revokes the old version is out; the old core checks.
    host.publish(required_release("alpha", &["1.0.0"]), "alpha");
    old.events.take();
    call(&old, "checkForUpdate").unwrap();
    assert_eq!(required_events(&old), [Some("1.1.0".to_string())], "told, not silent");

    // A kick rotates the secret; the owner writes under it.
    let leaver_id = leaver.core.get_identity().unwrap().unwrap().id;
    owner.core.kick_member(&server.id, &leaver_id).unwrap();
    owner.core.sync_now().unwrap();
    let rotations = |kind| world.network.fetch(records::ServerId::from_bytes(hex::decode(&server.id).unwrap().try_into().unwrap())).iter().filter(|r| r.kind() == kind).count();
    assert!(rotations(records::Kind::SecretRotation) > 0, "no rotation written");
    assert_ne!(link_of(&owner), first_link, "the owner moved to the new secret");
    owner.core.send_message(&channel, "after the rotation", None).unwrap();

    // The old core syncs nothing and keeps saying it must update.
    old.core.sync_now().unwrap();
    assert_eq!(link_of(&old), first_link, "a required core moved anyway");
    assert_eq!(old.core.get_app_info().unwrap().update_required, Some(UpdateRequired { version: Some("1.1.0".into()) }));

    // Updated (same data, newer version): it follows the rotation and reads on.
    drop(old);
    let updated = lasting_core(&world, &dir, &host, "1.1.0", secrets);
    assert_eq!(updated.core.get_app_info().unwrap().update_required, None);
    updated.core.sync_now().unwrap();
    owner.core.sync_now().unwrap();
    updated.core.sync_now().unwrap();
    assert_eq!(link_of(&updated), link_of(&owner), "not on the new secret");
    let bodies: Vec<String> = updated.core.get_messages(&channel, 0, 20).unwrap().messages.into_iter().map(|m| m.body).collect();
    assert!(bodies.iter().any(|b| b == "after the rotation"), "{bodies:?}");
    drop(updated);
    let _ = fs::remove_dir_all(&dir);
}

// ---- The launch gate (docs/design/always-required-update.md §2) ------------

fn hold_events(peer: &Peer) -> Vec<Option<UpdateHold>> {
    peer.events
        .take()
        .into_iter()
        .filter_map(|e| match e {
            Event::UpdateHold { reason, .. } => Some(reason),
            _ => None,
        })
        .collect()
}

/// `wait_network_release` on another thread: Some(answer) within `ms`.
fn released_within(core: &Core, ms: u64) -> Option<bool> {
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        s.spawn(move || {
            let _ = tx.send(core.wait_network_release());
        });
        let got = rx.recv_timeout(std::time::Duration::from_millis(ms)).ok();
        if got.is_none() {
            // Unblock the waiter so the scope can end.
            core.stop_updates();
        }
        got
    })
}

/// The launch record, as if the last verified check was `ago` seconds back.
fn last_verified(i: &Install, ago: u64) {
    let json = format!(r#"{{"lastVerifiedAt":{},"highestIssuedAt":0}}"#, NOW - ago);
    fs::create_dir_all(i.dir.join("state")).unwrap();
    fs::write(i.dir.join("state").join("launch.json"), json).unwrap();
}

/// §2.1: until the launch check settles nothing is signed and the network
/// isn't released; up to date, it is, and `update.hold` says so.
#[test]
fn the_launch_check_holds_sync_until_it_settles() {
    let i = install("launch-ok", "1.0.0");
    i.host.publish(release("alpha", "1.0.0", &key(1)), "alpha");
    let core = &i.peer.core;
    assert_eq!(core.get_app_info().unwrap().update_hold, None, "nothing held before mvs-core asks");
    core.hold_for_launch_check();
    assert_eq!(core.get_app_info().unwrap().update_hold, Some(UpdateHold::Checking));
    let info = core.handle_value("getAppInfo", Value::Null).unwrap();
    assert_eq!(info["updateHold"], json!("checking"));
    assert_eq!(core.create_server("X", AgeRestriction::None).unwrap_err().code, ErrorCode::UpdateRequired);
    std::thread::scope(|s| {
        let looping = s.spawn(|| core.run_update_loop());
        assert_eq!(released_within(core, 30_000), Some(true));
        assert_eq!(core.get_app_info().unwrap().update_hold, None);
        assert_eq!(hold_events(&i.peer), [None]);
        core.stop_updates();
        looping.join().unwrap();
    });
}

/// §2.2: a failed check within 7 days of the last verified one still
/// releases sync; past them it is `unverified` until a check verifies
/// (Try again), and then it releases.
#[test]
fn a_failed_check_releases_within_the_grace_only() {
    // Nothing published: the check verifies nothing.
    let within = install("launch-within", "1.0.0");
    last_verified(&within, 6 * 86_400);
    within.peer.core.hold_for_launch_check();
    std::thread::scope(|s| {
        let looping = s.spawn(|| within.peer.core.run_update_loop());
        assert_eq!(released_within(&within.peer.core, 30_000), Some(true));
        within.peer.core.stop_updates();
        looping.join().unwrap();
    });

    let past = install("launch-past", "1.0.0");
    last_verified(&past, 8 * 86_400);
    let core = &past.peer.core;
    core.hold_for_launch_check();
    std::thread::scope(|s| {
        let looping = s.spawn(|| core.run_update_loop());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while core.get_app_info().unwrap().update_hold != Some(UpdateHold::Unverified) {
            assert!(std::time::Instant::now() < deadline, "unverified");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(hold_events(&past.peer), [Some(UpdateHold::Unverified)]);
        // Details: when the last verified check was (ms).
        let eight_days_ago = (NOW - 8 * 86_400) * 1000;
        assert_eq!(core.get_app_info().unwrap().update_last_verified_at, Some(eight_days_ago));
        let info = core.handle_value("getAppInfo", Value::Null).unwrap();
        assert_eq!(info["updateLastVerifiedAt"], json!(eight_days_ago));
        assert_eq!(core.create_server("X", AgeRestriction::None).unwrap_err().code, ErrorCode::UpdateRequired);
        // The update host is back: Try again verifies and releases.
        past.host.publish(release("alpha", "1.0.0", &key(1)), "alpha");
        call(&past.peer, "checkForUpdate").unwrap();
        // Settled before the reply (dev-ui on #707): no waiting for the loop.
        assert_eq!(core.get_app_info().unwrap().update_hold, None);
        assert_eq!(core.get_app_info().unwrap().update_last_verified_at, None);
        assert_eq!(released_within(core, 30_000), Some(true));
        assert_eq!(hold_events(&past.peer), [None]);
        core.stop_updates();
        looping.join().unwrap();
    });
}

/// SL G3: a revocation gates at once whatever the grace, and the network is
/// never released (RU1, the node never starts).
#[test]
fn a_revoked_version_is_never_released() {
    let i = install("launch-required", "1.0.0");
    last_verified(&i, 0);
    i.host.publish(required_release("alpha", &["1.0.0"]), "alpha");
    let core = &i.peer.core;
    core.hold_for_launch_check();
    std::thread::scope(|s| {
        let looping = s.spawn(|| core.run_update_loop());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while core.get_app_info().unwrap().update_required.is_none() {
            assert!(std::time::Instant::now() < deadline, "required");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(released_within(core, 300), None, "never released");
        looping.join().unwrap();
    });
}

/// A packaged build without updates: `unverified` for the whole run.
#[test]
fn a_build_that_cannot_check_is_held_for_good() {
    let peer = World::new().peer();
    peer.core.hold_unverified();
    assert_eq!(peer.core.get_app_info().unwrap().update_hold, Some(UpdateHold::Unverified));
    assert_eq!(released_within(&peer.core, 300), None);
}

#[test]
fn update_hold_matches_conformance() {
    let e = Event::UpdateHold { reason: Some(UpdateHold::Unverified), last_verified_at: Some(5_000) };
    assert_eq!(
        serde_json::to_value(e).unwrap(),
        json!({ "event": "update.hold", "payload": { "reason": "unverified", "lastVerifiedAt": 5_000 } })
    );
    let e = Event::UpdateHold { reason: None, last_verified_at: None };
    assert_eq!(
        serde_json::to_value(e).unwrap(),
        json!({ "event": "update.hold", "payload": { "reason": null, "lastVerifiedAt": null } })
    );
}

/// TL and SL (0.7.0): a birth-date correction is refused while the launch
/// check holds (`checking`, `unverified`) or an update is required, before
/// anything is written. A lower date saved there could post neither its
/// claim nor its Leaves, and nothing would re-apply it later.
#[test]
fn a_held_or_required_core_refuses_a_birth_date_correction_before_writing() {
    let world = World::new();
    let host = Host::default();
    let adults_owner = world.peer();
    signed_up(&adults_owner, "Adults owner");
    let adults = adults_owner.core.create_server("Adults", AgeRestriction::Eighteen).unwrap();
    let key_of = |id: &str| records::ServerId::from_bytes(hex::decode(id).unwrap().try_into().unwrap());
    for case in ["checking", "unverified", "required"] {
        let dir = std::env::temp_dir().join(format!("mvs-api-birthdate-held-{case}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("install")).unwrap();
        fs::write(dir.join("install").join(APP_EXE), b"base").unwrap();
        fs::create_dir_all(dir.join("data")).unwrap();
        let me = core_in(&world, &dir, &host, "1.0.0");
        signed_up(&me, case);
        me.core.join_server(&adults.invite_link).unwrap();
        for peer in [&me, &adults_owner, &me] {
            peer.core.sync_now().unwrap();
        }
        let in_adults = || me.core.list_servers().unwrap().iter().any(|s| s.id == adults.id);
        assert!(in_adults(), "{case}: joined the 18+ server");
        match case {
            "checking" => me.core.hold_for_launch_check(),
            "unverified" => me.core.hold_unverified(),
            _ => {
                host.publish(required_release("alpha", &["1.0.0"]), "alpha");
                call(&me, "checkForUpdate").unwrap();
                assert!(me.core.get_app_info().unwrap().update_required.is_some());
            }
        }
        let me_id = me.core.get_identity().unwrap().unwrap().id;
        let mine = || {
            world.network.fetch(key_of(&adults.id)).iter().filter(|r| hex::encode(r.author().as_bytes()) == me_id).count()
        };
        let identity = || serde_json::to_value(me.core.get_identity().unwrap().unwrap()).unwrap();
        let (records_before, identity_before) = (mine(), identity());

        // A lower date (now a minor) and a raise: both refused, nothing kept.
        for date in ["2010-05-01", "1980-01-01"] {
            let refused = me.core.correct_birth_date(date).unwrap_err();
            assert_eq!(refused.code, ErrorCode::UpdateRequired, "{case}: {date}");
        }
        assert_eq!(identity(), identity_before, "{case}: the profile or birth date changed");
        assert_eq!(mine(), records_before, "{case}: a claim or a Leave reached the network");
        assert!(in_adults(), "{case}: left the server anyway");
        drop(me);
        let _ = fs::remove_dir_all(&dir);
    }
}
