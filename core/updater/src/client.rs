//! The `Updater` facade that `core/api` calls (B8-4). The API is frozen in
//! `docs/B8-updater-api.md`; the JSON it maps to is in
//! `core/api/CONFORMANCE.md`.
//!
//! Network and unpacking run without the state lock; every read or write
//! of state takes it, so the launcher is never kept waiting for a download.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::launch::{Grace, LaunchRecord};
use crate::launcher::{record_snapshot, LAUNCH_ATTEMPTS};
use crate::layout::{read_state_file, save_state, write_atomic, UpdateDirs, UpdateLock, APP_EXE};
use crate::flags::{newest_flags, VerifiedFlags};
use crate::manifest::notes_for;
use crate::root::{embedded_root, parse_root_fetch};
use crate::source::{SourceError, UpdateSource};
use crate::unpack::unpack_zip;
use crate::{
    store_artifact, Baseline, ClientPolicy, Decision, Error, Freshness, FreshnessProof, InstallState, SignedManifest, VerifiedManifest,
    TrustRoot, TrustRootFile, Version,
};

/// How long a facade call waits for the launcher to release the lock.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Everything the facade needs to know about this install.
#[derive(Clone, Debug)]
pub struct UpdaterConfig {
    pub dirs: UpdateDirs,
    /// The core's data folder (with `core.db`).
    pub core_data: PathBuf,
    /// e.g. `windows-x86_64`.
    pub platform: String,
    /// Manifest channel (`alpha` while the UI says "stable").
    pub channel: String,
    /// The running app version.
    pub installed: Version,
    pub baseline: Baseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    UpToDate,
    Available(Version),
    Staged(Version),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub status: CheckStatus,
    pub current: Version,
    pub freshness: Freshness,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateEvent {
    /// `update.ready`. `notes`: the staged version's signed notes in the UI
    /// language, plain text, rendered as text only.
    Ready { version: Version, waiting_for_call: bool, notes: Option<String> },
    /// `update.installed`. Plain text, rendered as text only.
    Installed { version: Version, notes: Option<String> },
    /// `update.rolledBack`
    RolledBack { failed: Version, running: Version },
}

impl UpdateEvent {
    pub fn name(&self) -> &'static str {
        match self {
            UpdateEvent::Ready { .. } => "update.ready",
            UpdateEvent::Installed { .. } => "update.installed",
            UpdateEvent::RolledBack { .. } => "update.rolledBack",
        }
    }

    /// Exactly the CONFORMANCE.md payload.
    pub fn payload(&self) -> serde_json::Value {
        match self {
            UpdateEvent::Ready { version, waiting_for_call, notes } => {
                json!({ "version": version.to_string(), "waitingForCall": waiting_for_call, "notes": notes })
            }
            UpdateEvent::Installed { version, notes } => json!({ "version": version.to_string(), "notes": notes }),
            UpdateEvent::RolledBack { failed, running } => {
                json!({ "failed": failed.to_string(), "running": running.to_string() })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloaded {
    pub version: Version,
    pub events: Vec<UpdateEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Healthy {
    pub committed: Option<Version>,
    pub events: Vec<UpdateEvent>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateError {
    Offline,
    /// Any verification failure. The detail is for the log, never the UI.
    InvalidUpdate(Error),
    CheckClock,
    NothingToDownload,
    NothingStaged,
    InCall,
    NotATrial,
    DiskFull,
    Io(String),
}

impl UpdateError {
    /// The CONFORMANCE.md error code.
    pub fn code(&self) -> &'static str {
        match self {
            UpdateError::Offline => "offline",
            UpdateError::InvalidUpdate(_) => "invalid-update",
            UpdateError::CheckClock => "check-clock",
            UpdateError::NothingToDownload => "nothing-to-download",
            UpdateError::NothingStaged => "nothing-staged",
            UpdateError::InCall | UpdateError::NotATrial => "not-allowed",
            UpdateError::DiskFull => "disk-full",
            UpdateError::Io(_) => "internal",
        }
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::InvalidUpdate(e) => write!(f, "invalid-update: {e}"),
            UpdateError::Io(e) => write!(f, "internal: {e}"),
            other => f.write_str(other.code()),
        }
    }
}

impl From<SourceError> for UpdateError {
    fn from(e: SourceError) -> Self {
        match e {
            SourceError::Offline(_) => UpdateError::Offline,
            // Too large, missing or refused files from the update host are
            // not something the user can fix: report them as invalid.
            other => UpdateError::InvalidUpdate(Error::Malformed(other.to_string())),
        }
    }
}

/// Verification errors that mean "your clock is off".
fn from_verify(e: Error) -> UpdateError {
    match e {
        Error::IssuedInFuture { .. } | Error::Expired { .. } => UpdateError::CheckClock,
        other => UpdateError::InvalidUpdate(other),
    }
}

fn io_err(e: Error) -> UpdateError {
    match e {
        Error::Io(why) => UpdateError::Io(why),
        other => UpdateError::InvalidUpdate(other),
    }
}

/// `staged-notes.json`: the staged version's signed notes.
#[derive(Serialize, Deserialize)]
struct StagedNotes {
    version: Version,
    notes: BTreeMap<String, String>,
}

pub struct Updater<S: UpdateSource> {
    cfg: UpdaterConfig,
    source: S,
    root: TrustRoot,
    /// One download at a time: two would unpack into the same
    /// `versions/<v>.partial`. In-process is enough, since only the core
    /// (a single instance) downloads; the launcher never does.
    downloading: Mutex<()>,
}

impl<S: UpdateSource> Updater<S> {
    /// Trusts `embedded_root()` (the shipped root) plus the signed chain.
    pub fn new(cfg: UpdaterConfig, source: S) -> Self {
        Updater::with_root(cfg, source, embedded_root())
    }

    /// Like `new`, starting from another root: tests and tools only, never
    /// the app.
    pub fn with_root(cfg: UpdaterConfig, source: S, root: TrustRoot) -> Self {
        Updater { cfg, source, root, downloading: Mutex::new(()) }
    }

    fn lock(&self) -> Result<UpdateLock, UpdateError> {
        UpdateLock::acquire(&self.cfg.dirs, LOCK_WAIT).map_err(io_err)
    }

    /// The state as the launcher left it. Only the launcher knows the
    /// installer's base version, so the core never re-bases: it uses the
    /// saved state as is (validated on parse), or a fresh one on the
    /// running version if there is none.
    fn load_state(&self) -> InstallState {
        read_state_file(&self.cfg.dirs.state_file())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<InstallState>(&b).ok())
            .filter(|s| s.platform() == self.cfg.platform)
            .unwrap_or_else(|| InstallState::new(self.cfg.installed, &self.cfg.platform, LAUNCH_ATTEMPTS))
    }

    fn save_state(&self, state: &InstallState) -> Result<(), UpdateError> {
        let parses = |b: &[u8]| serde_json::from_slice::<InstallState>(b).is_ok();
        save_state(&self.cfg.dirs, state.to_json().as_bytes(), parses).map_err(io_err)
    }

    fn load_policy(&self) -> ClientPolicy {
        let saved = read_state_file(&self.cfg.dirs.policy_file()).ok().flatten();
        ClientPolicy::restore(saved.as_deref(), &self.cfg.channel, self.cfg.installed, &self.cfg.baseline).0
    }

    /// The newer of the shipped root and the newest root this client has
    /// verified (`root.json`). A missing or unreadable file falls back to
    /// the shipped root, never below it.
    fn trusted_root(&self) -> TrustRoot {
        read_state_file(&self.cfg.dirs.root_file())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<TrustRootFile>(&b).ok())
            .and_then(|f| TrustRoot::from_file(&f).ok())
            .filter(|saved| saved.version() > self.root.version())
            .unwrap_or_else(|| self.root.clone())
    }

    /// The last verified global flags, if any were ever verified.
    fn kept_flags(&self) -> Option<VerifiedFlags> {
        let b = read_state_file(&self.cfg.dirs.flags_file()).ok().flatten()?;
        let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
        Some(VerifiedFlags::kept(v["issuedAt"].as_u64()?, v["memberRelayOff"].as_bool()?))
    }

    /// Fetches `flags.json`, verifies it against `root`, and keeps it only if
    /// it is newer than what is kept. Missing, unreachable or invalid: the
    /// last verified value stays.
    fn refresh_flags(&self, root: &TrustRoot, now: u64) {
        let fetched = self.source.flags().ok();
        let Ok(_lock) = self.lock() else { return };
        let kept = self.kept_flags();
        let newest = newest_flags(kept, fetched.as_deref(), root, now);
        if let Some(f) = newest.filter(|f| Some(*f) != kept) {
            let json = json!({ "issuedAt": f.issued_at(), "memberRelayOff": f.member_relay_off() });
            let _ = write_atomic(&self.cfg.dirs.flags_file(), json.to_string().as_bytes());
        }
    }

    /// The owner's global member-relay switch (slice 3b): the last verified
    /// value, false when none was ever verified.
    pub fn member_relay_off(&self) -> bool {
        self.kept_flags().is_some_and(|f| f.member_relay_off())
    }

    /// Fetches and verifies; the policy is updated on disk.
    fn fetch_verified(&self, now: u64) -> Result<(Option<VerifiedManifest>, CheckResult), UpdateError> {
        // Start from the newest root ever verified, so a source that withholds
        // the rotation files cannot take the client back to a retired key.
        let start = self.trusted_root();
        let rotations = parse_root_fetch(&self.source.root_updates()?).map_err(UpdateError::InvalidUpdate)?;
        let chain = start.update_chain(&rotations);
        if let Some(v) = chain.fork_at {
            return Err(UpdateError::InvalidUpdate(Error::InvalidTrustRoot(format!("two rotations to v{v}"))));
        }
        if chain.root.version() > start.version() {
            let _lock = self.lock()?;
            let json = serde_json::to_vec(&chain.root.to_file()).expect("root serialises");
            write_atomic(&self.cfg.dirs.root_file(), &json).map_err(io_err)?;
        }
        // Global flags (slice 3b): best effort, never fails the check.
        self.refresh_flags(&chain.root, now);
        let fetched = match self.source.manifest(&self.cfg.channel) {
            Ok(bytes) => Some(bytes),
            // Nothing published on this channel yet.
            Err(SourceError::NotFound) => None,
            Err(e) => return Err(e.into()),
        };

        let _lock = self.lock()?;
        let mut policy = self.load_policy();
        let state = self.load_state();
        let Some(bytes) = fetched else {
            return Ok((None, self.result(CheckStatus::UpToDate, &policy, now)));
        };
        let signed = SignedManifest::from_json(&bytes).map_err(from_verify)?;
        // The launch gate first (always-required-update.md §2.2, §2.4): a
        // validly signed body counts even when expired (E1), and its
        // revocations are kept whatever `accept` says next (E2).
        if let Ok(proof) = signed.verify_freshness(&chain.root, now) {
            self.note_verified(&proof, &mut policy, now)?;
        }
        let manifest = signed.verify(&chain.root, now).map_err(from_verify)?;
        let decision = policy.accept(&manifest, self.cfg.installed).map_err(from_verify)?;
        write_atomic(&self.cfg.dirs.policy_file(), policy.to_json().as_bytes()).map_err(io_err)?;
        let status = match decision {
            Decision::UpToDate => CheckStatus::UpToDate,
            Decision::Install(v) if state.trial().is_some_and(|t| t.version == v) => CheckStatus::Staged(v),
            Decision::Install(v) => CheckStatus::Available(v),
        };
        Ok((Some(manifest), self.result(status, &policy, now)))
    }

    /// The launch record, or a first-run one (written) when there is none
    /// or it can't be read. Call with the state lock held.
    fn load_launch(&self, now: u64) -> Result<LaunchRecord, UpdateError> {
        let saved = read_state_file(&self.cfg.dirs.launch_file())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<LaunchRecord>(&b).ok());
        match saved {
            Some(r) => Ok(r),
            None => {
                let r = LaunchRecord::first_run(now);
                self.save_launch(&r)?;
                Ok(r)
            }
        }
    }

    fn save_launch(&self, r: &LaunchRecord) -> Result<(), UpdateError> {
        let json = serde_json::to_vec(r).expect("the launch record serialises");
        write_atomic(&self.cfg.dirs.launch_file(), &json).map_err(io_err)
    }

    /// G1/E1 on the launch record and E2 on the policy, both written. Call
    /// with the state lock held.
    fn note_verified(&self, proof: &FreshnessProof, policy: &mut ClientPolicy, now: u64) -> Result<(), UpdateError> {
        let mut record = self.load_launch(now)?;
        if !record.note(proof, &self.cfg.channel, now) {
            return Ok(());
        }
        self.save_launch(&record)?;
        if policy.note_revoked(&proof.channel, &proof.revoked) {
            write_atomic(&self.cfg.dirs.policy_file(), policy.to_json().as_bytes()).map_err(io_err)?;
        }
        Ok(())
    }

    /// `last_verified_at` (Unix seconds) as recorded, or `None` without a
    /// record. Never writes.
    pub fn last_verified_at(&self) -> Option<u64> {
        let b = read_state_file(&self.cfg.dirs.launch_file()).ok().flatten()?;
        serde_json::from_slice::<LaunchRecord>(&b).ok().map(|r| r.last_verified_at)
    }

    /// Where this launch stands against the grace (design §2.2). Writes a
    /// first-run record when there is none, so a restart doesn't move it.
    pub fn launch_grace(&self, now: u64) -> Result<Grace, UpdateError> {
        let _lock = self.lock()?;
        Ok(self.load_launch(now)?.grace(now))
    }

    fn result(&self, status: CheckStatus, policy: &ClientPolicy, now: u64) -> CheckResult {
        CheckResult { status, current: self.cfg.installed, freshness: policy.freshness(now) }
    }

    /// A required update (`docs/design/required-update.md` §2): `Some` when
    /// an accepted manifest revoked the running version, read from
    /// `policy.json` so a restart keeps it. Inside, the newest version on
    /// offer, if one is newer, not revoked and hasn't failed its trial here
    /// (`None`: "not available yet").
    pub fn required(&self) -> Option<Option<Version>> {
        let policy = self.load_policy();
        if !policy.is_revoked(self.cfg.installed) {
            return None;
        }
        let state = self.load_state();
        Some(policy.newest().filter(|v| {
            *v > self.cfg.installed && !policy.is_revoked(*v) && !state.has_failed(*v)
        }))
    }

    /// Fetches root rotations and the channel manifest, verifies them, and
    /// updates `policy.json`. Never downloads the payload.
    pub fn check(&self, now: u64) -> Result<CheckResult, UpdateError> {
        self.fetch_verified(now).map(|(_, r)| r)
    }

    /// [`Updater::download_with`] in the default notes language, without
    /// progress.
    pub fn download(&self, now: u64) -> Result<Downloaded, UpdateError> {
        self.download_with(now, DEFAULT_NOTES_LANG, &mut |_| {})
    }

    /// `check`, then downloads, verifies, unpacks and stages the payload.
    /// Concurrent calls wait for each other (not re-entrant by design).
    ///
    /// `progress` hears the payload download in 25 % steps (`Some(0)` first,
    /// then each step reached, up to `Some(100)`), and `None` if that
    /// download then fails. `update.ready` carries the signed notes in
    /// `ui_lang` (falling back as [`notes_for`] does).
    pub fn download_with(
        &self,
        now: u64,
        ui_lang: &str,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Downloaded, UpdateError> {
        let _one_at_a_time = self.downloading.lock().unwrap_or_else(|p| p.into_inner());
        let (manifest, result) = self.fetch_verified(now)?;
        let version = match result.status {
            CheckStatus::UpToDate => return Err(UpdateError::NothingToDownload),
            CheckStatus::Staged(v) => return Ok(self.ready(v, ui_lang)),
            CheckStatus::Available(v) => v,
        };
        let mut started = false;
        let staged = self.fetch_and_stage(version, manifest, &mut |percent| {
            started = true;
            progress(Progress { version, percent: Some(percent) })
        });
        match staged {
            Ok(()) => Ok(self.ready(version, ui_lang)),
            Err(e) => {
                if started {
                    progress(Progress { version, percent: None });
                }
                Err(e)
            }
        }
    }

    /// `update.ready` for the staged `version`, with its signed notes.
    fn ready(&self, version: Version, ui_lang: &str) -> Downloaded {
        let notes = read_state_file(&self.cfg.dirs.staged_notes())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<StagedNotes>(&b).ok())
            .filter(|n| n.version == version)
            .and_then(|n| notes_for(&n.notes, ui_lang).map(str::to_string));
        Downloaded { version, events: vec![UpdateEvent::Ready { version, waiting_for_call: false, notes }] }
    }

    /// The payload of `version`: downloaded, verified, unpacked, staged.
    fn fetch_and_stage(
        &self,
        version: Version,
        manifest: Option<VerifiedManifest>,
        percent: &mut dyn FnMut(u8),
    ) -> Result<(), UpdateError> {
        // A version that failed its trial here is never fetched again; only a
        // newer one is (no restart loop on a bad required release).
        if self.load_state().has_failed(version) {
            return Err(UpdateError::NothingToDownload);
        }
        let manifest = manifest.expect("a version is available only from a manifest");
        let entry = manifest
            .body()
            .artifacts
            .get(&self.cfg.platform)
            .ok_or_else(|| UpdateError::InvalidUpdate(Error::NoArtifact(self.cfg.platform.clone())))?;

        // 1. Download into downloads/, capped at the signed size.
        let downloads = self.cfg.dirs.downloads();
        fs::create_dir_all(&downloads).map_err(|e| self.disk(e))?;
        let incoming = downloads.join(format!("{version}-{}.part", self.cfg.platform));
        let mut out = DiskWriter::create(&incoming).map_err(|e| self.disk(e))?;
        let fetched = {
            let mut counted = ProgressWriter::new(&mut out, entry.size, percent);
            self.source.artifact(version, &self.cfg.platform, entry.size, &mut counted)
        };
        let full = out.full;
        drop(out);
        if let Err(e) = fetched {
            let _ = fs::remove_file(&incoming);
            return Err(if full { UpdateError::DiskFull } else { e.into() });
        }

        // 2. Verify (hash while copying), then unpack from the verified handle.
        let file = File::open(&incoming).map_err(|e| self.disk(e))?;
        let stored = store_artifact(&manifest, &self.cfg.platform, file, &downloads);
        let _ = fs::remove_file(&incoming);
        let stored = stored.map_err(io_err)?;
        let unpacked = (|| {
            let verified = stored.open_verified()?;
            let dir = self.cfg.dirs.version_dir(version);
            if dir.exists() {
                // Left over from an earlier attempt that was never staged.
                fs::remove_dir_all(&dir)?;
            }
            unpack_zip(verified, stored.artifact(), &self.cfg.dirs.versions(), APP_EXE)
        })();
        let _ = fs::remove_file(stored.path());
        unpacked.map_err(|e| match e {
            Error::Io(why) if is_disk_full_text(&why) => UpdateError::DiskFull,
            other => io_err(other),
        })?;

        // 3. Stage, and keep the signed notes for update.installed.
        let _lock = self.lock()?;
        let mut state = self.load_state();
        state.stage(stored.artifact(), self.load_policy().revoked()).map_err(UpdateError::InvalidUpdate)?;
        self.save_state(&state)?;
        let notes = StagedNotes { version, notes: manifest.body().notes.clone() };
        let json = serde_json::to_vec(&notes).expect("notes serialise");
        write_atomic(&self.cfg.dirs.staged_notes(), &json).map_err(io_err)?;
        Ok(())
    }

    /// The user pressed "restart to update". On Ok, main relaunches through
    /// the launcher.
    pub fn apply(&self, in_call: bool) -> Result<Version, UpdateError> {
        let _lock = self.lock()?;
        let state = self.load_state();
        let Some(trial) = state.trial() else { return Err(UpdateError::NothingStaged) };
        if in_call {
            return Err(UpdateError::InCall);
        }
        Ok(trial.version)
    }

    /// The UI loaded and the core answered (main only, A2). Commits the
    /// running trial version, drops the DB snapshot and the old version's
    /// folder, and returns `update.installed` with the notes in `ui_lang`.
    pub fn mark_healthy(&self, ui_lang: &str) -> Result<Healthy, UpdateError> {
        let _lock = self.lock()?;
        let mut state = self.load_state();
        let running = self.cfg.installed;
        match state.trial() {
            Some(t) if t.version == running && t.attempts > 0 => {}
            _ if state.current() == running => return Ok(Healthy { committed: None, events: vec![] }),
            _ => return Err(UpdateError::NotATrial),
        }
        let committed = state.report_healthy().map_err(|_| UpdateError::NotATrial)?;
        self.save_state(&state)?;

        // The snapshot only protected the rollback that can no longer happen.
        if let Ok(Some(b)) = read_state_file(&self.cfg.dirs.snapshot_file()) {
            if let Ok(rec) = serde_json::from_slice::<serde_json::Value>(&b) {
                if let Some(file) = rec["file"].as_str().filter(|f| f.starts_with("core.db.pre-") && !f.contains(['/', '\\'])) {
                    let _ = fs::remove_file(self.cfg.core_data.join(file));
                }
            }
            let _ = fs::remove_file(self.cfg.dirs.snapshot_file());
        }
        if let Some(old) = committed.discard {
            let _ = fs::remove_dir_all(self.cfg.dirs.version_dir(old));
        }

        let notes = read_state_file(&self.cfg.dirs.staged_notes())
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<StagedNotes>(&b).ok())
            .filter(|n| n.version == running)
            .and_then(|n| notes_for(&n.notes, ui_lang).map(str::to_string));
        let _ = fs::remove_file(self.cfg.dirs.staged_notes());
        Ok(Healthy {
            committed: Some(committed.version),
            events: vec![UpdateEvent::Installed { version: committed.version, notes }],
        })
    }

    /// Once at core start: `update.rolledBack` if the launcher rolled back
    /// since the last start.
    pub fn startup_events(&self) -> Vec<UpdateEvent> {
        let Ok(_lock) = self.lock() else { return vec![] };
        let path = self.cfg.dirs.rollback_notice();
        let event = read_state_file(&path).ok().flatten().and_then(|b| {
            let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
            Some(UpdateEvent::RolledBack {
                failed: v["failed"].as_str()?.parse().ok()?,
                running: v["running"].as_str()?.parse().ok()?,
            })
        });
        let _ = fs::remove_file(path);
        event.into_iter().collect()
    }

    /// For the core's migration code: records `core.db.pre-<schema>` (a
    /// plain file name in `core_data`) so the launcher can restore it (A5).
    pub fn record_db_snapshot(&self, file: &str) -> Result<(), UpdateError> {
        let _lock = self.lock()?;
        record_snapshot(&self.cfg.dirs, self.cfg.installed, file).map_err(io_err)
    }

    fn disk(&self, e: io::Error) -> UpdateError {
        if e.kind() == io::ErrorKind::StorageFull {
            UpdateError::DiskFull
        } else {
            UpdateError::Io(e.to_string())
        }
    }
}

/// The notes language when the caller has none (the app's default UI
/// language, as for `update.installed`).
pub const DEFAULT_NOTES_LANG: &str = "he";

/// How far the payload download got (`update.progress`): a percentage in
/// 25 % steps, or `None` when the download stopped with an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub version: Version,
    pub percent: Option<u8>,
}

/// Counts what is written and reports each 25 % step once, starting at 0.
struct ProgressWriter<'a> {
    inner: &'a mut dyn Write,
    total: u64,
    written: u64,
    /// The last step reported, if any.
    last: Option<u8>,
    report: &'a mut dyn FnMut(u8),
}

impl<'a> ProgressWriter<'a> {
    fn new(inner: &'a mut dyn Write, total: u64, report: &'a mut dyn FnMut(u8)) -> Self {
        let mut w = ProgressWriter { inner, total, written: 0, last: None, report };
        w.step();
        w
    }

    fn step(&mut self) {
        let pct = if self.total == 0 { 100 } else { (self.written.min(self.total) * 100 / self.total) as u8 };
        let step = pct / 25 * 25;
        if self.last.is_none_or(|l| step > l) {
            self.last = Some(step);
            (self.report)(step);
        }
    }
}

impl Write for ProgressWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        self.step();
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn is_disk_full_text(why: &str) -> bool {
    let w = why.to_ascii_lowercase();
    w.contains("no space") || w.contains("disk full") || w.contains("not enough space")
}

/// A file writer that remembers whether the disk filled up.
struct DiskWriter {
    file: File,
    full: bool,
}

impl DiskWriter {
    fn create(path: &std::path::Path) -> io::Result<Self> {
        Ok(DiskWriter { file: File::create(path)?, full: false })
    }
}

impl Write for DiskWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf).inspect_err(|e| self.full |= e.kind() == io::ErrorKind::StorageFull)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::plan;
    use crate::manifest::tests::{key, signed_by, NOW};
    use crate::{Artifact, Boot, ManifestBody, SigningKey, FORMAT};
    use std::io::Cursor;
    use std::sync::Mutex;

    const PLATFORM: &str = "windows-x86_64";

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    /// An in-memory source; `offline` makes every call fail like no network.
    #[derive(Default)]
    struct Mock {
        manifest: Option<Vec<u8>>,
        payload: Vec<u8>,
        offline: bool,
        roots: Vec<Vec<u8>>,
        flags: Option<Vec<u8>>,
        artifact_calls: Mutex<u32>,
    }

    impl UpdateSource for Mock {
        fn manifest(&self, _channel: &str) -> Result<Vec<u8>, SourceError> {
            if self.offline {
                return Err(SourceError::Offline("test".into()));
            }
            self.manifest.clone().ok_or(SourceError::NotFound)
        }
        fn flags(&self) -> Result<Vec<u8>, SourceError> {
            self.flags.clone().ok_or(SourceError::NotFound)
        }
        fn root_updates(&self) -> Result<Vec<Vec<u8>>, SourceError> {
            if self.offline {
                return Err(SourceError::Offline("test".into()));
            }
            Ok(self.roots.clone())
        }
        fn artifact(&self, _v: Version, _p: &str, max_len: u64, out: &mut dyn Write) -> Result<(), SourceError> {
            *self.artifact_calls.lock().unwrap() += 1;
            if self.payload.len() as u64 > max_len {
                return Err(SourceError::TooLarge);
            }
            out.write_all(&self.payload).map_err(|e| SourceError::Offline(e.to_string()))
        }
    }

    struct World {
        root: PathBuf,
        dirs: UpdateDirs,
        data: PathBuf,
        key: SigningKey,
    }

    impl World {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("mvs-client-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let dirs = UpdateDirs::new(root.join("install"), root.join("state"));
            fs::create_dir_all(dirs.install()).unwrap();
            fs::write(dirs.base_exe(), b"base").unwrap();
            let data = root.join("data");
            fs::create_dir_all(&data).unwrap();
            World { root, dirs, data, key: key() }
        }

        fn updater(&self, installed: &str, source: Mock) -> Updater<Mock> {
            let cfg = UpdaterConfig {
                dirs: self.dirs.clone(),
                core_data: self.data.clone(),
                platform: PLATFORM.into(),
                channel: "alpha".into(),
                installed: v(installed),
                baseline: Baseline::default(),
            };
            Updater::with_root(cfg, source, TrustRoot::single(self.key.verifying_key()).unwrap())
        }

        /// A signed 1.1.0 manifest for `payload`, plus a source serving it.
        fn release(&self, payload: Vec<u8>, unpacked: u64) -> Mock {
            self.release_by(&self.key, payload, unpacked)
        }

        fn release_by(&self, signer: &SigningKey, payload: Vec<u8>, unpacked: u64) -> Mock {
            self.release_revoking(signer, payload, unpacked, &[])
        }

        /// A 1.1.0 release whose manifest revokes `revoked` (a required
        /// update, `--require-from`).
        fn release_revoking(&self, signer: &SigningKey, payload: Vec<u8>, unpacked: u64, revoked: &[&str]) -> Mock {
            let (sha256, size) = crate::hash_reader(Cursor::new(&payload)).unwrap();
            let mut artifacts = BTreeMap::new();
            artifacts.insert(PLATFORM.to_string(), Artifact { sha256, size, unpacked_bytes: Some(unpacked) });
            let mut notes = BTreeMap::new();
            notes.insert("he".to_string(), "תיקונים".to_string());
            notes.insert("en".to_string(), "Fixes".to_string());
            let body = ManifestBody {
                format: FORMAT,
                channel: "alpha".into(),
                version: v("1.1.0"),
                issued_at: NOW - 60,
                expires_at: NOW + 86_400,
                artifacts,
                revoked: revoked.iter().map(|r| v(r)).collect(),
                notes,
            };
            let manifest = signed_by(&body, &[signer]).to_json().into_bytes();
            Mock { manifest: Some(manifest), payload, ..Mock::default() }
        }

        fn launch(&self) -> Boot {
            plan(&self.dirs, &self.data, v("1.0.0"), PLATFORM).unwrap().boot
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn payload() -> (Vec<u8>, u64) {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file(APP_EXE, opts).unwrap();
        w.write_all(b"new app").unwrap();
        w.start_file("resources/app.asar", opts).unwrap();
        w.write_all(b"asar").unwrap();
        (w.finish().unwrap().into_inner(), 11)
    }

    #[test]
    fn check_download_apply_launch_and_mark_healthy() {
        let w = World::new("flow");
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release(zip.clone(), unpacked));

        let r = up.check(NOW).unwrap();
        assert_eq!((r.status, r.current, r.freshness), (CheckStatus::Available(v("1.1.0")), v("1.0.0"), Freshness::Fresh));
        assert_eq!(up.apply(false), Err(UpdateError::NothingStaged));

        let d = up.download(NOW).unwrap();
        // The default notes language (he) when the caller gives none.
        let notes = Some("תיקונים".to_string());
        assert_eq!(d.events, vec![UpdateEvent::Ready { version: v("1.1.0"), waiting_for_call: false, notes }]);
        assert_eq!(fs::read(w.dirs.version_exe(v("1.1.0"))).unwrap(), b"new app");
        assert_eq!(up.check(NOW).unwrap().status, CheckStatus::Staged(v("1.1.0")));
        // A second download is a no-op.
        assert_eq!(up.download(NOW).unwrap().version, v("1.1.0"));
        assert_eq!(*up.source.artifact_calls.lock().unwrap(), 1);

        assert_eq!(up.apply(true), Err(UpdateError::InCall));
        assert_eq!(up.apply(false), Ok(v("1.1.0")));
        // The old version is still running: nothing to commit.
        assert_eq!(up.mark_healthy("he").unwrap().committed, None);

        // Relaunch: the launcher starts the trial, which reports healthy.
        assert_eq!(w.launch(), Boot::Trial(v("1.1.0")));
        let new = w.updater("1.1.0", w.release(zip, unpacked));
        new.record_db_snapshot("core.db.pre-7").unwrap();
        fs::write(w.data.join("core.db.pre-7"), b"old").unwrap();
        let h = new.mark_healthy("he-IL").unwrap();
        assert_eq!(h.committed, Some(v("1.1.0")));
        assert_eq!(h.events, vec![UpdateEvent::Installed { version: v("1.1.0"), notes: Some("תיקונים".into()) }]);
        assert!(!w.data.join("core.db.pre-7").exists() && !w.dirs.snapshot_file().exists());
        assert_eq!(w.launch(), Boot::Normal(v("1.1.0")));
        assert_eq!(new.check(NOW).unwrap().status, CheckStatus::UpToDate);
    }

    /// The banner's data (0.7.0): progress in 25 % steps during the payload
    /// download, and update.ready with the notes in the UI language.
    #[test]
    fn download_reports_progress_steps_and_ready_carries_the_notes() {
        let w = World::new("progress");
        // The mock writes the payload in one call: 0, then 100. Every step in
        // between is covered by progress_writer_reports_each_quarter_once.
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release(zip, unpacked));
        let mut seen = Vec::new();
        let d = up.download_with(NOW, "en", &mut |p| seen.push(p)).unwrap();
        let notes = Some("Fixes".to_string());
        assert_eq!(d.events, vec![UpdateEvent::Ready { version: v("1.1.0"), waiting_for_call: false, notes }]);
        assert_eq!(seen.first(), Some(&Progress { version: v("1.1.0"), percent: Some(0) }));
        assert_eq!(seen.last(), Some(&Progress { version: v("1.1.0"), percent: Some(100) }));
        // Already staged: no download, no progress, the notes again.
        seen.clear();
        let again = up.download_with(NOW, "he", &mut |p| seen.push(p)).unwrap();
        assert!(seen.is_empty());
        let notes = Some("תיקונים".to_string());
        assert_eq!(again.events, vec![UpdateEvent::Ready { version: v("1.1.0"), waiting_for_call: false, notes }]);

        // A failing download ends with percent None.
        let w2 = World::new("progress-fail");
        let (zip, unpacked) = payload();
        let mut bad = w2.release(zip, unpacked);
        bad.payload.push(0); // one byte more than signed: refused while downloading
        let up2 = w2.updater("1.0.0", bad);
        let mut seen = Vec::new();
        assert!(up2.download_with(NOW, "en", &mut |p| seen.push(p)).is_err());
        assert_eq!(seen.first().and_then(|p| p.percent), Some(0));
        assert_eq!(seen.last(), Some(&Progress { version: v("1.1.0"), percent: None }));
    }

    #[test]
    fn progress_writer_reports_each_quarter_once() {
        let mut sink = Vec::new();
        let mut steps = Vec::new();
        {
            let mut report = |p: u8| steps.push(p);
            let mut w = ProgressWriter::new(&mut sink, 100, &mut report);
            for _ in 0..100 {
                w.write_all(&[1]).unwrap();
            }
        }
        assert_eq!(steps, vec![0, 25, 50, 75, 100]);
        assert_eq!(sink.len(), 100);
        // More bytes than announced never report past 100; zero length is 100.
        let mut steps = Vec::new();
        {
            let mut report = |p: u8| steps.push(p);
            let mut sink = Vec::new();
            let mut w = ProgressWriter::new(&mut sink, 10, &mut report);
            w.write_all(&[0; 50]).unwrap();
        }
        assert_eq!(steps, vec![0, 100]);
        let mut steps = Vec::new();
        {
            let mut report = |p: u8| steps.push(p);
            let mut sink = Vec::new();
            ProgressWriter::new(&mut sink, 0, &mut report);
        }
        assert_eq!(steps, vec![100]);
    }

    /// Required updates (§2): a manifest revoking the running version makes
    /// it required, a restart keeps it, and running the newer one clears it.
    #[test]
    fn a_revoked_running_version_is_required_until_a_newer_one_runs() {
        let w = World::new("required");
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release_revoking(&w.key, zip.clone(), unpacked, &["1.0.0"]));
        assert_eq!(up.required(), None, "no manifest accepted yet");
        up.check(NOW).unwrap();
        assert_eq!(up.required(), Some(Some(v("1.1.0"))));
        assert_eq!(w.updater("1.0.0", Mock::default()).required(), Some(Some(v("1.1.0"))), "after a restart");
        assert_eq!(w.updater("1.1.0", Mock::default()).required(), None, "the newer one runs");
        // Not revoked: never required.
        let other = World::new("not-required");
        let plain = other.updater("1.0.0", other.release(zip, unpacked));
        plain.check(NOW).unwrap();
        assert_eq!(plain.required(), None);
    }

    /// A bad required release (§2, TL amendment 2): its trial fails, the
    /// launcher starts the revoked version to fetch a fix, and the core
    /// never downloads the same failed version again; it waits for a newer.
    #[test]
    fn a_failed_required_version_is_not_fetched_again() {
        let w = World::new("required-failed");
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release_revoking(&w.key, zip, unpacked, &["1.0.0"]));
        up.download(NOW).unwrap();
        up.apply(false).unwrap();
        // The trial never reports healthy: it fails after its attempts.
        let mut boot = w.launch();
        for _ in 0..10 {
            if !matches!(boot, Boot::Trial(_)) {
                break;
            }
            boot = w.launch();
        }
        assert_eq!(boot, Boot::RecoveryRequired, "the fallback is revoked");
        let back = w.updater("1.0.0", w.release_revoking(&w.key, payload().0, payload().1, &["1.0.0"]));
        assert_eq!(back.required(), Some(None), "required, nothing newer to take yet");
        assert_eq!(back.download(NOW), Err(UpdateError::NothingToDownload));
        assert_eq!(*back.source.artifact_calls.lock().unwrap(), 0, "the failed version isn't fetched again");
    }

    #[test]
    fn tampered_payload_is_refused_and_nothing_is_staged() {
        let w = World::new("tamper");
        let (zip, unpacked) = payload();
        let mut src = w.release(zip, unpacked);
        let last = src.payload.len() - 1;
        src.payload[last] ^= 1;
        let up = w.updater("1.0.0", src);
        assert!(matches!(up.download(NOW), Err(UpdateError::InvalidUpdate(_))));
        assert!(!w.dirs.version_dir(v("1.1.0")).exists());
        assert_eq!(up.apply(false), Err(UpdateError::NothingStaged));
        assert_eq!(w.launch(), Boot::Normal(v("1.0.0")));
    }

    #[test]
    fn manifest_signed_by_another_key_is_invalid() {
        let w = World::new("forged");
        let other = World::new("forged-signer");
        let (zip, unpacked) = payload();
        let err = w.updater("1.0.0", other.release(zip, unpacked)).check(NOW).unwrap_err();
        assert_eq!(err.code(), "invalid-update");
    }

    #[test]
    fn offline_nothing_published_and_clock_errors_map_to_codes() {
        let w = World::new("codes");
        let off = w.updater("1.0.0", Mock { offline: true, ..Mock::default() });
        assert_eq!(off.check(NOW).unwrap_err().code(), "offline");
        let none = w.updater("1.0.0", Mock::default()).check(NOW).unwrap();
        assert_eq!((none.status, none.freshness), (CheckStatus::UpToDate, Freshness::Never));
        assert_eq!(w.updater("1.0.0", Mock::default()).download(NOW), Err(UpdateError::NothingToDownload));
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release(zip, unpacked));
        assert_eq!(up.check(NOW + 2 * 86_400).unwrap_err().code(), "check-clock");
        assert_eq!(up.check(NOW - 3 * 86_400).unwrap_err().code(), "check-clock");
    }

    #[test]
    fn launch_grace_follows_verified_checks_and_expired_manifests() {
        use crate::launch::{Grace, GRACE_SECS};
        let w = World::new("launch");
        let day = 86_400;
        // First run: no record, counts as verified now, written.
        let off = w.updater("1.0.0", Mock { offline: true, ..Mock::default() });
        assert_eq!(off.launch_grace(NOW - 10 * day), Ok(Grace::Within));
        assert!(w.dirs.launch_file().exists());
        // Failed checks refresh nothing: the grace runs out.
        assert_eq!(off.check(NOW - 3 * day).unwrap_err().code(), "offline");
        assert_eq!(off.launch_grace(NOW - 10 * day + GRACE_SECS), Ok(Grace::Past));
        // A verified check (the manifest expires at NOW + 1 day) refreshes it.
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release_revoking(&w.key, zip, unpacked, &["1.0.0"]));
        up.check(NOW).unwrap();
        assert_eq!(up.launch_grace(NOW), Ok(Grace::Within));
        // E1: the same body fetched after it expired is a check-clock error
        // for installing, but counts for the launch gate up to its expiry.
        let late = NOW + 3 * day;
        assert_eq!(up.check(late).unwrap_err().code(), "check-clock");
        assert_eq!(up.launch_grace(late), Ok(Grace::Within));
        assert_eq!(up.launch_grace(NOW + day + GRACE_SECS), Ok(Grace::Past));
        // G2: a clock wound back before the last verified check.
        assert_eq!(up.launch_grace(NOW - 3 * day), Ok(Grace::ClockBehind));
        // E2: the revocation stays whatever happens.
        assert_eq!(up.required(), Some(Some(v("1.1.0"))));
    }

    #[test]
    fn an_expired_manifest_still_revokes() {
        // E2 on its own: the first manifest this client ever sees is already
        // expired; it installs nothing but its revocation holds.
        let w = World::new("expired-revokes");
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release_revoking(&w.key, zip, unpacked, &["1.0.0"]));
        assert_eq!(up.download(NOW + 2 * 86_400).unwrap_err().code(), "check-clock");
        assert!(!w.dirs.version_dir(v("1.1.0")).exists());
        assert!(up.required().is_some());
    }

    #[test]
    fn rollback_is_announced_once_at_startup() {
        let w = World::new("rolledback");
        let (zip, unpacked) = payload();
        let up = w.updater("1.0.0", w.release(zip, unpacked));
        up.download(NOW).unwrap();
        for _ in 0..LAUNCH_ATTEMPTS {
            assert_eq!(w.launch(), Boot::Trial(v("1.1.0")));
        }
        assert!(matches!(w.launch(), Boot::RolledBack { .. }));
        assert_eq!(up.startup_events(), vec![UpdateEvent::RolledBack { failed: v("1.1.0"), running: v("1.0.0") }]);
        assert_eq!(up.startup_events(), vec![]);
    }

    #[test]
    fn a_rotation_is_remembered_so_withholding_it_cannot_revive_the_old_key() {
        let w = World::new("rotate");
        let new_key = key();
        let next = TrustRootFile { version: 2, threshold: 1, keys: vec![hex::encode(new_key.verifying_key().to_bytes())] };
        let mut rotation = crate::SignedRoot::new(&next).unwrap();
        rotation.sign(&w.key);
        rotation.sign(&new_key);
        let (zip, unpacked) = payload();

        // A source with the rotation and a manifest signed by the new key.
        let mut src = w.release_by(&new_key, zip.clone(), unpacked);
        src.roots = vec![rotation.to_json().into_bytes()];
        assert_eq!(w.updater("1.0.0", src).check(NOW).unwrap().status, CheckStatus::Available(v("1.1.0")));
        assert!(w.dirs.root_file().exists());

        // A source that withholds root-2 and serves a manifest by the retired key.
        let replay = w.release(zip.clone(), unpacked);
        assert_eq!(w.updater("1.0.0", replay).check(NOW).unwrap_err().code(), "invalid-update");

        // The new key still works without root-2 being served again.
        assert!(w.updater("1.0.0", w.release_by(&new_key, zip, unpacked)).check(NOW).is_ok());
    }

    fn signed_flags(w: &World, issued_at: u64, off: bool) -> Vec<u8> {
        let body = crate::flags::FlagsBody { v: 1, issued_at, member_relay_off: off };
        let mut f = crate::flags::SignedFlags::new(&body).unwrap();
        f.sign(&w.key);
        f.to_json().into_bytes()
    }

    #[test]
    fn global_flags_are_fetched_with_the_check_and_kept() {
        let w = World::new("flags");
        let with = |flags: Option<Vec<u8>>| w.updater("1.0.0", Mock { flags, ..Mock::default() });
        // Never verified: off.
        assert!(!with(None).member_relay_off());
        // Fetched beside the (missing) manifest, verified, kept.
        with(Some(signed_flags(&w, NOW, true))).check(NOW).unwrap();
        assert!(with(None).member_relay_off());
        // A later check without the file, with an older one, or with a forged
        // one keeps the last verified value.
        with(None).check(NOW).unwrap();
        with(Some(signed_flags(&w, NOW - 60, false))).check(NOW).unwrap();
        let forged = World::new("flags-forger");
        with(Some(signed_flags(&forged, NOW + 60, false))).check(NOW).unwrap();
        assert!(with(None).member_relay_off());
        // A newer one from the owner wins.
        with(Some(signed_flags(&w, NOW + 60, false))).check(NOW).unwrap();
        assert!(!with(None).member_relay_off());
        // Offline: the check fails, the value stays.
        assert!(w.updater("1.0.0", Mock { offline: true, ..Mock::default() }).check(NOW).is_err());
        assert!(!with(None).member_relay_off());
    }

    #[test]
    fn event_payloads_match_conformance() {
        let ready = UpdateEvent::Ready { version: v("1.3.0"), waiting_for_call: true, notes: Some("Fixes".into()) };
        assert_eq!(
            (ready.name(), ready.payload()),
            ("update.ready", json!({ "version": "1.3.0", "waitingForCall": true, "notes": "Fixes" }))
        );
        let bare = UpdateEvent::Ready { version: v("1.3.0"), waiting_for_call: false, notes: None };
        assert_eq!(bare.payload(), json!({ "version": "1.3.0", "waitingForCall": false, "notes": null }));
        let inst = UpdateEvent::Installed { version: v("1.3.0"), notes: None };
        assert_eq!((inst.name(), inst.payload()), ("update.installed", json!({ "version": "1.3.0", "notes": null })));
        let back = UpdateEvent::RolledBack { failed: v("1.3.0"), running: v("1.2.0") };
        assert_eq!((back.name(), back.payload()), ("update.rolledBack", json!({ "failed": "1.3.0", "running": "1.2.0" })));
        assert_eq!(UpdateError::InCall.code(), "not-allowed");
        assert_eq!(UpdateError::DiskFull.code(), "disk-full");
    }
}
