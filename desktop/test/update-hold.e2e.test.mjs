// 0.7.0 launch gate (#712, #714), end to end with the fake core: while the
// core holds sync ('unverified' here), main reports it on update.gate with
// required false and keeps the page read-only; the core's update.hold null
// opens it again. Needs a display: run in Docker with `docker compose run --rm test`.
import test, { before, after } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { _electron as electron } from 'playwright-core';

const FAKE_CORE = fileURLToPath(new URL('./fake-core.js', import.meta.url));
const PROFILE = mkdtempSync(join(tmpdir(), 'mvs-e2e-hold-'));
const CORE_DIR = join(PROFILE, 'core');
const LAST = 1_700_000_000_000;

let app;
let page;

const until = async (cond, ms = 15_000) => {
  const end = Date.now() + ms;
  while (!(await cond().catch(() => false))) {
    if (Date.now() > end) return false;
    await new Promise((r) => setTimeout(r, 50));
  }
  return true;
};
const invoke = (cmd, args = []) => page.evaluate(([c, a]) => window.mvs.invoke(c, a), [cmd, args]);
const gate = () => page.evaluate(() => window.mvs.updateGate());

before(async () => {
  mkdirSync(CORE_DIR, { recursive: true });
  writeFileSync(join(CORE_DIR, 'fake-hold.json'), JSON.stringify({ updateHold: 'unverified', updateLastVerifiedAt: LAST, clearAfterMs: 6000 }));
  app = await electron.launch({ args: ['.'], env: { ...process.env, MVS_CORE_PATH: FAKE_CORE, MVS_TEST_USER_DATA: PROFILE } });
  page = await app.firstWindow();
  await page.waitForLoadState('domcontentloaded');
});

after(async () => {
  await app?.close().catch(() => {});
  rmSync(PROFILE, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

test('unverified: update.gate says why, required false, with lastVerifiedAt; reads pass, writes wait', async () => {
  assert.ok(await until(async () => (await gate())?.reason === 'unverified'), 'main mapped the hold');
  const g = await gate();
  assert.equal(g.required, false);
  assert.equal(g.active, true);
  assert.equal(g.lastVerifiedAt, LAST);
  assert.deepEqual(await invoke('sendMessage', ['c1', 'hi']), { error: { code: 'update-required' } });
  assert.deepEqual(await invoke('joinServer', ['mvs://join/x']), { error: { code: 'update-required' } });
  for (const [cmd, args] of [
    ['listServers', []],
    ['getMessages', ['c1', 0, 10]],
    ['getAppInfo', []],
  ]) {
    assert.notEqual((await invoke(cmd, args))?.error?.code, 'update-required', cmd);
  }
});

test("the core's update.hold null opens the app again", async () => {
  assert.ok(await until(async () => (await gate())?.active === false, 20_000), 'cleared');
  const g = await gate();
  assert.equal(g.reason, null);
  assert.equal(g.lastVerifiedAt, null);
  assert.notEqual((await invoke('sendMessage', ['c1', 'hi']))?.error?.code, 'update-required');
});
