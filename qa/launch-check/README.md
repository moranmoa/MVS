# Launch check on a real core (0.7.0)

This checks the 0.7.0 launch gate (`docs/design/always-required-update.md` §2, `docs/ux/specs/launch-update-check.md`) on a real `mvs-core`, with each case in a fresh Docker container. It uses no relay.

```bash
CORE=qa/upgrade/.build/<label>/mvs-core bash qa/launch-check/run.sh            # all three
CORE=... bash qa/launch-check/run.sh offline online                            # some
```

`CORE` must be built with `MVS_APP_VERSION` set, for example `MVS_APP_VERSION=0.7.0 cargo build --release --locked -p api --bin mvs-core` (in Docker). Without it, in-app update is off and the launch check never runs. `run.sh` passes `--update-root`, as the packaged shell does.

| Case | Network | Expected |
|---|---|---|
| `offline` | `--network none`, first start | The check fails (`offline`). First run counts as verified now (§2.2), so the app opens: no hold, and `createServer` works. |
| `online` | Docker bridge, first start | The check reaches the public alpha manifest. A verified manifest counts (`highestIssuedAt` set), and the app opens. The script prints when the grace from that record ends. |
| `stale` | `--network none`, `launch.json` last verified 8 days ago | Held as `unverified` ("Can't check for updates"): `getAppInfo` has `lastVerifiedAt`, `createServer` gives `update-required`, and reads still work. |

The banner itself, and main's read-only gate on top of `update.hold`, are covered by `ui/src/test/launchUpdateCheck.test.tsx` and `desktop/test/update-hold.e2e.test.mjs` (Docker).

## Note on the `online` case

An expired manifest still counts for the launch gate, but only up to its `expires_at` (E1). When the live alpha manifest has expired, the `online` case logs `the launch check failed: check-clock`, and its grace ends 7 days after that expiry. After that, a first start with network is held as `unverified` until the owner re-signs the manifest.
