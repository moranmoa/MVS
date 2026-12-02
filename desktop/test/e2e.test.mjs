// Launches the real app (Electron + ui/dist) and checks the security settings
// from the inside. Needs a display: run in Docker with
//   docker compose run --rm test
import test, { after, before } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { isAbsolute, join, relative } from 'node:path';
import { _electron as electron } from 'playwright-core';

const FAKE_CORE = fileURLToPath(new URL('./fake-core.js', import.meta.url));
// A throwaway profile: never the real app's profile or its single-instance lock.
const PROFILE = mkdtempSync(join(tmpdir(), 'mvs-e2e-'));

let app;
let page;

before(async () => {
  app = await electron.launch({ args: ['.'], env: { ...process.env, MVS_CORE_PATH: FAKE_CORE, MVS_TEST_USER_DATA: PROFILE } });
  page = await app.firstWindow();
  await page.waitForFunction(() => document.querySelector('#root')?.children.length > 0, null, { timeout: 30_000 });
});

after(async () => {
  await app?.close();
  rmSync(PROFILE, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

test('the app runs in the throwaway test profile', async () => {
  const userData = await app.evaluate(({ app: a }) => a.getPath('userData'));
  assert.equal(userData, PROFILE);
  // Under the OS temp dir, never the installed app's profile.
  const rel = relative(realpathSync(tmpdir()), realpathSync(userData));
  assert.ok(rel && !rel.startsWith('..') && !isAbsolute(rel), `${userData} is not under ${tmpdir()}`);
});

test('the UI renders from app://mvs', async () => {
  assert.equal(await page.evaluate(() => location.origin), 'app://mvs');
});

test('window preferences as configured', async () => {
  const prefs = await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.getLastWebPreferences());
  assert.equal(prefs.sandbox, true);
  assert.equal(prefs.contextIsolation, true);
  assert.equal(prefs.nodeIntegration, false);
  assert.equal(prefs.webSecurity, true);
  assert.equal(prefs.webviewTag, false);
  const policy = await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].webContents.getWebRTCIPHandlingPolicy());
  assert.equal(policy, 'default_public_and_private_interfaces');
});

test('no Node or Electron in the page', async () => {
  const seen = await page.evaluate(() => [typeof require, typeof process, typeof module, typeof globalThis.electron]);
  assert.deepEqual(seen, ['undefined', 'undefined', 'undefined', 'undefined']);
});

test('the CSP header is sent and enforced', async () => {
  const csp = await page.evaluate(async () => (await fetch('/index.html')).headers.get('content-security-policy'));
  assert.match(csp, /default-src 'none'/);
  assert.match(csp, /frame-ancestors 'none'/);
  // (eval cannot be tested from here: DevTools-evaluated code is exempt.)
  const result = await page.evaluate(
    () =>
      new Promise((resolve) => {
        document.addEventListener('securitypolicyviolation', (e) => resolve({ ran: !!window.__inline, blocked: e.violatedDirective }), { once: true });
        const s = document.createElement('script');
        s.textContent = 'window.__inline = 1';
        document.head.append(s);
        setTimeout(() => resolve({ ran: !!window.__inline, blocked: null }), 1000);
      }),
  );
  assert.equal(result.ran, false, 'inline script must not run');
  assert.match(result.blocked ?? '', /script-src/);
});

test('no network: fetch to the web fails', async () => {
  const failed = await page.evaluate(() => fetch('https://example.org/').then(() => false, () => true));
  assert.equal(failed, true);
});

test('path traversal over app:// gets nothing', async () => {
  const status = await page.evaluate(async () => (await fetch('/%2e%2e/%2e%2e/%2e%2e/etc/passwd')).status);
  assert.equal(status, 404);
});

test('window.open is denied', async () => {
  const opened = await page.evaluate(() => window.open('file:///etc/passwd') !== null);
  assert.equal(opened, false);
  assert.equal(await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows().length), 1);
});

test('navigation away is blocked', async () => {
  await page.evaluate(() => {
    location.href = 'https://example.org/';
  });
  await page.waitForTimeout(1000);
  assert.equal(await page.evaluate(() => location.origin), 'app://mvs');
});

const permissionState = (name) => page.evaluate((n) => navigator.permissions.query({ name: n }).then((s) => s.state, (e) => e.name), name);
const until = async (cond, ms = 5_000) => {
  const end = Date.now() + ms;
  while (!(await cond())) {
    if (Date.now() > end) return false;
    await new Promise((r) => setTimeout(r, 50));
  }
  return true;
};
/** A real key event through Electron's input pipeline (Playwright's skip before-input-event). */
const key = (type, keyCode) =>
  app.evaluate(({ BrowserWindow }, [t, k]) => BrowserWindow.getAllWindows()[0].webContents.sendInputEvent({ type: t, keyCode: k }), [type, keyCode]);

test('permissions are refused, except the microphone during a call', async () => {
  // V-C2: no call, no microphone.
  assert.notEqual(await permissionState('microphone'), 'granted');
  const outside = await page.evaluate(() => navigator.mediaDevices.getUserMedia({ audio: true }).then((s) => (s.getTracks().forEach((t) => t.stop()), 'granted'), (e) => e.name));
  assert.notEqual(outside, 'granted');
  // In a call: the microphone is ours (whether a device exists is up to the
  // machine); the camera and screen capture stay refused.
  const joined = await page.evaluate((id) => window.mvs.invoke('joinCall', [id]), 'c'.repeat(64));
  assert.equal(joined.ok?.participants?.length, 1, JSON.stringify(joined));
  assert.equal(await permissionState('microphone'), 'granted');
  assert.notEqual(await permissionState('camera'), 'granted');
  const cam = await page.evaluate(() => navigator.mediaDevices?.getUserMedia({ video: true }).then(() => 'granted', (e) => e.name) ?? 'no-api');
  assert.notEqual(cam, 'granted');
  const screen = await page.evaluate(() => navigator.mediaDevices?.getDisplayMedia({ video: true }).then(() => 'granted', (e) => e.name) ?? 'no-api');
  assert.notEqual(screen, 'granted');
  const notif = await page.evaluate(() => Notification.requestPermission());
  assert.notEqual(notif, 'granted');
  // Leaving shuts it again.
  assert.deepEqual(await page.evaluate(() => window.mvs.invoke('leaveCall', [])), { ok: null });
  assert.notEqual(await permissionState('microphone'), 'granted');
});

test('the microphone shuts when the core ends the call', async () => {
  // The fake core ends a call in channel e…e by itself 300 ms after the join.
  const joined = await page.evaluate((id) => window.mvs.invoke('joinCall', [id]), 'e'.repeat(64));
  assert.ok(joined.ok, JSON.stringify(joined));
  assert.equal(await permissionState('microphone'), 'granted');
  assert.ok(await until(async () => (await permissionState('microphone')) !== 'granted'), 'still granted after the call ended');
});

// Legacy desktop capture through getUserMedia (chromeMediaSource 'desktop')
// can ask for 'media' with audio only; on Windows that is all system sound.
// None may give a stream. Each case runs in its own throwaway window of our
// origin (same session, same handlers): on Windows, desktop audio alone
// crashes that renderer before any permission request reaches main (seen
// with Electron 44); a crash gives no stream, so it passes too.
test('legacy desktop capture never gives a stream', async () => {
  const desktop = (chromeMediaSourceId) => ({ mandatory: { chromeMediaSource: 'desktop', ...(chromeMediaSourceId ? { chromeMediaSourceId } : {}) } });
  const cases = [
    ['desktop audio', { audio: desktop() }],
    ['desktop audio + video', { audio: desktop(), video: desktop() }],
    ['desktop audio, screen:0:0', { audio: desktop('screen:0:0') }],
    ['desktop audio + video, screen:0:0', { audio: desktop('screen:0:0'), video: desktop('screen:0:0') }],
  ];
  for (const [label, constraints] of cases) {
    const opened = app.waitForEvent('window');
    await app.evaluate(({ BrowserWindow }) => {
      const w = new BrowserWindow({ show: false, webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false } });
      w.loadURL('app://mvs/index.html');
    });
    const probe = await opened;
    await probe.waitForLoadState('domcontentloaded');
    const crashed = new Promise((resolve) => probe.once('crash', () => resolve('crashed')));
    const got = await Promise.race([
      probe
        .evaluate(
          (c) =>
            navigator.mediaDevices.getUserMedia(c).then(
              (s) => {
                const live = s.getTracks().filter((t) => t.readyState === 'live').length;
                for (const t of s.getTracks()) t.stop();
                return `stream with ${live} live track(s)`;
              },
              (e) => `rejected: ${e.name}`,
            ),
          constraints,
        )
        .catch(() => 'crashed'),
      crashed,
      new Promise((resolve) => setTimeout(() => resolve('no answer in 15 s'), 15_000)),
    ]);
    await probe.close().catch(() => {});
    assert.match(got, /^(rejected: |crashed$)/, `${label}: ${got}`);
  }
  // Our own page is untouched.
  assert.equal(await page.evaluate(() => location.origin), 'app://mvs');
});

test('the page sees only copyText, invoke, notify, onEvent, the core-down actions and the title bar', async () => {
  const keys = await page.evaluate(() => Object.keys(window.mvs).sort());
  const frame = process.platform === 'darwin' ? [] : ['windowControl', 'windowFrame'];
  assert.deepEqual(keys, ['copyText', 'invoke', 'lock', 'notify', 'onEvent', 'openLogsFolder', 'platform', 'retryCore', 'setPushToTalk', 'checkUpdate', 'setUiLanguage', 'setUnreadCount', 'updateGate', 'voice', ...frame].sort());
  assert.deepEqual(await page.evaluate(() => Object.keys(window.mvs.lock).sort()), ['clear', 'config', 'now', 'set', 'state', 'unlock']);
  assert.equal(await page.evaluate(() => window.mvs.platform), process.platform);
  // G-81: voice frames: send and one listener, nothing else.
  assert.deepEqual(await page.evaluate(() => Object.keys(window.mvs.voice).sort()), ['onFrame', 'send']);
  // Not in a call: a frame from the page goes nowhere (main refuses it).
  await page.evaluate(() => window.mvs.voice.send({ callId: 'a'.repeat(32), seq: 1, ts: 0, data: '' }));
  assert.equal(await page.evaluate(() => typeof window.ipcRenderer), 'undefined');
});

test('push-to-talk: only the chosen key, only in a call, released after 200 ms (G-74)', async () => {
  for (const bad of [null, 'KeyV', [], { key: 'MetaLeft' }, { key: 'v' }, { globalMute: 'M' }, { globalMute: 'Super+M' }, { globalMute: 'CommandOrControl+C' }, { globalMute: 'Alt+F4' }, { globalMute: 'Shift+F10' }]) {
    assert.equal(await page.evaluate((s) => window.mvs.setPushToTalk(s), bad), 'invalid', JSON.stringify(bad));
  }
  assert.equal(await page.evaluate(() => window.mvs.setPushToTalk({ key: 'KeyV', globalMute: null })), 'ok');
  await page.evaluate(() => {
    window.__ptt = [];
    window.__pttOff = window.mvs.onEvent((name) => name.startsWith('ptt.') && window.__ptt.push(name));
  });
  // Not in a call: nothing.
  await key('keyDown', 'V');
  await key('keyUp', 'V');
  await new Promise((r) => setTimeout(r, 400));
  assert.deepEqual(await page.evaluate(() => window.__ptt), []);
  // In a call: down, then up after the release delay; other keys say nothing.
  assert.ok((await page.evaluate(() => window.mvs.invoke('joinCall', ['c'.repeat(64)]))).ok);
  await key('keyDown', 'B');
  await key('keyUp', 'B');
  await key('keyDown', 'V');
  await new Promise((r) => setTimeout(r, 100));
  assert.deepEqual(await page.evaluate(() => window.__ptt), ['ptt.down']);
  await key('keyUp', 'V');
  await new Promise((r) => setTimeout(r, 50));
  assert.deepEqual(await page.evaluate(() => window.__ptt), ['ptt.down'], 'held for the release delay');
  await new Promise((r) => setTimeout(r, 400));
  assert.deepEqual(await page.evaluate(() => window.__ptt), ['ptt.down', 'ptt.up']);
  // A global toggle-mute shortcut: registered with the OS only during a call.
  const registered = () => app.evaluate(({ globalShortcut }) => globalShortcut.isRegistered('Alt+Shift+F13'));
  const set = await page.evaluate(() => window.mvs.setPushToTalk({ key: 'KeyV', globalMute: 'Alt+Shift+F13' }));
  assert.ok(set === 'ok' || set === 'shortcut-taken', set);
  if (set === 'ok') {
    assert.equal(await registered(), true);
    // The same settings again change nothing.
    assert.equal(await page.evaluate(() => window.mvs.setPushToTalk({ key: 'KeyV', globalMute: 'Alt+Shift+F13' })), 'ok');
    assert.equal(await registered(), true);
    await page.evaluate(() => window.mvs.invoke('leaveCall', []));
    assert.ok(await until(async () => !(await registered())), 'released when the call ends');
    assert.ok((await page.evaluate(() => window.mvs.invoke('joinCall', ['c'.repeat(64)]))).ok);
    assert.equal(await registered(), true, 'back for the next call');
  }
  assert.equal(await page.evaluate(() => window.mvs.setPushToTalk({ key: null, globalMute: null })), 'ok');
  assert.equal(await registered(), false);
  await page.evaluate(() => window.__pttOff());
  await page.evaluate(() => window.mvs.invoke('leaveCall', []));
});

test('setUnreadCount takes whole numbers 0..9999 only (G-62)', async () => {
  for (const bad of [-1, 1.5, 10000, '3', null, NaN, Infinity, { n: 1 }]) {
    assert.equal(await page.evaluate((v) => window.mvs.setUnreadCount(v), bad), false);
  }
  assert.equal(await page.evaluate(() => window.mvs.setUnreadCount(12)), true);
  assert.equal(await page.evaluate(() => window.mvs.setUnreadCount(0)), true);
});

test('copyText writes plain text only, through main', async () => {
  const link = 'mvs://join/' + 'a'.repeat(64) + '/' + 'b'.repeat(64) + '/' + 'e'.repeat(64);
  assert.equal(await page.evaluate((l) => window.mvs.copyText(l), link), true);
  assert.equal(await app.evaluate(({ clipboard }) => clipboard.readText()), link);
  // Too long or empty: refused, the clipboard is left alone.
  assert.equal(await page.evaluate(() => window.mvs.copyText('x'.repeat(5000))), false);
  assert.equal(await page.evaluate(() => window.mvs.copyText('')), false);
  assert.equal(await app.evaluate(({ clipboard }) => clipboard.readText()), link);
  // The page itself still has no clipboard permission.
  const web = await page.evaluate(() => navigator.clipboard.writeText('web').then(() => 'ok', () => 'denied'));
  assert.equal(web, 'denied');
});

test('the title bar command does only its actions', { skip: process.platform === 'darwin' }, async () => {
  assert.equal(await page.evaluate(() => window.mvs.windowFrame), process.platform === 'win32' ? 'overlay' : 'custom');
  for (const bad of ['setBounds', 'devtools', '', 'constructor', 'theme:#ff0000', 'maximize', 'state']) {
    assert.equal(await page.evaluate((a) => window.mvs.windowControl(a), bad), false);
  }
  assert.equal(await page.evaluate(() => window.mvs.windowControl('toggle-maximize')), true);
  assert.equal(await page.evaluate(() => window.mvs.windowControl('toggle-maximize')), true);
});

test('notify goes through main; the page itself still cannot notify (G-61)', async () => {
  // Malformed notices are refused before anything reaches the OS.
  assert.equal(await page.evaluate(() => window.mvs.notify({ title: 'x' })), false);
  assert.equal(await page.evaluate(() => window.mvs.notify('x')), false);
  assert.equal(await page.evaluate(() => window.mvs.notify({ title: 'a', body: 'b', channelId: 'bad id!' })), false);
  // The web Notification permission stays denied.
  const perm = await page.evaluate(() => Notification.requestPermission());
  assert.equal(perm, 'denied');
});

test('allowed commands reach the core with named args and the data dir', async () => {
  const res = await page.evaluate(() => window.mvs.invoke('getAppInfo', []));
  assert.equal(res.ok.argv[0], '--data-dir');
  assert.match(res.ok.argv[1], /core$/);
  assert.deepEqual(res.ok.args, {});
});

test('commands outside the allow-list are refused in main', async () => {
  for (const cmd of ['grantRole', 'syncNow', 'constructor', '__proto__']) {
    assert.deepEqual(await page.evaluate((c) => window.mvs.invoke(c, []), cmd), { error: { code: 'not-allowed' } }, cmd);
  }
  assert.deepEqual(await page.evaluate(() => window.mvs.invoke('getIdentity', ['extra'])), { error: { code: 'bad-request' } });
});

test('core events reach the page', async () => {
  const got = await page.evaluate(
    () =>
      new Promise((resolve) => {
        // The shell's own core.status may come first; wait for the core's event.
        const off = window.mvs.onEvent((name, payload) => {
          if (name !== 'join.status') return;
          off();
          resolve([name, payload]);
        });
        window.mvs.invoke('joinServer', ['mvs://test']);
      }),
  );
  assert.deepEqual(got, ['join.status', { link: 'mvs://test', state: 'searching' }]);
});

test('retryCore restarts the core, at most once in 5 s; the log file exists (T8-01)', async () => {
  assert.equal(await page.evaluate(() => window.mvs.retryCore()), true);
  assert.equal(await page.evaluate(() => window.mvs.retryCore()), false, 'second try within 5 s is refused');
  // The fresh core answers again.
  const res = await page.evaluate(() => window.mvs.invoke('getAppInfo', []));
  assert.ok(res.ok, JSON.stringify(res));
  const dir = await app.evaluate(({ app: a }) => a.getPath('logs'));
  const { readdirSync } = await import('node:fs');
  assert.ok(readdirSync(dir).includes('mvs.log'), 'mvs.log in the logs folder');
});

// Last: it closes the app. During a call a close is held for the page to ask
// first; this demo page never answers, and a second close still closes.
test('during a call, a second close always closes (the page cannot keep the app open)', { skip: process.platform === 'darwin' }, async () => {
  const joined = await page.evaluate(() => window.mvs.invoke('joinCall', ['c'.repeat(64)]));
  assert.ok(joined.ok, JSON.stringify(joined));
  await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close());
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows().length), 1, 'the first close is held');
  const closed = new Promise((resolve) => app.once('close', resolve));
  await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].close()).catch(() => {});
  await closed;
  app = null;
});
