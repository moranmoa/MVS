# Live release smoke

This runs a release's Linux `mvs-core` twice, as the owner and as a member. The two copies sit on separate Docker networks, so they can meet only through the **live relay** named in that release's own `resources/mvs-config.json`.

It runs 10 rounds. In each round, A creates a server, B joins it by invite, and a message goes each way. It reports the time to join and the time to first message.

```bash
MVS_LIVE_SMOKE_OK="<the manager's OK for this run>" TAG=v0.3.0 bash qa/live-smoke/run.sh
```

## Conditions (tech lead, #281)

- **QA only, after a release, with the manager's OK for each run.**
  - The script refuses to start without `MVS_LIVE_SMOKE_OK`. Its value goes into the output, so the run's report says who approved it.
  - It never runs in CI: the script exits when `CI` or `GITHUB_ACTIONS` is set. No workflow calls it.
- **No relay address or IP in the output.** Everything the script prints, and the logs it saves, go through `mask()`. That function hides:
  - the relay's host;
  - multiaddr hosts;
  - peer IDs;
  - IPv4 and IPv6 addresses.

  The real address stays only in the git-ignored `.build/` (the release's config). Never paste raw container logs anywhere.

## What it uses

- `qa/upgrade/run.sh` downloads the release's `linux-x86_64.tar.gz` and checks it against `SHA256SUMS`.
- Each side runs in the `mvs-voice-e2e-app` image (Node, a session D-Bus and a test keyring) with a temp data dir. `IMAGE=mvs-live-smoke` uses the small image from this folder's `Dockerfile` instead (`docker build -t mvs-live-smoke qa/live-smoke`).

## Two machines

To put side B on another machine and network (for example a second relay), run one side on each machine:

- `SIDES=a` on one, `SIDES=b` on the other.
- `RV_DIR=<folder both machines sync>` and the same `RUN_ID` on both. The rendezvous files (invites, timings) go in `RV_DIR/RUN_ID`; each side waits up to 300 s for the other's file, so start both within a few minutes.
- `CORE_TGZ=<mvs-…-linux-x86_64.tar.gz>` with `CORE_SHA256=<sha256>` runs a CI-built core (e.g. from a release dry run on main) instead of `TAG`'s release. The run stops if the sha256 doesn't match, so both machines provably run the same core. Without it, the script uses `TAG`'s release core, or whatever is already staged in `qa/upgrade/.build/<TAG>/` (`mvs-core` plus `resources/mvs-config.json`). Pass the core explicitly when the version matters.
- `CFG_B=<path>` (or `CFG_A`) gives a side its own `mvs-config.json`, e.g. one that names another relay. Keep that file out of git, and keep `RV_DIR` out of any public share: the invite links are in it until the run ends.
- Each side still needs the manager's OK (`MVS_LIVE_SMOKE_OK`) and Docker: never run a test `mvs-core` natively on a machine with MVS installed. Its keychain entry names are fixed, so it would use that machine's real identity. In Docker it gets a throwaway keyring.
- Give both `CFG_A` and `CFG_B` on both machines: `mask()` hides the hosts of both configs, and either side's log can name the other side's relay.
- Use a new `RUN_ID` per run: a side refuses a folder that still has its own files from an earlier run.
- Each receiver watches its core for the message from the moment it could be sent and stamps the arrival on its own clock, so the folder sync isn't timed. B→A and A→B still compare two machines' clocks: sync both first. Join and key-wait times are measured on B alone.
- `live.mjs` speaks the core's stdin/stdout line protocol and drops the core's stderr.

## Pasted invite (two machines, no shared folder)

`INVITE_MODE=paste` runs one side per machine with no synced folder. You copy one invite link from side A's terminal to side B; everything else goes through MVS itself.

- **Side A** creates the round-1 server and shows its invite link on its terminal, between `===` lines. The link is never written to a log. A then waits up to `JOIN_WAIT_S` (default 1800 s) for B's first message.
- **Side B** takes the link as `MVS_INVITE='<link>'`. In a terminal that can prompt, it asks for the link instead. B joins, and the rounds run:
  - A posts each next round's invite, its own turnaround, and finally `end` in the round-1 server's channel.
  - B answers `done`, so A stays up until B has the last reply.
- **The number of rounds is A's `ROUNDS`.** B follows A.
- **Each side prints its own `summary a:` / `summary b:` line** (JSON) and saves `rows-<side>.json` in its own `.build/` run folder. No file goes between the machines.
- **Every time uses one clock**, so the machines' clocks don't need to match:
  - B: join time, key wait, and the round trip (hello really sent → A's reply listed);
  - A: its turnaround (hello listed → reply sent).
  - B's "each way" is (round trip − A's turnaround) / 2.
- **`RUN_ID`** is optional. Side A makes a short one and names its servers `live smoke <RUN_ID> <round>`, so B's log shows that it joined this run.
- **Side B passes the link into its container as an environment variable**, so `docker inspect` on that machine shows it while the run lasts. The container is removed at the end. That's fine for a throwaway test server, but don't share `docker inspect` output from a running side B.
- **Treat the invite link as private.** It lets anyone join that run's test server, and it can carry relay hints. Send it to the other machine through a private channel, and don't paste it into an issue or a note. The test identities and servers live in temp folders inside the containers and go away with them.
- **The relay addresses come from `CFG_A` / `CFG_B`**, files you keep outside git (see "Two machines"). They are not in this repo.

### Laptop steps (side B), pasted-invite mode

The machine needs Docker Desktop (WSL2) and Git for Windows; use Git Bash. Before the slot:

1. Check Docker: `docker run --rm hello-world`.
2. Get the repo and build the small image:
   ```bash
   git clone https://github.com/moranmoa/MVS.git ~/MVS && cd ~/MVS && docker build -t mvs-live-smoke qa/live-smoke
   ```
3. Put three files from the person running side A in a private folder, for example `~/mvs-live`:
   - `cfg-a.json` and `cfg-b.json` (the relay configs);
   - the core tarball;
   - its sha256.

At the slot:

4. Side A starts first and shows the invite link.
5. Run side B, with the link in single quotes:
   ```bash
   cd ~/MVS && MVS_LIVE_SMOKE_OK="<the manager's OK for this run>" INVITE_MODE=paste SIDES=b IMAGE=mvs-live-smoke JOIN_LOG=1 \
     CORE_TGZ=~/mvs-live/<core>.tar.gz CORE_SHA256=<sha256> \
     CFG_A=~/mvs-live/cfg-a.json CFG_B=~/mvs-live/cfg-b.json \
     MVS_INVITE='<the link from side A>' bash qa/live-smoke/run.sh
   ```
6. Wait for the result. A run of 10 rounds takes about a minute after the join. Send back the lines from `b: core` to `summary b:`. They are masked: no IPs, peer IDs or links.

Afterwards, delete `~/mvs-live`, and clear the link from the shell history (`history -c`).

## Update checks (`--update-root`)

`live.mjs` passes `--update-root <new temp folder>`, as the packaged app does. On a core from 0.7.0 on, the core then runs its launch check against the public update manifest:
- `live.mjs` waits for the launch check to settle, up to 30 s;
- it stops with a clear error if the core is still held;
- it also stops if the manifest revokes this version (`update required: …`). Without this, the first `createServer` would fail with `update-required`.

The temp folder is new for every run: no update is ever downloaded into it or installed.

Cores from tags before 0.7.0 have no launch check. They print no "launch check settled" line, and there is nothing to wait for. With `--update-root` they still run their background update check. So once a later release revokes such a version (every release is required), the core can turn read-only during the run, and the round fails with `update-required`. For a baseline run of an old tag, expect that, or use the newest release.

## The first send after a join (#285)

Up to v0.3.0, the joiner's first `sendMessage` right after a join got `not-allowed` once, and worked about 0.5 s later. #285 fixed this in v0.3.1. `live.mjs` now reports each round's first send as `OK`, or as `FAIL` with the number of refusals. It still retries for up to 60 s, so the remaining rounds can run.

## The channel-key wait (#288)

Since #288, a member's first send right after a join can return at once as `pending-…`: the core holds it until a moderator's re-key brings the channel key, then sends it and fires `message.updated` with `replaces`. Before this split, B→A included that wait.

`live.mjs` now times the two apart:
- **B key wait:** from `sendMessage` to the `replaces` update, or "not held" when the send was not pending.
- **B→A and A→B:** from the moment the message really went out to the moment the other side lists it.

A held send that fails or waits over 150 s ends the round as a FAIL. `rows-a.json` has `bKeyWait`, `bToA`, `aToB` and `aKeyWait` (always null, since an owner never gets a pending send).

Results before this change (up to v0.6.0) count B→A with the key wait in.

## Results

- **v0.3.0, 2026-11-10:** 10/10 joins in 0.5–2.7 s. First message B→A 104–291 ms, A→B 106–303 ms.
- **v0.3.1, 2026-11-10:** 10/10 joins in 0.3–0.5 s. The first send right after a join succeeded in 10/10 rounds, in 110–121 ms (#285). First message B→A 60–260 ms, A→B 47–246 ms.
