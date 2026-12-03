# Always-required updates (owner direction, 2026-12-03)

- **Status:** proposal by the Tech Lead. It needs the Security Lead's review before any code.
- **Builds on:** [required-update.md](required-update.md), the mechanism that has been in releases since 0.6.0:
  - the manifest's `revoked` list;
  - `--require-from`;
  - `updateRequired` / `update.required`;
  - RU1 (a core signs nothing and stays offline for sync while required);
  - main's read-only gate.
- **Owner's words:** "make new stuff work always: requirement for the users to update when they enter the app." The owner saw the topic dialog's "Some members of this server need to update MVS before a topic can be set" and doesn't want features blocked that way.

## 1. Release policy: every release is required

- **Default:** every signed release revokes every published version below it on its channel. `publish-release.ps1` passes `-RequireFrom <its own version>` unless `-NotRequired` is given. Use `-NotRequired` only for a re-publish of the same version, never for a new feature.
  - The owner signs offline as today. The summary before signing already lists what's revoked.
- **Never strand a platform:** the script stops if any platform that has an artifact in the previous release has none in this one. A revoked version with nothing newer for its platform would leave those users on "not available yet". That's the main risk in revoking every release.
- **A bad release** is fixed by a newer good one (N+2), as in required-update.md §2. `revoked` only grows, so "un-requiring" isn't a fix.
- **Manifest freshness:** bodies are restamped for 14 days at signing (existing). See §2.4 for what an expired manifest means at launch. The release runbook gets a re-sign duty: the owner re-signs the current body at least every 10 days. A devops CI check warns when the live manifest is under 5 days from expiry. That warning is a reminder to the owner, never an automatic signature.

## 2. Launch: check first, then sync

### 2.1 Order at start (dev-updater, `core/api/src/update.rs` + `service.rs`)

Today the first check waits for `markHealthy` or `FIRST_CHECK_AFTER` (2 min), and sync starts at once. That lets an outdated core sync, and even sign, for up to 2 minutes before it learns it's required.

New order:
1. The core starts **with sync held**: no dial, gossip, relay or signed action. That's RU1's offline state, which already exists, under a new reason `checking`.
2. The update check runs **at once** (packaged app only; a dev build without `--update-root` skips straight to step 3). It's bounded by `LAUNCH_CHECK_TIMEOUT` = 15 s.
3. The outcome decides what happens:
   - **Up to date:** sync starts.
   - **Required:** the existing gate (`updateRequired`, RU1, main's read-only allow-list, the banner with Update / Retry / Quit).
   - **Check failed** (offline, the source unreachable, a timeout, a clock problem): §2.2.
4. `update.ready` and friends queue until `markHealthy`, as `startup_events` does today. Starting the check early doesn't need the UI up.

The hourly check (`CHECK_EVERY` ± 5 min) stays. A required release seen mid-session applies as today: at once outside a call, and after the call within 30 minutes.

### 2.2 When the check fails: fail open, but bounded

**Decision: bounded fail-open, measured from the last verified check.**
- **Fail-closed at once** would make every GitHub hiccup, captive portal or blocked network lock users out of a P2P app that otherwise needs no server. That's against the owner's no-central-server rule.
- **Unbounded fail-open** would let an old client sync forever by staying unable to check.

The bounded rule, like TUF's freshness model:
- The core persists `last_verified_at`: the local time of the last check that returned a **validly signed** manifest. Where it can, it also persists the newest signed `issued_at` seen, which never goes down.
- **Within `GRACE` = 7 days of `last_verified_at`:** a failed launch check starts sync normally. The check retries every 15 minutes while the app runs (not hourly), and a success that finds a required release applies the gate.
- **Past `GRACE`:** the core stays in the held state under a new reason `unverified`. Main shows the same read-only gate and banner, with the state **"Can't check for updates"** plus Try again. It isn't the "update required" text, because nothing says an update exists. Any later successful check clears it.
- **Clock guard:** if `now < last_verified_at`, the clock went back, so treat it as past `GRACE`. The existing `check-clock` state covers a clock far off from the manifest's times.
- **First run** (no `last_verified_at` yet, e.g. a fresh install): the installer's own version counts as verified at install time. A fresh install of an old installer is caught by the launch check like any other.

### 2.3 Why this is enough without a server

- Every app opens through the check. A client that is offline for good can't sync either, so it can't harm anyone. A client that is online but can't reach the update source gets 7 days, then stops.
- **Phase 2 (0.7.x, not blocking 0.7.0):** our relays serve the current signed manifest over a request-response protocol `/mvs/manifest/1`, the same pattern as `/mvs/relays/1` (#673). The core also accepts it from members' cores.
  - The signature is the trust, not the transport. A manifest from a peer counts as a verified check (for `last_verified_at`) exactly like one from GitHub.
  - Freshness then rides on the network itself, so a blocked update host alone never locks anyone out. Downloading the artifact itself still needs the release host (peer-served artifacts aren't in scope).

### 2.4 An expired manifest

- An **expired but validly signed** manifest that is the newest this core has seen counts as a verified check for the launch gate only. It means "nothing newer is known": sync starts and `last_verified_at` updates. It never installs anything, and it isn't used for anything but the gate.
- Otherwise a late re-sign by the owner would lock out every user within 7 days of expiry.
- A freeze attack (serving an old manifest to hide a newer one) needs the update host's TLS. If an attacker can do that, it can also just block the host, which the grace already allows for a week. **SL: please confirm or overrule.** The strict alternative is to treat expired as failed, and then the re-sign duty in §1 becomes a hard dependency.

## 3. Feature gates: from "wait for every member" to "on once required"

### 3.1 The rule from now on

A feature that adds a record kind or a write rule ships its **reader in release R and its writer in R+1**. Because R+1 is required (§1) and every app checks first (§2), anything that syncs with R+1's writes reads them, within the bounded grace. **No new per-member cap gates.** `lv:N` stays as information only: it's posted so `getUpdateNeeded` can tell owners who's behind, but it never blocks a write.

**What a lagging core sees:** an older core refuses an unknown kind and stalls that server's log behind it. That only affects the lagging device. The others get the record from other peers. Once required-on-launch is in, the stall lasts until the core's next check, at most the grace. The T17 prerequisite (a core holding a record it can't read marks the server "update MVS to keep syncing this server") makes the stall visible, so it must ship in the same release as the first gate opened, or earlier.

### 3.2 Every gate today (from `model.rs` `CAPS`, `cap_gate` and the write flips)

| Gate | Kind | What an old core does | Open how, and when |
|---|---|---|---|
| `server-lifecycle-v1` (rename, close, admin leave) | compatibility | ignores or stalls on lifecycle records | **non-blocking in 0.7.0** |
| `reactions-v1` (kind 21) | compatibility | stalls the channel log | **non-blocking in 0.7.0** |
| `channel-topic-v1` (kind 22): the dialog the owner saw | compatibility | stalls the control log | **non-blocking in 0.7.0** |
| `server-meta-v1` (kinds 23/24) | compatibility | stalls the control log | **non-blocking in 0.7.0** |
| `lv:1`, kind 25 `SecretRotation` (T17) | write flip `WRITE_SECRET_ROTATION` | can't follow a rotated secret | flips in **0.7.0** as planned (T17-W1); 0.7.0 is required |
| `lv:1`, kind 26 `ServerAgeLimit` (G-52) | **safety** | ignores the limit and keeps keying minors | keep the gate until the rule is **reader-enforced** (§3.3), target 0.7.x |
| `adult-keys-v1` (B7-k K2) | **safety** | an old moderator re-keys an 18+ channel for minors too | as above: notice-only until reader-enforced, then drop |
| `WRITE_ZWJ_NAMES` (B23-z2) | write flip | drops a ZWJ name | the reader shipped long ago: **flip in 0.7.0** |
| `voiceP2p` (G-81) | product flag (AEC test), not a version gate | n/a | unchanged; out of scope |

- **"Non-blocking"** means: the `update-needed` error for these caps goes away, writes are allowed, and `getUpdateNeeded` stays for owners' information. The topic dialog's "need to update" text goes, and so does the matching text for reactions, rename/close and icon/description (dev-ui + UX).
- **Why 0.7.0 and not later:** 0.6.0 clients already enforce `update.required` (RU1). 0.7.0 is required, so a 0.6.0 client stops syncing within its first check, at most ~2 minutes after start. Pre-0.6.0 clients have no gate; see §4.

### 3.3 Safety gates need the rule enforced by readers

- For a safety gate, a lagging **writer** is the risk, not a lagging reader. Required-on-launch shrinks the window to the grace, but doesn't close it.
- A safety gate goes only when every up-to-date core **refuses the bad write on receipt**: `authority` validation rejects the record, it isn't stored or served, and it isn't decrypted for a minor. Then an old moderator's write reaches no one who has updated.
- dev-identity confirms per gate whether that's already true. If it isn't, the reader-side check is a 0.7.x PR (TL + SL). The gate stays notice-only until it merges.

### 3.4 How long to keep old-format readers

- **Readers stay forever** for any kind or format that may exist in a stored log. Logs are permanent signed history: a restore or a new device replays them from the start.
- **Old writers** go one release after the new writer is on (R+2).
- **Accepting new records in a superseded format** (written after its successor went required) may be refused from R+2 on. That's per feature, and the SL decides each case.

## 4. Rollout that fits 0.7.0

0.7.0 is already a required release (T17-W1, `--require-from 0.7.0`).

**In 0.7.0:**
1. **dev-updater:** check first at launch (§2.1), sync held, `LAUNCH_CHECK_TIMEOUT`, the bounded grace with the `unverified` state and the clock guard (§2.2), and the expired-manifest rule (§2.4). Also `publish-release.ps1` required by default with `-NotRequired`, the "never strand a platform" stop, and the re-sign runbook plus the devops expiry warning (§1).
2. **voice-shell:** main's gate takes the new reasons `checking` and `unverified`, with the same read-only allow-list.
3. **dev-ui + UX:** the launch state "Checking for updates…" shows only if the check takes over 2 s, the "Can't check for updates" banner state, and removing the per-feature "members need to update" dialogs.
4. **dev-identity:** the four compatibility gates become non-blocking (§3.2), `WRITE_ZWJ_NAMES` flips, and the "update to keep syncing this server" marker ships if it isn't on main yet (it's the T17 prerequisite anyway).
5. **QA:**
   - a 0.6.0 client against a 0.7.0 manifest stops syncing within its first check;
   - a launch with no network inside grace syncs, and past grace shows `unverified`;
   - a clock set back counts as past grace;
   - a topic set while a member is on 0.6.0 works for everyone up to date;
   - the 0.6.0 member's server shows the "update to keep syncing" state, then recovers after updating.

**In 0.7.x:** reader-enforced safety rules, then drop `adult-keys-v1` and the `lv:1` age-limit gate (§3.3), and phase 2 manifest serving over `/mvs/manifest/1` (§2.3).

**Pre-0.6.0 clients** (0.5.x and older) have no gate. They see 0.7.0's revocation only as the normal update banner. During the alpha that's the owner and a few friends: QA confirms every alpha device is on 0.6.0 or later before 0.7.0 ships. If one isn't, the four compatibility gates stay blocking until 0.7.1. Only that device would stall, so this is a courtesy, not a safety need.

## 5. Owners

| Part | Owner | Review |
|---|---|---|
| Release default, platform stop, re-sign runbook | dev-updater (scripts), devops (expiry warning) | TL |
| Check first, sync held, grace, `unverified`, expired-manifest rule | dev-updater (`core/updater`, `core/api/src/update.rs`) | TL + SL |
| Main's gate reasons | voice-shell (`desktop/`) | TL + SL |
| Launch and banner states, dialogs removed | dev-ui, UX strings | TL, PO, UX |
| Gates non-blocking, ZWJ flip, stall marker, reader-enforced safety rules | dev-identity | TL + SL |
| Manifest over `/mvs/manifest/1` (phase 2) | dev-updater (client), devops (relays) | TL + SL |
| Test plan (§4.5) | QA | TL |

## 6. Questions for the Security Lead

1. Is `GRACE` = 7 days right, given `last_verified_at` (§2.2)?
2. §2.4: should an expired-but-signed newest manifest count for the launch gate, or must the strict rule and the re-sign duty apply?
3. §3.2: do the four compatibility gates open safely in 0.7.0, with the safety gates held until reader-enforced?
4. §2.3: is accepting the signed manifest from peers (phase 2) acceptable, given that the signature is the only trust?
