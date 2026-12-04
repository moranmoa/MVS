// 0.7.0 launch gate on a real mvs-core built with MVS_APP_VERSION (so in-app
// update is on and the launch check runs), one case per container:
//   CASE=offline   first start, no network      -> opens (first run counts as verified now)
//   CASE=online    first start, network         -> the check reaches the alpha manifest; opens
//   CASE=stale     no network, last verified 8 days ago -> held 'unverified' ("Can't check for updates")
// No relay: nothing here touches a live or test relay. The core's stderr is
// kept (it has no addresses without --relay) and printed after "core:".
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const CASE = process.env.CASE;
const DAY = 86_400;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failed = 0;
const result = (ok, what, detail = '') => {
  if (!ok) failed++;
  console.log(`${ok ? 'PASS' : 'FAIL'} ${CASE}: ${what}${detail ? ` (${detail})` : ''}`);
};

const launchFile = join(process.env.XDG_DATA_HOME || join(process.env.HOME, '.local', 'share'), 'MVS', 'update', 'launch.json');
if (CASE === 'stale') {
  mkdirSync(join(launchFile, '..'), { recursive: true });
  const at = Math.floor(Date.now() / 1000) - 8 * DAY;
  writeFileSync(launchFile, JSON.stringify({ lastVerifiedAt: at, highestIssuedAt: 0 }));
} else if (existsSync(launchFile)) {
  console.log(`FAIL ${CASE}: not a first start, ${launchFile} exists`);
  process.exit(1);
}

const root = mkdtempSync(join(tmpdir(), 'mvs-root-'));
const data = mkdtempSync(join(tmpdir(), 'mvs-data-'));
const t0 = Date.now();
const child = spawn('/core/mvs-core', ['--data-dir', data, '--update-root', root], { stdio: ['pipe', 'pipe', 'pipe'] });
createInterface({ input: child.stderr }).on('line', (l) => console.log(`core: +${Date.now() - t0} ms ${l}`));
const waiting = new Map();
const holds = [];
let next = 1;
createInterface({ input: child.stdout }).on('line', (line) => {
  let m;
  try {
    m = JSON.parse(line);
  } catch {
    return;
  }
  if (m.event === 'update.hold') holds.push({ at: Date.now() - t0, ...m.payload });
  if (m.id === undefined || !waiting.has(m.id)) return;
  const { resolve } = waiting.get(m.id);
  waiting.delete(m.id);
  resolve(m.error ? { error: m.error } : { ok: m.ok });
});
const call = (cmd, args = {}) =>
  new Promise((resolve) => {
    const id = next++;
    waiting.set(id, { resolve });
    child.stdin.write(`${JSON.stringify({ id, cmd, args })}\n`);
  });

try {
  const first = (await call('getAppInfo')).ok;
  console.log(`${CASE}: core ${first.version}, channel ${first.updateChannel}, hold at start ${first.updateHold ?? 'none'}`);
  result(first.version === '0.7.0', 'the core runs as a packaged 0.7.0 (update on)', first.version);
  // LAUNCH_CHECK_TIMEOUT is 15 s; give it 30.
  let info = first;
  while (info.updateHold === 'checking' && Date.now() - t0 < 30_000) {
    await sleep(250);
    info = (await call('getAppInfo')).ok;
  }
  const settledMs = Date.now() - t0;
  console.log(`${CASE}: hold settled to ${info.updateHold ?? 'none'} after ${settledMs} ms; update.hold events ${JSON.stringify(holds)}`);
  const launch = existsSync(launchFile) ? JSON.parse(readFileSync(launchFile, 'utf8')) : null;
  const iso = (s) => (s ? new Date(s * 1000).toISOString() : 'none');
  console.log(`${CASE}: launch.json lastVerifiedAt ${iso(launch?.lastVerifiedAt)}, highestIssuedAt ${iso(launch?.highestIssuedAt)}`);

  await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate: '1990-01-01' } });
  // As live.mjs: the recovery-word check comes before any server (recovery-check-required).
  const words = (await call('getRecoveryWords')).ok ?? [];
  const pos = (await call('getRecoveryChallenge')).ok?.positions ?? [1, 5, 9];
  await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
  const created = await call('createServer', { input: { name: 'launch check', ageRestriction: 'none' } });
  const reads = await call('listServers');

  if (CASE === 'stale') {
    result(info.updateHold === 'unverified', 'held as unverified ("Can\'t check for updates")', info.updateHold ?? 'none');
    result(Number.isSafeInteger(info.updateLastVerifiedAt), 'getAppInfo has lastVerifiedAt for Details', String(info.updateLastVerifiedAt));
    result(created.error?.code === 'update-required', 'read-only: createServer is refused', JSON.stringify(created.error ?? 'created'));
    result(!reads.error, 'reads still work (listServers)', reads.error ? JSON.stringify(reads.error) : '');
  } else {
    result(info.updateHold == null, 'the launch check settles and the app opens (no hold)', `${info.updateHold ?? 'none'} after ${settledMs} ms`);
    result(!created.error && !!created.ok?.id, 'not read-only: createServer works', JSON.stringify(created.error ?? 'created'));
    result(launch !== null, 'launch.json written (the first-run record)');
    if (CASE === 'online') {
      // Verified: E1 caps lastVerifiedAt at the manifest's expires_at, and highestIssuedAt is the manifest's.
      result((launch?.highestIssuedAt ?? 0) > 0, 'the alpha manifest verified (highestIssuedAt set)', iso(launch?.highestIssuedAt));
      const left = launch ? launch.lastVerifiedAt + 7 * DAY - Math.floor(Date.now() / 1000) : 0;
      console.log(`${CASE}: grace from this record ends ${iso(launch?.lastVerifiedAt + 7 * DAY)} (${(left / 3600).toFixed(1)} h from now)`);
    } else {
      result((launch?.highestIssuedAt ?? -1) === 0, 'nothing verified (no network): first run counts as now');
    }
  }
} catch (e) {
  result(false, `error ${e.message}`);
}
child.stdin.end();
console.log(`${CASE}: ${failed ? `FAIL (${failed})` : 'all PASS'}`);
process.exit(failed ? 1 : 0);
