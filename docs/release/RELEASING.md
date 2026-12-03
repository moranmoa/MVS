# Releasing (closed alpha)

From a tag to a published, signed pre-release. CI builds and hashes, but it
never sees the update root key. **Signing is always a manual, offline step
by the owner.**

```
tag vX.Y.Z ──> Release workflow ──> draft pre-release (unsigned)
                                     ├─ mvs-X.Y.Z-windows-x86_64-setup.exe   installer (NSIS, per user)
                                     ├─ mvs-X.Y.Z-linux-x86_64.AppImage|.deb installers
                                     ├─ mvs-X.Y.Z-<platform>.zip|.tar.gz     updater payloads
                                     ├─ mvs-ui-X.Y.Z.tar.gz                  built UI
                                     ├─ SHA256SUMS
                                     └─ manifest-body-{beta,alpha}.json      UNSIGNED, one per channel
owner, offline: updater sign-manifest ──> manifest.json ──> upload ──> publish
```

Testers start from [ALPHA-QUICKSTART.md](ALPHA-QUICKSTART.md) (Hebrew), which
the release notes link to.

## What the workflow does

[`.github/workflows/release.yml`](../../.github/workflows/release.yml), on a
`v*` tag:

1. **check**: the tag must be `vMAJOR.MINOR.PATCH`. core/updater accepts
   no `-alpha.1` style suffixes; the channel says "alpha" instead.
2. **ui**: licence check, `npm ci --ignore-scripts`, `npm run build` →
   `mvs-ui-X.Y.Z.tar.gz`.
3. **desktop** (matrix: `windows-x86_64` on `windows-latest`, `linux-x86_64`
   on `ubuntu-22.04` for an old glibc):
   - builds the core sidecar `mvs-core` (`cargo build --release --locked -p api`);
   - unpacks the ui build;
   - writes `desktop/build/mvs-config.json` with the relay address from the
     repository variable `MVS_RELAY_ADDR` (below);
   - runs electron-builder in `desktop/` (version from the tag):
     - Windows: the NSIS installer plus a `.zip`;
     - Linux: AppImage, `.deb`, plus a `.tar.gz`.

   The `.zip`/`.tar.gz` are the updater payloads, named
   `mvs-X.Y.Z-<platform>.zip|.tar.gz`, which is how the manifest body finds
   them. Windows is built natively, because electron-builder's NSIS step
   needs wine anywhere else. Everything is **unsigned** (no code-signing
   certificate yet; Windows SmartScreen warns, and the quickstart explains it).
4. **publish**, with
   [`collect-release.sh`](../../.github/scripts/collect-release.sh):
   - checks that the run produced exactly the artifacts `ui` and
     `desktop-<platform>` (one per entry in `PLATFORMS`, which must match the
     desktop matrix), each holding exactly its expected files, and stops on
     anything missing or extra;
   - writes `SHA256SUMS` over those files;
   - [`manifest-body.mjs`](../../.github/scripts/manifest-body.mjs) writes
     `manifest-body-beta.json` and `manifest-body-alpha.json`: the channel, the version, the CHANGELOG notes, one `{sha256, size}`
     entry per platform in `PLATFORMS` (any other platform is an error),
     valid for 14 days from the build;
   - creates the draft pre-release and uploads that explicit list.

   If a release for the tag is already published, it stops, so a published
   release's assets are never replaced.

**Dry run on pull requests.** A PR that touches the release workflow, its
scripts or `desktop/`'s package and build config runs the same build jobs as
version `0.0.0`. A read-only `dry-run` job then runs `collect-release.sh` and
lists what a tag would publish. Nothing is uploaded. Check that it's green
before pushing a tag.

**Who can write (GAP-20).** The build jobs (ui, desktop) run third-party
code: crates, npm packages, Electron and electron-builder, and the toolchain
action. So they get a read-only token and **no caches** (no rust-cache, no
npm cache), which means a cache poisoned by a PR build can't end up in a
release binary. They hand their files to `publish` as workflow artifacts
(kept 7 days). `publish` is the only job with `contents: write`, and it runs
only on a tag. It runs only GitHub's own actions, the runner's preinstalled
`gh` and `node`, and our own dependency-free scripts.

macOS isn't built yet; it returns to `PLATFORMS` and the matrix when there's
a signed, notarisable package.

## One-time setup (owner)

Covered in `core/updater/SECURITY.md` (PR #8). In short:

- On the **offline signing machine**, build `updater` yourself from a
  reviewed commit (`cargo build --release -p updater` in `core/`). Don't use
  a binary downloaded from a release: the tool that signs should not come
  from the pipeline it vouches for.
- `updater keygen --out E:\mvs-keys` (removable or encrypted drive, never a
  synced folder), then `updater make-root --threshold 1 --pub E:\mvs-keys\root.pub --out root.json`.
  `root.json` (public) is what the app embeds.

### Relay address for the build (`MVS_RELAY_ADDR`)

The app ships with the relay it connects to. The address contains your
domain, so it lives in a **repository variable**, never in git:

1. Settings → Secrets and variables → Actions → **Variables** → New
   repository variable.
2. Name `MVS_RELAY_ADDR`, value the relay's **wss** address with its peer ID:
   `/dns4/<relay-domain>/tcp/443/wss/p2p/<relay peer id>`. The peer ID is in
   `docker compose logs relay` ("relay node started peer_id=..."); see
   `infra/README.md`. The address **must end in `/p2p/<relay peer id>`**: the build refuses it otherwise, because without the ID the app would trust whatever answers at that address.

   Why wss and not `/tcp/4001`: the domain's DNS record is proxied by
   Cloudflare, which forwards only HTTP(S) and WebSocket on 443, so port 4001
   isn't reachable through it. wss also keeps the home IP hidden behind
   Cloudflare. Never use an `/ip4/...` address here: it would put your home
   IP into a public download.

Or with `gh` (PowerShell):

```powershell
gh variable set MVS_RELAY_ADDR --repo moranmoa/MVS --body "/dns4/<relay-domain>/tcp/443/wss/p2p/<relay peer id>"
```

`mvs-core` dials wss through libp2p's `websocket` transport in `core/sync`
(#114).

### Several relays (`MVS_RELAY_ADDRS`, `MVS_RELAY_TCP_ADDRS`)

With relay-1 and relay-2 (`infra/RELAY2.md`), set two list variables. They
win over the single ones (`MVS_RELAY_ADDR`, `MVS_RELAY_TCP_ADDR`), which stay
as the fallback. One multiaddr per line or comma-separated; real values only
in the variables, never in git. **The manager sets them**: they hold the
domain and ports.

- **`MVS_RELAY_ADDRS`**: the relays the app connects to, 1-4, in order of
  preference, each pinned by its own peer ID:
  ```text
  /dns4/<relay-domain>/tcp/443/wss/p2p/<relay-1 peer id>
  /dns4/<p2p-host>/tcp/4011/p2p/<relay-2 peer id>
  ```
  Relay-2 has no wss proxy, so its entry is direct TCP (or
  `/udp/4011/quic-v1`). That host resolves to the home IP, the same exposure
  the bootstrap entries below already accept; relay-1 stays behind
  Cloudflare.
- **`MVS_RELAY_TCP_ADDRS`**: direct routes to the same relays (DCUtR and
  QUIC hole punching), 1-4 entries (the apps take at most 4), TCP and/or QUIC,
  at most one per relay and transport:
  ```text
  /dns4/<p2p-host>/tcp/4001/p2p/<relay-1 peer id>
  /dns4/<p2p-host>/udp/4001/quic-v1/p2p/<relay-1 peer id>
  /dns4/<p2p-host>/tcp/4011/p2p/<relay-2 peer id>
  /dns4/<p2p-host>/udp/4011/quic-v1/p2p/<relay-2 peer id>
  ```

**The build checks them and fails the tag build** (`write-relay-config.mjs`,
with its cases in the dry-run self-test) if:
- an entry has the wrong form: bootstrap entries must be plain TCP or QUIC,
  with no `ws`/`wss` and no circuit; every entry must end in `/p2p/<id>`;
- the lists disagree: a bootstrap entry for a relay that isn't in
  `MVS_RELAY_ADDRS`, or a relay with no bootstrap entry;
- there are too many entries, or a relay (or a relay plus transport) twice.

Errors name the entry's position, never the address.

```powershell
gh variable set MVS_RELAY_ADDRS --repo moranmoa/MVS --body "<relay-1 wss multiaddr>,<relay-2 tcp multiaddr>"
gh variable set MVS_RELAY_TCP_ADDRS --repo moranmoa/MVS --body "<relay-1 tcp>,<relay-1 quic>,<relay-2 tcp>,<relay-2 quic>"
```

**Check before tagging:** run the release workflow by hand on `main`
(Actions → Release → Run workflow). Its **check relay variables** job runs the
same checks on the real variables and prints counts only, never the values.
The rest of that run is a dry run that uses no variables. The tag build then
runs the checks again on the values it bakes in.

### First pre-release: data may be reset

The record format is v2 from this release on, and it may still change
before the beta. The release notes and the quickstart tell testers that a
later build may reset servers and messages, and that their identity comes
back from the 12 words. If a later release does reset data, say so in its
release notes **before** testers install it.

Without the variable the build still succeeds, with a warning, but the app
runs offline and testers can't reach each other. Only tag builds read the
variable; pull-request dry runs always build with an empty config (the
repository is public, and so are their artifacts). The value does end up
inside the released app, so anyone with the download can read it; the owner
accepted that (decision 2026-11-03). The rule is that it never goes into the
repository or into pull-request CI artifacts.

### Protect release tags

Pushing a `v*` tag starts the release workflow, so only the owner should be
able to create, move or delete one. The repo has no ruleset yet. Create one
(Settings → Rules → Rulesets → New tag ruleset):

- Name `release tags`, enforcement **Active**.
- Target tags: include by pattern `v*`.
- Rules: **Restrict creations**, **Restrict updates**, **Restrict deletions**.
- Bypass list: **Repository admin** (that's you) → Always.

Or in one command (PowerShell, logged in to `gh` as the owner):

```powershell
@'
{"name":"release tags","target":"tag","enforcement":"active",
 "conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},
 "rules":[{"type":"creation"},{"type":"update"},{"type":"deletion"}],
 "bypass_actors":[{"actor_id":5,"actor_type":"RepositoryRole","bypass_mode":"always"}]}
'@ | gh api repos/moranmoa/MVS/rulesets --method POST --input -
```

Check: `gh api repos/moranmoa/MVS/rulesets` lists `release tags`.

What this does and doesn't cover:

- It blocks anyone without the admin role, which matters as soon as there
  are other collaborators.
- The agent sessions currently push with **your** GitHub login, which is an
  admin, so the ruleset does not stop them. Their instructions say not to tag.
  The technical control is a separate account or fine-grained token for
  the agents, without admin and without permission to bypass this ruleset.
- Either way, a rogue tag only produces an unsigned **draft**. Nothing can be
  installed through the updater until you sign its manifest offline, and the
  signing step shows you the version and hashes first.

## Cutting a release (owner)

PowerShell on your normal (online) PC, in the repo:

0. **Write the release notes** first: a `## [X.Y.Z] - YYYY-MM-DD` section in
   [`CHANGELOG.md`](../../CHANGELOG.md), in English (New / Fixed /
   Known; management text is English only), merged to `main`. The draft's release notes are that section
   plus the install and verify text, and **a tag without a section fails**
   at "check tag", before anything builds.

1. **Tag and push** the reviewed commit on `main`:

   ```powershell
   git switch main; git pull
   git tag -a v0.1.0 -m "MVS 0.1.0 closed alpha"
   git push origin v0.1.0
   ```

2. **Wait for the Release workflow** (Actions tab). Its summary lists the
   checksums. The release is a draft: only repo collaborators can see it.

3. **Sign and publish, in one command** (steps 3–6 below, done for you):

   ```powershell
   # Dry run first: every check and the build, no key, nothing signed or uploaded.
   .\.github\scripts\publish-release.ps1 -Tag v0.1.0 -WhatIf
   # Then for real: signs and publishes alpha and beta, in one key-drive session.
   .\.github\scripts\publish-release.ps1 -Tag v0.1.0 -Key E:\mvs-keys\root.key
   ```

   [`publish-release.ps1`](../../.github/scripts/publish-release.ps1) does this:
   - It downloads the draft (or pre-release) and checks every file against
     `SHA256SUMS`, and the channel's manifest body against both: version,
     channel, and each payload's hash and size.
   - It restamps the body when it is older than 2 days.
   - It builds `updater` from the tag's own source. The tag must be on
     `origin/main`, and the source comes from `git archive` of the tag. It
     never uses a downloaded binary.
   - It shows a summary (version, channel, hashes, expiry, the first lines of
     the notes) and asks you to **type the version** to go on.
   - Only then does it ask you to **connect the key drive**. It checks the
     key, signs, and runs `updater verify` against the tag's
     `core/updater/trust/root.json`, each payload included. Then it asks you
     to **remove the drive** before anything is uploaded.
   - It publishes the release as a pre-release, then runs
     `publish-update.ps1` for each channel (step 6).

   **Channels: both by default.** The app's **"stable"** setting reads the
   **alpha** manifest (`core/api/src/update.rs`: `Stable` → `"alpha"`), and
   "beta" reads beta. A release published to beta only never reaches stable
   users, which is what happened with 0.3.2 at first. So the script signs both
   bodies while the key drive is connected once, and publishes `update-alpha`
   and `update-beta`, creating either on its first run. `-Channels beta`
   publishes one channel only, and the summary warns that stable users won't
   get it.
   - Any failed check stops it with a message, and nothing after that step
     runs.

   **The key.** It comes from `-Key` or `$env:MVS_ROOT_KEY`, and the script
   never prints, copies or uploads it. It reads `MVS_ROOT_KEY` once and
   clears it from the session before running anything else, so git, gh,
   cargo build scripts and node never see it. It refuses to run in CI. It
   also refuses a key inside the repository or in a cloud-synced folder
   (OneDrive, Dropbox, Google Drive, iCloud), and warns when the drive isn't
   removable. The key path goes only to `updater sign-manifest`. With this
   script the key is used on the online PC, which is fine for the closed
   alpha (SECURITY.md): keep it on an **encrypted removable drive** (for
   example a USB stick with BitLocker To Go), plugged in and unlocked only
   when the script asks, and removed when it says so. `updater` is already
   built by then, so the key is never present while cargo or a `build.rs`
   runs. Never put the path in the repo, a
   script or `$PROFILE`. If you would rather keep the key on an offline machine, do
   steps 3–6 by hand as below.

   After a root rotation, add `-Roots E:\mvs-keys\root-2.json`.

   The manual steps, for reference or for offline signing:

   **Download and check** the draft's files:

   ```powershell
   gh release download v0.1.0 --repo moranmoa/MVS --dir release-v0.1.0
   cd release-v0.1.0
   Get-Content SHA256SUMS | ForEach-Object {
     $sum, $file = $_ -split '\s+', 2
     if ((Get-FileHash $file -Algorithm SHA256).Hash.ToLower() -ne $sum) { "MISMATCH $file" } else { "ok $file" }
   }
   Get-Content manifest-body-beta.json
   ```

   Read the body: `version` matches the tag, `channel` is `alpha`, all four
   platforms are listed, and each `sha256` matches its line in `SHA256SUMS`.

   If more than a day or two has passed since the build, renew the validity
   window (the 14 days count from `issued_at`; hashes are not touched):

   ```powershell
   node ..\.github\scripts\manifest-body.mjs --restamp manifest-body-beta.json --days 14
   ```

   **Do not re-run the workflow after this point.** A re-run replaces the
   draft's assets, and the hashes you are about to sign would no longer match.

4. **Sign offline, one manifest per channel.** The draft carries
   `manifest-body-beta.json` and `manifest-body-alpha.json`. Both have the
   same artifacts and the "what's new" notes from `CHANGELOG.md` (English;
   sections up to 0.4.0 are bilingual). **Both channels are signed by
   default** (alpha = stable and beta, #309). Copy only the bodies to the signing machine
   (USB stick). The key never comes to the online PC. There:

   ```powershell
   updater sign-manifest --key E:\mvs-keys\root.key --body manifest-body-beta.json --out manifest-beta.json
   updater verify --manifest manifest-beta.json --root root.json
   updater sign-manifest --key E:\mvs-keys\root.key --body manifest-body-alpha.json --out manifest-alpha.json
   ```

   `sign-manifest` prints the body before signing; check the version and the
   channel.

5. **Publish the release** (it stays a pre-release). This only publishes
   the installers for people downloading by hand. The app **fetches its
   update payload from `update-<channel>`, not from here**, so step 6 is
   what makes the update reach installed apps:

   ```powershell
   gh release edit v0.1.0 --draft=false --repo moranmoa/MVS
   ```

6. **Publish the update** to the channel releases the app polls
   (`https://github.com/moranmoa/MVS/releases/download/update-<channel>/manifest.json`).
   The script first runs `updater verify` (signature, root chain, expiry;
   build `updater` from a reviewed commit, or pass `-Updater <path>`). It then checks that the signed body's channel and version match, and
   that the update zip in the release matches its hash and size. It then
   uploads `manifest.json`, the zip and any root rotations to `update-<channel>`,
   which it creates once as a pre-release:

   ```powershell
   .\.github\scripts\publish-update.ps1 -Tag v0.1.0 -Channel beta -Manifest .\manifest-beta.json -Root .\root.json
   # stable only:
   .\.github\scripts\publish-update.ps1 -Tag v0.1.0 -Channel alpha -Manifest .\manifest-alpha.json -Root .\root.json
   # after a root rotation, add (to every channel, oldest first, never removed):
   #   -Roots E:\mvs-keys\root-2.json
   ```

   The payload (`mvs-X.Y.Z-<platform>.zip`) is the unpacked app folder,
   without the installer and without `mvs-launcher` (B8). In-app update is
   **Windows-only for now**: the updater fetches and unpacks only `.zip`, so
   the manifests list only `windows-*`. The Linux `.tar.gz` stays a plain
   release file.

   **First run on a channel:** `update-<channel>` doesn't exist yet, so the
   script creates it ("… does not exist yet: creating it"); that is expected.
   It works in Windows PowerShell 5.1 and in PowerShell 7: every `gh` and
   `updater` call is judged by its exit code, not by what it writes to stderr
   (before 0.3.3, 5.1 stopped with "release not found" on the first run).
   Any failed download, create or upload stops the script before it prints
   "published".

## Keeping a release alive

Electron bumps follow [ELECTRON-UPGRADE.md](ELECTRON-UPGRADE.md): the Windows
desktop e2e must be re-run green on the bump itself.

The Windows binaries link the C runtime statically (`+crt-static` in
`core/.cargo/config.toml`; release.yml fails on any VC++ runtime import). So
Microsoft's CRT security fixes reach users **only through our rebuilds**,
not through Windows Update. When Microsoft ships a CRT security fix, rebuild
with the updated MSVC toolchain and release promptly.

Electron updates that fix image decoders (for example libwebp) are security
updates: ship them promptly. The app decodes avatars sent by other members,
so a decoder bug is reachable by anyone in a shared server (Security Lead,
A4). Follow [ELECTRON-UPGRADE.md](ELECTRON-UPGRADE.md) as usual.

A manifest expires (at most 30 days, 14 by default). Clients refuse it after
that, which stops an attacker freezing users on an old release.

### The re-sign duty (every 10 days at most)

Every app now checks for updates before it syncs (`docs/design/always-required-update.md` §2), so an expired manifest no longer just means "no updates":
- An expired manifest still counts for the launch check, but only until 7 days after it expired (SL E1).
- After that, every app that can't see a fresh manifest stops syncing ("Can't check for updates").
- So the 14-day window is soft for 7 days, then hard.

**The duty:** re-sign the live release **at least every 10 days**. That leaves 4 days of slack before expiry and 11 before anyone is cut off.

**Every live channel, always (SL on #712):**
- Both `update-alpha` (the app's "stable") and `update-beta` must always hold a signed, unexpired `manifest.json`.
- A channel with no manifest ("not found") refreshes nothing, so every app on it goes to "Can't check for updates" 7 days after its last verified check.
- So re-sign **both** channels, which is the script's default (`-Channels alpha,beta`). Never leave one out for long.
- Before switching anyone to a new channel, publish a manifest there first.

1. Re-run the publish script for the tag that is live, with nothing else: `.\.github\scripts\publish-release.ps1 -Tag vN`.
   - It restamps the body for 14 days and keeps the release required (the same `revoked` list).
   - It signs offline as usual and uploads the new `manifest.json` to each `update-<channel>`. There's no new build.
   - A re-sign is the one case where `-NotRequired` is accepted, but don't use it: a body without the revocations would let a fresh install of an old version through.
2. Check the summary: the new `expires` date, the same version and the same `revoked` list.

**Reminders:** devops' CI check warns when the live manifest is under 5 days from expiry, and again at expiry (§1, SL E3: https://github.com/moranmoa/MVS/pull/700#issuecomment-7368737237). It's only a reminder: nothing ever signs automatically, and the key stays offline.
- The daily **update manifest expiry** workflow (`.github/workflows/manifest-expiry.yml`) checks `update-alpha` and `update-beta` separately.
- It fails when a channel has 5 days or less left, or is expired, missing, unsigned or for the wrong channel.
- It also warns when a channel isn't signed by the pinned root's keys (`core/updater/trust/root.json`), or serves an older version than the newest published release, which means in-app updates never offered that release.
- It reads the manifest only. Signatures are verified by `updater verify` when publishing.
- A failed run on main opens, or comments on, the issue "Update manifest check failing", which notifies the repository's watchers. GitHub's own failure email goes only to whoever last edited the workflow's cron line. Close the issue once both channels are re-signed.
- To check by hand: `node .github/scripts/check-manifest-expiry.mjs`.

**If it ran out anyway:** re-sign as above as soon as you can. Apps that stopped syncing pick up the fresh manifest at their next check (every 15 minutes, or on Try again) and sync again. Nothing else is needed.

To pull a bad version, put it in the next body's `revoked` list (edit
`manifest-body-beta.json` before signing). A manifest cannot revoke its own
version.

## A required release

The design is in `docs/design/required-update.md`. Use a required release when older versions **must not keep running**, for example after a protocol or key-rule change (B7-k K2, T17).

- **How it works:**
  - A release is required for every version its signed manifest **revokes**. There's no new manifest field: older clients reject unknown fields and would never update again.
  - A client whose running version is revoked (from version N on, the first release with this feature) goes **local read-only plus update**. It shows a banner that can't be closed, starts the download at once, and checks again every 15 minutes.
  - Until it updates, the core **signs nothing and syncs nothing** (RU1). Only update checks and downloads reach the network.
  - Versions older than N update through the normal banner, and nothing forces them.
- **Every release is required** (owner, 2026-12-03; `docs/design/always-required-update.md` §1). `publish-release.ps1` acts as if `-RequireFrom <its own version>` were given:
  - It runs `manifest-body.mjs --require-from N` on each channel's body, filling `revoked` with every published (non-draft) version below N. The summary lists what is revoked before you sign: check that list.
  - `-RequireFrom M` (M below N) revokes less. It should be rare: every version from M up to N keeps syncing without updating, so use it only when you've decided those versions are safe to leave running.
  - The script **stops** if the live version on a channel is newer than the tag: it never publishes an older build over a newer one.
  - `-NotRequired` is refused for a new version. It's accepted only when the version is already the live one on the channel (a re-publish).
- **To publish one:**
  1. Build and sign as usual (steps 1–4).
  2. Run **`.\.github\scripts\publish-release.ps1 -Tag vN`**.
  3. The release's own version is never revoked. The script **stops** if a platform that has an artifact in the live manifest has none in this release: a revoked client with no artifact for its platform would be stranded on "not available yet".
- **If a required release is bad,** don't try to "un-require" it:
  - `revoked` only ever grows on clients (a later manifest can't take a revocation back), and a replayed older manifest can't either.
  - **The fix is a newer good release:** publish N+2 at once, as a normal (or required) release. Every client updates to it, and the required state clears after one restart, because N+2 isn't revoked.
  - Clients whose N+1 trial failed roll back to the revoked version. They stay read-only ("not available yet") and never fetch N+1 again (its trial failed there), so nobody gets stuck in a restart loop. They take N+2 when it's out.
- **Before you sign,** check:
  - the `revoked` list;
  - an artifact for every platform;
  - the notes, which users see in the banner;
  - that the channel matches.

## Later: 2 of 3 keys

The first key holder signs as above. Each further holder adds their
signature to the same file on their own offline machine:

```powershell
updater sign-manifest --key F:\mvs-keys\root2.key --manifest manifest.json --expect-version 0.1.0 --out manifest.json
```

(`--expect-version` comes with PR #8. On the older CLI, leave it out.)
