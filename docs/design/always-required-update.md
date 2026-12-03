# Always-required updates (owner direction, 2026-12-03)

- **Status:** phase 1 approved in #700: Security Lead APPROVE with binding conditions ([comment](https://github.com/moranmoa/MVS/pull/700#issuecomment-7368737237), C1 ruling [here](https://github.com/moranmoa/MVS/pull/700#issuecomment-7368825343)), and manager APPROVE. This revision folds those conditions into the text; their IDs (G1–G4, E1–E3, C1–C4, P1–P5) are kept so the implementation PRs can cite them. **§7 (phase 2: updates served by relay peers)** was approved in #721: Security Lead APPROVE with binding conditions R1–R10 ([comment](https://github.com/moranmoa/MVS/pull/721#issuecomment-7375290427)), and manager APPROVE. The owner decided R9 on 2026-12-03 (§7.3). 2a may start after the 0.7.0 blockers. 2b code also needs the R10 threat-model row first, and every 2b PR description lists R1–R10.
- **Builds on:** [required-update.md](required-update.md), the mechanism that has been in releases since 0.6.0:
  - the manifest's `revoked` list;
  - `--require-from`;
  - `updateRequired` / `update.required`;
  - RU1 (a core signs nothing and stays offline for sync while required);
  - main's read-only gate.
- **Owner's words:** "make new stuff work always: requirement for the users to update when they enter the app." The owner saw the topic dialog's "Some members of this server need to update MVS before a topic can be set" and doesn't want features blocked that way.
- **What the launch gate is for (SL):** it protects the network from honest clients that are behind. It doesn't stop a malicious client, which can skip the check, fake `last_verified_at` or write any kind. Anything safety-relevant is enforced by up-to-date readers on receipt (§3.3), never by the gate alone. This holds for every future gate.

## 1. Release policy: every release is required

- **Default:** every signed release revokes every published version below it on its channel. `publish-release.ps1` passes `-RequireFrom <its own version>` unless `-NotRequired` is given.
  - `-NotRequired` is accepted only for a re-publish of the version that is already live. On a new version the script fails (SL).
  - The owner signs offline as today. The summary before signing already lists what's revoked.
- **Never strand a platform (hard stop):** the script stops if any platform that has an artifact in the previous release has none in this one. A revoked version with nothing newer for its platform would leave those users on "not available yet". That's the main risk in revoking every release.
- **A bad release** is fixed by a newer good one (N+2), as in required-update.md §2. `revoked` only grows, so "un-requiring" isn't a fix.
- **Manifest freshness:** bodies are restamped for 14 days at signing (existing). See §2.4 for what an expired manifest means at launch.
  - The release runbook has a re-sign duty: the owner re-signs the current body of every live channel at least every 10 days.
  - **E3:** a devops check warns the owner when the live manifest is under 5 days from expiry, and again at expiry. The warning is a reminder, never an automatic signature. Because of E1, the re-sign duty is soft for 7 days after expiry, then hard.

## 2. Launch: check first, then sync

### 2.1 Order at start (dev-updater, `core/api/src/update.rs` + `service.rs`)

Before this design the first check waited for `markHealthy` or `FIRST_CHECK_AFTER` (2 min), and sync started at once. That let an outdated core sync, and even sign, for up to 2 minutes before it learned it was required.

New order:
1. The core starts **with sync held**: no dial, gossip, relay or signed action at all. That's RU1's offline state, under a new reason `checking`. A test asserts that nothing is published before the check resolves (SL).
2. The update check runs **at once**. It's bounded by `LAUNCH_CHECK_TIMEOUT` = 15 s. A timeout counts as a failed check (§2.2), never as up to date (SL).
   - Only a dev build skips the check, and that's decided at build time: packaged builds always have the update root compiled in or passed by main. It must not be a flag a packaged app can be launched without (SL).
3. The outcome decides what happens:
   - **Up to date:** sync starts.
   - **Required:** the existing gate (`updateRequired`, RU1, main's read-only allow-list, the banner with Update / Retry / Quit).
   - **Check failed** (offline, the source unreachable, a timeout, a bad signature, a clock problem): §2.2.
4. `update.ready` and friends queue until `markHealthy`, as `startup_events` does. Starting the check early doesn't need the UI up.

The hourly check (`CHECK_EVERY` ± 5 min) stays. A required release seen mid-session applies as before: at once outside a call, and after the call within 30 minutes.

### 2.2 When the check fails: fail open, but bounded

**Decision: bounded fail-open, measured from the last verified check.**
- **Fail-closed at once** would make every GitHub hiccup, captive portal or blocked network lock users out of a P2P app that otherwise needs no server. That's against the owner's no-central-server rule.
- **Unbounded fail-open** would let an old client sync forever by staying unable to check.

The bounded rule, like TUF's freshness model:
- The core persists `last_verified_at` (the local time of the last verified check) and `highest_issued_at` (the newest signed `issued_at` seen, which never goes down).
- **G1 (anti-rollback):** only a check that returns a validly signed manifest **for this channel** whose `issued_at` is **≥ `highest_issued_at`** sets `last_verified_at`. An older, validly signed manifest is treated as a failed check: it doesn't refresh the grace, and it never cancels a revocation already seen.
- **G3:** grace applies only to a check that **failed**.
  - A validly signed manifest that revokes this version gates at once, whatever the grace.
  - A manifest with a bad signature is a failed check: fail open within grace, refresh nothing. It's logged at warn with a fixed reason, never the body.
- **Within `GRACE` = 7 days of `last_verified_at`:** a failed launch check starts sync normally. The check retries every 15 minutes while the app runs (not hourly), and a success that finds a required release applies the gate.
- **Past `GRACE`:** the core stays held under a new reason `unverified`.
  - Main shows the same read-only gate, with main's allow-list unchanged and no new IPC (SL).
  - The banner state is **"Can't check for updates"** plus Try again. It never says an update exists, because nothing says one does.
  - Any later successful check clears it.
- **G2 (clock guard):** if `now < last_verified_at`, **or** `now < highest_issued_at − 1 day`, the clock went back: treat it as past `GRACE`. A successful check clears it. The existing `check-clock` state covers a clock far off from the manifest's times.
- **First run** (no `last_verified_at` yet, e.g. a fresh install): the installer's own version counts as verified at install time. A fresh install of an old installer is caught by the launch check like any other. Reinstalling resets the grace; that's local only, and acceptable (SL).
- **G4:** `last_verified_at` and `highest_issued_at` are per-device local state. They never go into a record, a sync payload or `lv:N`, and they're dropped at full purge like other device state. A user deleting them only shortens their own grace or resets it to install time; local tampering is out of scope (see the framing at the top).

### 2.3 Why this is enough without a server

- Every app opens through the check. A client that is offline for good can't sync either, so it can't harm anyone. A client that is online but can't reach the update source gets 7 days, then stops.
- Phase 2 (§7) takes the update host out of the critical path: relays serve the signed manifest and the signed update itself, with the release host as one source among others.

### 2.4 An expired manifest

An **expired but validly signed** manifest that passes G1 counts for the launch gate, bounded:
- **E1:** it sets `last_verified_at = min(now, expires_at)`. Grace then runs out 7 days after expiry. That gives the owner a week's buffer for a late re-sign (14 + 7 = 21 days at most from signing) and bounds a freeze attack (serving the last expired body to hide a newer one).
- **E2:** the `revoked` list in an expired manifest is still honoured: a revocation never expires. An expired manifest never starts a download or install.
- E1 applies to the release host only. From peers, see P2 (§7.2).

## 3. Feature gates: from "wait for every member" to "on once required"

### 3.1 The rule from now on

A feature that adds a record kind or a write rule ships its **reader in release R and its writer in R+1**. Because R+1 is required (§1) and every app checks first (§2), anything that syncs with R+1's writes reads them, within the bounded grace. **No new per-member cap gates.** `lv:N` stays as information only: it's posted so `getUpdateNeeded` can tell owners who's behind, but it never blocks a write.

**What a lagging core sees:** an older core refuses an unknown kind and stalls that server's log behind it. That only affects the lagging device. The others get the record from other peers. With required-on-launch, the stall lasts until the core's next check, at most the grace.

**C2:** the T17 marker (a core holding a record it can't read marks the server "update MVS to keep syncing this server") makes the stall visible. It ships in the same release as the first opened gate, or earlier: a 0.7.0 blocker.

### 3.2 Every gate today (from `model.rs` `CAPS`, `cap_gate` and the write flips)

| Gate | Kind | What an old core does | Open how, and when |
|---|---|---|---|
| `server-lifecycle-v1` (rename, close, admin leave) | compatibility | v0.2.x skips lifecycle records (C1 below); 0.3.0+ reads them with authority | **non-blocking in 0.7.0**, if no pre-0.3.0 core is in any alpha server |
| `reactions-v1` (kind 21) | compatibility | stalls the channel log | **non-blocking in 0.7.0** |
| `channel-topic-v1` (kind 22): the dialog the owner saw | compatibility | stalls the control log | **non-blocking in 0.7.0** |
| `server-meta-v1` (kinds 23/24) | compatibility | stalls the control log | **non-blocking in 0.7.0** |
| `lv:1`, kind 25 `SecretRotation` (T17) | write flip `WRITE_SECRET_ROTATION` | can't follow a rotated secret | flips in **0.7.0** as planned (T17-W1); 0.7.0 is required |
| `lv:1`, kind 26 `ServerAgeLimit` (G-52) | **safety** | ignores the limit and keeps keying minors | blocking until reader-enforced (C3), target 0.7.x |
| `adult-keys-v1` (B7-k K2) | **safety** | an old moderator re-keys an 18+ channel for minors too | as above |
| `WRITE_ZWJ_NAMES` (B23-z2) | write flip | drops a ZWJ name | the reader shipped long ago: **flip in 0.7.0** |
| `voiceP2p` (G-81) | product flag (AEC test), not a version gate | n/a | unchanged; out of scope |

- **"Non-blocking"** means: the `update-needed` error for these caps goes away, writes are allowed, and `getUpdateNeeded` stays for owners' information. The topic dialog's "need to update" text goes, and so does the matching text for reactions, rename/close and icon/description (dev-ui + UX).
- **C4:** `getUpdateNeeded` stays visible to owners and staff only, with the same `lv` information as today. Nothing new about members' versions is exposed.
- **C1 (SL ruling):** kinds 6, 7 and 14 (rename, close, leave) are read with authority by every core from 0.3.0 on. v0.2.x cores **skip** them: they keep honouring a departed admin and showing a renamed or closed server in their own view only, because up-to-date cores check authority when they apply a record and never apply those actions. QA's §4 check confirms that no pre-0.3.0 core is in any alpha server; if one is, lifecycle stays blocking until 0.7.1.
- **Why 0.7.0 and not later:** 0.6.0 clients already enforce `update.required` (RU1). 0.7.0 is required, so a 0.6.0 client stops syncing within its first check, at most ~2 minutes after start. Pre-0.6.0 clients have no gate; see §4.

### 3.3 Safety gates need the rule enforced by readers

- For a safety gate, a lagging **writer** is the risk, not a lagging reader. Required-on-launch shrinks the window to the grace, but doesn't close it.
- **For a compatibility gate**, "refused on receipt" means **not applied**. Signed records may still be stored and forwarded by the monotone storage gate, because forwarding them gives readers nothing.
- **C3, for a safety gate, "not applied" is not enough.** A record whose payload seals key material to a recipient (the adult-keys or age-limit re-keys) hands that key to anyone it reaches. An old moderator's write must give a minor's up-to-date device no usable key, either way:
  - up-to-date cores refuse to store or forward a key-carrying record that seals to a member the record isn't allowed to key (the storage gate, not only the fold); or
  - the minor's own core refuses to unseal it.
- dev-identity proposes which, in an SL-reviewed PR per gate, with tests. `adult-keys-v1` and the G-52 `lv:1` gate stay blocking until that reader is merged, and each gate is dropped only in the release after its reader ships.

### 3.4 How long to keep old-format readers

- **Readers stay forever** for any kind or format that may exist in a stored log. Logs are permanent signed history: a restore or a new device replays them from the start.
- **Old writers** go one release after the new writer is on (R+2).
- **Accepting new records in a superseded format** (written after its successor went required) may be refused from R+2 on. That's per feature, and the SL decides each case.

## 4. Rollout that fits 0.7.0

0.7.0 is already a required release (T17-W1, `--require-from 0.7.0`).

**In 0.7.0:**
1. **dev-updater:** check first at launch (§2.1), sync held, `LAUNCH_CHECK_TIMEOUT`, the bounded grace with the `unverified` state, G1–G4, and E1–E2 (§2.4). Also `publish-release.ps1` required by default with `-NotRequired` limited to a re-publish, the "never strand a platform" stop, and the re-sign runbook (§1). devops: the E3 expiry warning.
2. **voice-shell:** main's gate takes the new reasons `checking` and `unverified`, with the same read-only allow-list.
3. **dev-ui + UX:** the launch state "Checking for updates…" shows only if the check takes over 2 s, the "Can't check for updates" banner state, and removing the per-feature "members need to update" dialogs.
4. **dev-identity:** the four compatibility gates become non-blocking (§3.2), `WRITE_ZWJ_NAMES` flips, and the C2 marker ships if it isn't on main yet.
5. **QA:**
   - a 0.6.0 client against a 0.7.0 manifest stops syncing within its first check;
   - a launch with no network inside grace syncs, and past grace shows `unverified`;
   - a clock set back counts as past grace;
   - a topic set while a member is on 0.6.0 works for everyone up to date;
   - the 0.6.0 member's server shows the "update to keep syncing" state, then recovers after updating;
   - every alpha device is on 0.6.0 or later, and no pre-0.3.0 core is in any alpha server (C1).

**In 0.7.x:** reader-enforced safety rules, then drop `adult-keys-v1` and the `lv:1` age-limit gate (§3.3); phase 2 (§7), manifest first, then the payload.

**Pre-0.6.0 clients** (0.5.x and older) have no gate. They see 0.7.0's revocation only as the normal update banner. During the alpha that's the owner and a few friends: QA confirms every alpha device is on 0.6.0 or later before 0.7.0 ships. If one isn't, the four compatibility gates stay blocking until 0.7.1. Only that device would stall, so this is a courtesy, not a safety need.

## 5. Owners

| Part | Owner | Review |
|---|---|---|
| Release default, platform stop, re-sign runbook | dev-updater (scripts), devops (E3 expiry warning) | TL |
| Check first, sync held, grace, `unverified`, G1–G4, E1–E2 | dev-updater (`core/updater`, `core/api/src/update.rs`) | TL + SL |
| Main's gate reasons | voice-shell (`desktop/`) | TL + SL |
| Launch and banner states, dialogs removed | dev-ui, UX strings | TL, PO, UX |
| Gates non-blocking, ZWJ flip, C2 marker, C3 reader-enforced safety rules | dev-identity | TL + SL |
| Phase 2a manifest over `/mvs/manifest/1` (§7.2) | dev-updater (client), dev-sync-2 (protocol in `core/sync`), devops (relays) | TL + SL |
| Phase 2b payload over `/mvs/update/1` (§7.3) | dev-updater (fetch + verify), dev-sync-2 (protocol, caps), devops (relays) | TL + SL |
| Test plan (§4.5, §7.6) | QA | TL |

## 6. Security Lead answers (#700, recorded)

1. `GRACE` = 7 days: yes, with G1–G4 (§2.2).
2. An expired newest manifest counts for the launch gate: yes, bounded by E1–E3 (§1, §2.4).
3. The four compatibility gates open in 0.7.0 and the safety gates stay held: yes, with C1–C4 (§3).
4. The signed manifest from peers: yes, with P1–P5 (§7.2). P4 ("peers never serve artifacts") is what §7.3 asks to revisit, after the owner's direction for phase 2.

## 7. Phase 2: relay peers serve the update (owner direction, 2026-12-03)

**Owner's words:** "when a version is released, as soon as one user who is a relay moves to the new version, it asks the other users to update, and they take the version from that relay user."

So relay peers serve not only the signed manifest (phase 2a, already approved as P1–P5) but the signed update payload too (phase 2b). The release host (GitHub) becomes one source among others. **Not in 0.7.0:** it's a new protocol, a bulk transfer and a new install source, so it's 0.7.x: 2a first, then 2b.

### 7.1 The principle

The signature is the trust, not the transport. The pinned root key signs the manifest, and the manifest pins each platform's artifact by `sha256` and `size` (`core/updater/src/artifact.rs`). A payload from any peer is installed only after it hashes to the manifest's entry. A peer can withhold an update or waste bandwidth, but it can't forge one.

### 7.2 Phase 2a: the manifest from relays (`/mvs/manifest/1`)

The approved conditions, unchanged:
- **P1:** the bytes go through **the same verify path** as the release host's manifest: the same pinned keys, threshold, channel check and parser, with `deny_unknown_fields` and no second parser. G1 anti-rollback applies across all sources; the newest valid one wins.
- **P2:** an **expired** manifest from a peer never refreshes `last_verified_at` (E1 is for the release host only). Only a non-expired peer manifest counts. A withholding peer can then freeze a victim for at most the 14-day expiry plus grace, and only if it's the victim's only source. The core keeps trying the release host too.
- **P3:** pull only: request-response on the core's own initiative, no unsolicited push. The size is capped (the manifest's real bound, e.g. 64 KiB), with at most one request per peer per interval and only a few peers per check. A response over the cap, or a second response, is dropped without verifying. Nothing about the peer is logged beyond a count.
- **P5:** a core serves only the newest valid manifest it holds, verbatim, and serves nothing while `unverified`.

**How "it asks the other users to update" works, pull-only:** the relay doesn't push. Each core asks its connected relays:
- when a relay reservation is accepted (connect or reconnect);
- on every update check (hourly, or every 15 min while a check is failing).

A small `head` request returns only the served manifest's `issued_at` and version, as a fixed-size struct capped like the manifest response (P3), with no new parser beyond it. It's answered only to the R7 set (§7.3).

**R5:** `head` is a hint only. It never gates, never refreshes `last_verified_at` and never cancels anything; only a verified body counts. A lying `head` costs at most one body fetch per peer per check, and a peer whose body turns out older than its `head` claimed is dropped until the next check.

The core fetches the body only when that's newer than `highest_issued_at`. So when a relay updates, every core connected to it learns within its next check, at most about an hour, and at once on reconnect. A required release then gates as in §2.1, and the "Update" button fetches the payload as in §7.3.

**Serving the manifest** is on for every core (it's 64 KiB at most), as P5 says. The manifest is public data, so any connected peer may have it; `head` and the payload go only to the R7 set.

### 7.3 Phase 2b: the payload from relays (`/mvs/update/1`)

**This revisits P4** ("peers never serve artifacts"). The Security Lead agreed in #721: a peer may serve an artifact, under these rules and R1–R10.

**Who serves:**
- Our relays and relay-in-app users (#561), only. They already accept bandwidth for others and keep a direct connection with the cores that use them. A member who isn't a relay doesn't serve payloads.
- **R9, decided:** serving is on by default for the infra relays.
  - **For relay-in-app users it's also on by default, with a 4 GiB/day default cap.** Owner, 2026-12-03: "yes, if it's verified and secure; it can be the default." The default holds only with R1–R10 met.
  - The cap and its control are visible in the relay settings, where the user can lower the cap or turn serving off.
  - The cap must exist and be enforced: it's the security bound.
- A serving core serves only what it holds **verified**: the artifact it downloaded and verified for its own install (its own platform), kept under the update directory until the next version replaces it. It never serves a platform it hasn't verified, and never anything while `unverified`.
- **R3:** before it opens an upload, the serving core re-checks the stored artifact's `sha256` against its current verified manifest, caching the result per file.
  - If it doesn't match, it serves nothing and deletes the file.
  - The file is opened only by the fixed name derived from that manifest's `(version, platform)`, never from anything in the request.
- The infra relays (`infra/relay`) may hold every platform's artifact for the current release, fetched and verified by the same `store_artifact` path; devops decides.

**Who fetches, and how:**
- Only after a verified, non-expired manifest names a newer version for this platform (E2: an expired manifest never starts a download).
- Only over a **direct** connection to the relay (the peer that holds our reservation), never over a circuit. Circuits are capped in bytes and time, and a circuit transfer would load a third party.
- Bytes stream into `store_artifact`, which already reads at most `size + 1`, hashes on the way, and leaves nothing under the final name on failure. Nothing is executed or unpacked before the hash matches. **R1:** install then follows exactly the same `store_artifact` → staging → install path as a release-host download, with no source flag that changes any check. Where the platform has its own signature check (Authenticode, codesign), a peer payload passes it the same way: the same rule, never a looser one.
- **One source per attempt.** The manifest has no per-chunk hashes, and adding a field would break every installed reader (`deny_unknown_fields`). So a failed hash can't be pinned on a chunk.
- **R2:** a resume from an offset is allowed with the same peer only.
  - If the final hash fails, the whole partial file is deleted, not just the tail, and that peer is dropped for this version.
  - A peer that sends more than `size` bytes is dropped at once.
- **Order:** connected relays that advertise the version (from `head`), at most 2 tries, then the release host. If any source fails, the next one is tried.
- **R4:** the release host is never skipped or slowed. Peer failures don't count toward its backoff or toward the check's failure state, so a user who reaches GitHub is never worse off than without phase 2.

**Caps (serving side):**
- At most 2 uploads at once, and 1 per requesting peer.
- Per requesting peer: at most 2 × the artifact's size per day (one retry). This per-peer state is kept in memory only, keyed by peer id and cleared daily, never in store.db (R6).
- A daily upload total, default 4 GiB (R9), shown in the relay settings and lowered or turned off there. Past it, the core answers "busy" and the requester moves on.
- **R7:** only to peers on a direct connection that hold, or are making, a reservation with this relay, or that share an open server with this core. It's checked against current state when the request arrives, for `head` and the payload alike. Not to any peer on the internet.
- **R8:** requests are `(version, platform)` only, and must equal the serving core's own verified manifest entry; otherwise the answer is "not held". The request is never a path, and there's no listing.

**Caps (fetching side):**
- One payload download at a time; a source that's idle for 30 s is dropped.
- The size cap is the manifest's `size`.
- **R6:** neither side logs the other's peer id, IP or version: only counts and outcomes.

**Privacy (acceptable, SL):**
- The serving relay learns that the requester runs an older version on a given platform, and when it updates. A relay already sees the requester's IP and connection times, and the version is the same thing the release host learns today.
- A relay's own version is visible only to its R7 set, through `head`. Always-required updates keep that window short.

### 7.4 Why bother, given the release host exists

- The owner's no-central-server rule: with 2a and 2b, a blocked or down release host delays nobody who reaches a relay.
- Every user taking the release at once is spread over relays rather than a single host.
- It's a step toward relays carrying the network's own updates, in line with the owner's relay direction.

### 7.5 Not in scope

- Delta or partial updates.
- Serving across circuits, or from members who aren't relays.
- Any second trust path: no peer key, no "trusted relay" list. The pinned root key is the only trust.

### 7.6 Tests

- **2a:** an older or expired manifest from a peer refreshes nothing; one over the cap is dropped without verifying; a second response is dropped; a `head` newer than `highest_issued_at` leads to exactly one body fetch.
- **2b:**
  - a payload with one flipped byte fails the hash, nothing is left under the final name, and the next source is tried;
  - a payload one byte over `size` is refused;
  - a server past its daily cap answers "busy" and the requester falls back to the release host;
  - an `unverified` core serves nothing;
  - nothing goes over a circuit.
- **R10, before any 2b code:** a threat-model row in `docs/security/threat-model.md` (SL), and these tests too:
  - a lying `head` leads to one fetch, then the peer is dropped;
  - a requester outside the R7 set is refused, for `head` and the payload;
  - a stored artifact that fails the R3 re-hash isn't served and is deleted;
  - a resume whose final hash fails leaves nothing behind;
  - peer failures don't change the release-host check state.

### 7.7 Security Lead answers (#721, recorded)

1. Relays may serve artifacts (revisiting P4): yes, with R1–R4 and R8.
2. The `head` request: yes, as a hint only (R5), answered only to the R7 set.
3. What a relay learns about its requesters: acceptable, with R6.
4. Who may fetch: reservation holders and co-members only (R7). The manifest itself may go to anyone connected.

R9 was the owner's call, since it spends users' home bandwidth. Decided on 2026-12-03: on by default for relay-in-app users, with a 4 GiB/day default cap (§7.3).
