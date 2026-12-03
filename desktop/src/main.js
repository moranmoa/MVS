// Electron main process of the desktop app (B1). It shows the UI build and
// runs the core (mvs-core) as a sidecar process; the page reaches the core
// only through preload.js -> 'core:invoke' -> the allow-list in commands.js.
//
// Security model (ui/SECURITY.md, GAP-17): the renderer is an untrusted web
// page. It runs sandboxed with context isolation and no Node, is served only
// from app://mvs with the UI's CSP as a header, cannot navigate, open
// windows, embed webviews or get permissions (except the microphone, for its
// own top frame), and opens external links only through the OS after the user
// confirms.

'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { app, BrowserWindow, Menu, Notification, clipboard, crashReporter, dialog, globalShortcut, ipcMain, nativeImage, powerMonitor, protocol, session, shell } = require('electron');
const sec = require('./security');
const { toRequest } = require('./commands');
const signout = require('./signout');
const externalLink = require('./externalLink');
const { Sidecar } = require('./sidecar');
const deeplink = require('./deeplink');
const { relaysFor, bootstrapFor, logHost, stunFor, stunHost, abuseAddressFor, abuseHost, withAbuseAddress, voiceP2pFor, voiceP2pArgs } = require('./config');
const update = require('./update');
const { createLog } = require('./logfile');
const metered = require('./metered');
const power = require('./power');
const required = require('./required');
const { createNotifier } = require('./notify');
const ptt = require('./ptt');
const badge = require('./badge');
const applock = require('./applock');
const demo = require('./demo');
const voiceframe = require('./voiceframe');
const held = require('./held');

/** T8-04: the mock demo (MVS_DEMO), checkout only; null otherwise. */
const DEMO = demo.demoFor({ packaged: app.isPackaged, env: process.env });

// Tests only, and only in a checkout (never a release build): a throwaway
// profile, so a test run never shares the installed app's profile
// (%APPDATA%\MVS, ~/.config/MVS) or its single-instance lock. Set before the
// lock below, which lives in the profile.
if (!app.isPackaged && process.env.MVS_TEST_USER_DATA && path.isAbsolute(process.env.MVS_TEST_USER_DATA)) {
  app.setPath('userData', process.env.MVS_TEST_USER_DATA);
} else if (DEMO) {
  // T8-04: the demo's mock keeps its state in its own profile, never in the
  // checkout's real one (localStorage, logs).
  app.setPath('userData', demo.demoProfile(app.getPath('userData')));
}

// One instance only: a second launch (e.g. an mvs:// link, B1-3) focuses this one.
if (!app.requestSingleInstanceLock()) {
  app.exit(0);
}
// A release build never accepts debugger switches (the fuses in B1-3 also
// switch off --inspect and NODE_OPTIONS).
if (app.isPackaged && process.argv.some((a) => /^--(inspect|remote-debugging|js-flags)/.test(a))) {
  app.exit(1);
}

// Before ready: app:// behaves like a real origin (standard + secure), so the
// CSP 'self' and fetch work, and nothing else gets privileges.
protocol.registerSchemesAsPrivileged([
  { scheme: sec.SCHEME, privileges: { standard: true, secure: true, supportFetchAPI: true, stream: true } },
]);
app.enableSandbox();
// Crash dumps stay on this computer; nothing is ever uploaded.
crashReporter.start({ uploadToServer: false });

/** mvs-core: next to the app when packaged; MVS_CORE_PATH (absolute) in a checkout. */
const CORE_EXE = app.isPackaged
  ? path.join(process.resourcesPath, process.platform === 'win32' ? 'mvs-core.exe' : 'mvs-core')
  : process.env.MVS_CORE_PATH;
let core = null;
/** Main's log: the console and a capped file in the OS logs folder (T8-01). */
const fileLog = createLog(app.getPath('logs'));
const log = (line) => {
  console.log(line);
  fileLog(line);
};
/** Where the core stands, for the "core unavailable" screen (T8-01). */
let coreStatus = { state: 'starting' };
/**
 * Our STUN server for the page's WebRTC (#222), or null. It rides on every
 * core.status (read-only; only our own pages get core.status), so the page
 * never asks for it. Its host never reaches the log.
 */
const STUN_URL = stunFor({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
if (stunHost(STUN_URL)) fileLog.hide(stunHost(STUN_URL));
/** G-81 B: calls over the P2P network (off by default; voiceP2pFor). */
const VOICE_P2P = voiceP2pFor({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
const statusForPage = (status) => ({ ...status, stunUrl: STUN_URL, ...(VOICE_P2P ? { voiceP2p: true } : {}) });
// G-48 (B24): the build's abuse-report address, for the page's getAppInfo.
// Text only, never opened; never logged (its domain is private).
const ABUSE_ADDRESS = abuseAddressFor({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
if (abuseHost(ABUSE_ADDRESS)) fileLog.hide(abuseHost(ABUSE_ADDRESS));
/** V-C2: the microphone only while we are in a call (security.js). */
const callGate = sec.createCallGate();
/**
 * G-74: push-to-talk on our focused window (ptt.js). Only the one key the
 * page chose, only during a call; the page gets ptt.down / ptt.up.
 */
const pushToTalk = ptt.createPtt({ emit: (name) => toPages(name, {}), active: () => callGate.inCall });
/**
 * G-74: the optional global "toggle mute" accelerator the page chose. G-78:
 * registered with the OS only while in a call AND unlocked, and a press
 * reaches the page only then (ptt.js createGlobalMute).
 */
const globalMute = ptt.createGlobalMute({
  register: (accel, onPress) => globalShortcut.register(accel, onPress),
  unregister: (accel) => globalShortcut.unregister(accel),
  allowed: () => callGate.inCall && lockOpen(),
  onPress: () => toPages('ptt.toggleMute', {}),
});

/** After any change to the call or the lock: push-to-talk lets go, and the global shortcut follows. */
/**
 * Required updates (#577, required.js): once the core says the running
 * version is revoked, the page may only read local data and update. A call in
 * progress ends at once (TL; the core's RU1 has already stopped its voice):
 * a normal leave for the others, no reload (drafts stay), and update.gate
 * carries endedCall for the banner (update.required.callEnded).
 */
const requiredGate = required.createRequiredGate({
  inCall: () => callGate.inCall,
  endCall: () => {
    callGate.end();
    syncCall();
    core?.request('leaveCall', {}).catch(() => {});
  },
  onChange: (st) => toPages('update.gate', st),
});

/** The page's Retry (update:check): main asks the core, rate-limited. */
const updateCheck = required.createCheckThrottle({
  run: () => (core ? core.request('checkForUpdate', {}) : Promise.resolve({ error: { code: 'core-unavailable' } })),
});

/**
 * Asks the core whether this version must update, and whether its launch
 * gate holds sync (0.7.0, #712: checking / unverified), at every core start.
 */
function checkRequired() {
  if (!core) return;
  const asked = requiredGate.holdMark();
  Promise.resolve(core.request('getAppInfo', {}))
    .then((res) => {
      if (res && res.ok && res.ok.updateRequired) requiredGate.set(res.ok.updateRequired);
      // Dropped if an update.hold came meanwhile (newer than this answer).
      if (res && res.ok) requiredGate.setHold(res.ok, asked);
    })
    .catch(() => {});
}

function syncCall() {
  requiredGate.callChanged();
  if (!callGate.inCall) appLock.callEnded();
  if (!callGate.inCall || !lockOpen()) pushToTalk.reset();
  globalMute.sync();
}
/**
 * G-62: the unread count on the taskbar (Windows: our overlay icon) or the
 * dock / launcher. Only a checked whole number reaches the OS. Main clears it
 * itself on sign-out and when the page dies (it can't send 0 then).
 */
/**
 * G-78: the app lock (applock.js, docs/design/app-lock.md). Main owns it:
 * path A reloads the page into ?locked, path B (in a call) keeps the page and
 * the call, with the mic forced off. Until the core answers, it's pending
 * (gated like A).
 */
const appLock = applock.createAppLock({
  // T8-04: the demo has no core and no data; its lock is off.
  request: DEMO
    ? async (cmd) => (cmd === 'getAppLock' ? { ok: { enabled: false } } : { error: { code: 'demo' } })
    : (cmd, args) => (core ? core.request(cmd, args) : Promise.resolve({ error: { code: 'core-unavailable' } })),
  inCall: () => callGate.inCall,
  onChange: onLockChange,
});
/** Unlocked and answered: the page may have everything. */
const lockOpen = () => !appLock.state.locked && !appLock.state.pending;
let lastLock = null;

function lockPayload() {
  const st = appLock.state;
  return { enabled: st.enabled, locked: st.locked, pending: st.pending, path: st.path, inCall: callGate.inCall, ...(st.retryAfter ? { retryAfter: st.retryAfter } : {}) };
}

/** What the page should be showing for this lock state. */
const OPEN_QUERY = DEMO ? `?demo=${encodeURIComponent(DEMO)}` : '';
function pageQuery(st) {
  return applock.pageQuery(st, OPEN_QUERY);
}

/** State events the core sent while locked (held.js), latest value each. */
const heldEvents = held.createHeldEvents();
/** Hands them to the page, once it is open. */
function deliverHeld() {
  if (!lockOpen()) return;
  for (const [name, payload] of heldEvents.take()) toPages(name, payload);
}

function onLockChange(st) {
  const prev = lastLock;
  lastLock = st;
  if (st.locked || st.pending) {
    // Nothing that shows activity or listens: badge, push-to-talk, global mute.
    unread.set(0);
    pushToTalk.reset();
    globalMute.sync(); // locked: not allowed, so off
    // Path B: the call goes on with my mic off, in the core (and the page
    // turns its track off on lock.state).
    if (st.locked && st.path === 'B' && !(prev && prev.locked && prev.path === 'B')) {
      core?.request('setMuted', { muted: true }).catch(() => {});
    }
  }
  let reloading = false;
  for (const win of BrowserWindow.getAllWindows()) {
    const url = win.webContents.getURL();
    // Path B never reloads (it would end the call); everything else loads
    // the page for its state, which drops whatever it held in memory. A first
    // load still on its way (url '') is checked when it finishes.
    if (sec.isInternalUrl(url) && applock.wrongPage(url, st, OPEN_QUERY)) {
      win.loadURL(`${sec.ORIGIN}/index.html${pageQuery(st)}`);
      reloading = true;
    } else if (sec.isInternalUrl(url)) {
      win.webContents.send('core:event', 'lock.state', lockPayload());
    }
  }
  if (lockOpen()) {
    // QA MR.1: state events kept while locked. Path A's reload delivers them
    // on did-finish-load; path B (no reload) now.
    if (!reloading) deliverHeld();
    syncCall();
    // Path B unlock has no reload: hand over a held invite now (path A's
    // reload does it on did-finish-load).
    if (uiReady && pendingLink) {
      const held = pendingLink;
      pendingLink = null;
      openLink(held);
    }
  }
}

const unread = badge.createBadge({
  apply: (n) => {
    if (process.platform === 'win32') {
      const img = n > 0 ? nativeImage.createFromBitmap(badge.drawBadge(badge.label(n)), { width: badge.SIZE, height: badge.SIZE, scaleFactor: 2 }) : null;
      for (const win of BrowserWindow.getAllWindows()) win.setOverlayIcon(img, n > 0 ? `${n} unread` : '');
    } else {
      app.setBadgeCount(n);
    }
  },
});

/** Sends a shell event (not from the core) to our own windows. */
function toPages(name, payload) {
  for (const win of BrowserWindow.getAllWindows()) {
    if (sec.isInternalUrl(win.webContents.getURL())) win.webContents.send('core:event', name, payload);
  }
}

/**
 * G-81 (SL B3): voice frames, page <-> core, on their own channel with the
 * §2.3 size and rate caps. Out only in a call and unlocked (the lock forces
 * the mic off); in during a call, unlocked or behind a path B lock (the
 * call's audio keeps playing). Never core:invoke, never logged.
 */
const voiceFrames = voiceframe.createVoiceFrames({
  canSend: () => voiceframe.sendAllowed({ inCall: callGate.inCall, unlocked: lockOpen(), requiredGate }),
  canReceive: () => callGate.inCall && (lockOpen() || (appLock.state.locked && appLock.state.path === 'B')),
  send: (frame) => (core ? core.send('voiceFrame', frame) : false),
  deliver: (frame) => {
    for (const win of BrowserWindow.getAllWindows()) {
      if (sec.isInternalUrl(win.webContents.getURL())) win.webContents.send('voice:frame', frame);
    }
  },
});

function setCoreStatus(status) {
  callGate.onCoreStatus(status);
  syncCall();
  // A core that went down or restarted: what it said before is stale (TL).
  if (status.state !== 'up') heldEvents.take();
  coreStatus = status;
  toPages('core.status', statusForPage(status));
  if (status.state === 'up') appLock.coreUp().catch(() => {});
  // The core keeps the metered flag in memory: tell every core that comes up.
  if (status.state === 'up') sendMetered();
  // Relay-in-app R1: and the power source, likewise.
  if (status.state === 'up') sendOnBattery();
  // Required updates (#577): a revoked version may only read and update.
  if (status.state === 'up') checkRequired();
}

/** Member relays, slice 3a: the metered-connection watch (metered.js). */
let meteredWatch = null;

/** Tells the core whether we're on a metered connection (shell only; the page can't). */
function sendMetered() {
  if (!core || coreStatus.state !== 'up' || !meteredWatch) return;
  Promise.resolve(core.request('setMetered', { metered: meteredWatch.current() })).catch(() => {});
}

/** Relay-in-app R1 (RR2): the power-source watch (power.js). */
let powerWatch = null;

/**
 * Tells the core whether we're on battery (shell only; the page can't). A
 * core from before R1 answers bad-request; that changes nothing.
 */
function sendOnBattery() {
  if (!core || coreStatus.state !== 'up' || !powerWatch) return;
  Promise.resolve(core.request('setOnBattery', { onBattery: powerWatch.current() })).catch(() => {});
}

// In-app update (B8): on only in an installed copy that has mvs-launcher; the
// root is derived from this exe's location, never trusted from argv (update.js).
const UPDATE = update.resolveUpdate({ packaged: app.isPackaged, execPath: process.execPath, argv: process.argv });

function startCore() {
  if (DEMO) {
    log('demo (MVS_DEMO): no core; the page runs on the mock');
    return;
  }
  if (!CORE_EXE || !path.isAbsolute(CORE_EXE) || !fs.existsSync(CORE_EXE)) {
    log('mvs-core not found; core commands answer core-unavailable');
    setCoreStatus({ state: 'down', detail: 'missing' });
    return;
  }
  // The core's folder is the user's only (0700); on Windows the per-user
  // profile ACL already does this.
  const dataDir = path.join(app.getPath('userData'), 'core');
  fs.mkdirSync(dataDir, { recursive: true, mode: 0o700 });
  if (process.platform !== 'win32') fs.chmodSync(dataDir, 0o700);
  // Multi-relay part A: the list, in order (the core uses the first until
  // sync takes several).
  const relays = relaysFor({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
  // No relay's host (DNS name or IP) may reach the log, not even bare; nor
  // their direct addresses (#219).
  const bootstrap = bootstrapFor({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
  for (const addr of [...relays, ...bootstrap]) {
    const host = logHost(addr);
    if (host) fileLog.hide(host);
  }
  // Checkouts only (tests): Windows cannot execute a .js stand-in for the core
  // (EFTYPE), so it runs under this Electron in Node mode. Never in a packaged
  // app, where the RunAsNode fuse is off anyway.
  const jsCore = !app.isPackaged && process.platform === 'win32' && CORE_EXE.endsWith('.js');
  core = new Sidecar({
    exe: jsCore ? process.execPath : CORE_EXE,
    script: jsCore ? CORE_EXE : null,
    dataDir,
    // Without a relay the core runs offline (no invites, no chat with others).
    relays,
    bootstrap,
    // G-81 B: the core learns the flag from the same source as the page (voiceP2pFor); off without it.
    extraArgs: [...update.coreArgs(UPDATE), ...voiceP2pArgs(VOICE_P2P)],
    onEvent: (name, payload) => {
      // G-81: audio frames take their own channel (voiceframe.js), never the generic one.
      if (name === 'voice.frame') {
        voiceFrames.fromCore(payload);
        return;
      }
      if (name === 'update.required') requiredGate.set(payload);
      // 0.7.0 launch gate (#712, #714): checking / unverified / cleared.
      if (name === 'update.hold') requiredGate.setHold(payload);
      // 0.7.0: the banner's progress (update.gate.downloadPercent); staged clears it.
      // Pages get the percent only through update.gate, never the raw event.
      if (name === 'update.progress') {
        requiredGate.progress(payload);
        return;
      }
      if (name === 'update.ready') requiredGate.progress(null);
      callGate.onEvent(name, payload);
      syncCall();
      if (appLock.forwards(name)) toPages(name, payload);
      // Locked: keep the latest value of a state event for after unlock (QA MR.1).
      else heldEvents.hold(name, payload);
    },
    onStatus: setCoreStatus,
    // stderr only (counts and error kinds); stdout is never logged.
    log,
  }).start();
}

/** The renderer's only door to the core. */
function serveCoreIpc() {
  ipcMain.handle('core:invoke', async (event, cmd, args) => {
    const frame = event.senderFrame;
    // Only our own page, top frame, may ask.
    if (!frame || frame !== event.sender.mainFrame || !sec.isInternalUrl(frame.url)) return { error: { code: 'not-allowed' } };
    // T8-04: no core in the demo (the preload doesn't offer invoke either).
    if (DEMO) return { error: { code: 'demo' } };
    const req = toRequest(cmd, args);
    if (req.error) return { error: { code: req.error } };
    // G-78: while locked, only what the lock screen (and a call behind it) needs.
    if (!appLock.allows(req.cmd, req.args)) return { error: { code: 'locked' } };
    // A required update: local read-only plus update (#577).
    if (!requiredGate.allows(req.cmd)) return { error: { code: 'update-required' } };
    if (!core) return { error: { code: 'core-unavailable', detail: 'missing' } };
    // "Restart to update": the core's applyUpdate (refused during a call),
    // then a relaunch through the launcher, which starts the staged version.
    if (req.cmd === 'restartToUpdate' && UPDATE) {
      return update.restartToUpdate(UPDATE, (c, a) => core.request(c, a), () => {
        app.relaunch({ execPath: UPDATE.launcher, args: [] });
        app.quit();
      });
    }
    // #304: without the words, a native confirm first; after ok, the page's
    // storage and the log go too (see signout.js).
    if (req.cmd === 'signOut') {
      const win = BrowserWindow.fromWebContents(event.sender);
      return signout.signOut({
        args: req.args,
        confirmWithoutWords: async () => (await dialog.showMessageBox(win, signout.WITHOUT_WORDS_DIALOG)).response === 1,
        request: () => core.request(req.cmd, req.args),
        clearStorage: async () => {
          // G-62: signed out (the core said ok): no unread count left on the taskbar.
          unread.set(0);
          // LR-1: nothing held from the signed-out account reaches the next page (TL).
          heldEvents.take();
          // G-74/G-78: no push-to-talk key or global shortcut left behind either.
          pushToTalk.setKey(null);
          globalMute.clear();
          await event.sender.session.clearStorageData({
            origin: sec.ORIGIN,
            storages: ['localstorage', 'indexdb', 'cachestorage', 'serviceworkers', 'cookies', 'websql', 'shadercache'],
          });
          await event.sender.session.clearCache();
        },
        clearLogs: () => signout.clearLogFiles(app.getPath('logs')),
      });
    }
    // The call gate sees a joinCall or createVoiceRoom answer before the page
    // does, so the page's getUserMedia right after finds the microphone open.
    const token = callGate.beforeCommand(req.cmd);
    const res = await core.request(req.cmd, req.args);
    callGate.afterCommand(req.cmd, token, res);
    syncCall();
    return req.cmd === 'getAppInfo' ? withAbuseAddress(res, ABUSE_ADDRESS) : res;
  });
  // The "core unavailable" screen (T8-01): try again now, and open the logs.
  const fromUs = (event) => {
    const frame = event.senderFrame;
    return !!frame && frame === event.sender.mainFrame && sec.isInternalUrl(frame.url);
  };
  // G-81: a voice frame from the page, fire-and-forget (ipcRenderer.send).
  ipcMain.on('voice:frame', (event, frame) => {
    if (!fromUs(event)) return;
    voiceFrames.fromPage(frame);
  });
  let lastRetry = 0;
  ipcMain.handle('core:retry', (event) => {
    if (!fromUs(event) || DEMO) return false;
    // At most once every 5 s, whatever the page does.
    if (Date.now() - lastRetry < 5000) return false;
    lastRetry = Date.now();
    if (core) return core.retryNow();
    startCore(); // the binary may have been put back since
    return !!core;
  });
  // G-61: a desktop notification, from our own top frame only. Main shows
  // it (the page's notifications permission stays denied); a click brings
  // the window up and the page opens the channel.
  const notifier = createNotifier({
    Notification,
    onClick: (target) => {
      const win = BrowserWindow.getAllWindows()[0];
      if (win) {
        if (win.isMinimized()) win.restore();
        win.show();
        win.focus();
      }
      toPages('notify.click', target);
    },
  });
  // Our own title bar (docs/ux/specs/desktop-chrome.md): one command for
  // the window, from our top frame, on the sender's own window only.
  // minimize (to the taskbar; there is no tray), toggle-maximize, close (the
  // page asks first during a call), and on Windows the overlay buttons'
  // colours for the app's theme (fixed pairs, never colours from the page).
  ipcMain.handle('window:control', (event, action) => {
    if (!fromUs(event) || FRAME === 'native') return false;
    const win = BrowserWindow.fromWebContents(event.sender);
    if (!win) return false;
    if (action === 'minimize') win.minimize();
    else if (action === 'toggle-maximize') win.isMaximized() ? win.unmaximize() : win.maximize();
    else if (action === 'close') {
      closeConfirmed.add(win);
      win.close();
    } else if ((action === 'theme:light' || action === 'theme:dark') && FRAME === 'overlay') win.setTitleBarOverlay(OVERLAY[action.slice(6)]);
    else return false;
    return true;
  });
  ipcMain.handle('notify:show', (event, notice) => {
    if (!fromUs(event) || !lockOpen()) return false;
    return notifier.show(notice);
  });
  // G-74: the page's push-to-talk settings { key, globalMute }: a
  // KeyboardEvent.code (or null) and an accelerator (or null), both checked
  // here. 'ok', 'invalid' (nothing changed) or 'shortcut-taken' (the key is
  // set; the global shortcut isn't: another app has it).
  ipcMain.handle('ptt:set', (event, settings) => {
    if (!fromUs(event) || !lockOpen()) return 'invalid';
    if (!settings || typeof settings !== 'object' || Array.isArray(settings)) return 'invalid';
    const key = ptt.cleanKey(settings.key ?? null);
    const accel = ptt.cleanAccelerator(settings.globalMute ?? null);
    if (key === undefined || accel === undefined) return 'invalid';
    pushToTalk.setKey(key);
    // Tried now so the page can say "taken"; registered only in a call and unlocked.
    return globalMute.set(accel);
  });
  // G-78: the lock screen's three calls. The passcode or words go straight
  // to the core (applock.js shapes them); nothing here logs them.
  ipcMain.handle('lock:state', (event) => (fromUs(event) ? lockPayload() : null));
  // Required updates (#577): the gate's state, for a page that asks (TL).
  ipcMain.handle('update:gate', (event) => (fromUs(event) ? requiredGate.state : null));
  // The banner's Retry: main runs the core's update check itself (checkForUpdate
  // stays main/core only, B8 A2), at most once every 30 s; only a code goes back.
  ipcMain.handle('update:check', (event) => (fromUs(event) ? updateCheck() : 'invalid'));
  ipcMain.handle('lock:unlock', async (event, input) => {
    if (!fromUs(event)) return 'invalid';
    return appLock.unlock(input);
  });
  ipcMain.handle('lock:now', (event) => (fromUs(event) ? appLock.lock() : false));
  // The settings (Settings → Privacy): our own top frame, unlocked only.
  // setAppLock / clearAppLock are not on the core:invoke allow-list; only
  // these reach them, one at a time, then main re-reads its config.
  ipcMain.handle('lock:config', (event) => (fromUs(event) && lockOpen() ? appLock.config() : null));
  ipcMain.handle('lock:set', async (event, input) => {
    if (!fromUs(event)) return { result: 'invalid' };
    if (!lockOpen()) return { result: 'locked' };
    return appLock.set(input);
  });
  ipcMain.handle('lock:clear', async (event, input) => {
    if (!fromUs(event)) return { result: 'invalid' };
    if (!lockOpen()) return { result: 'locked' };
    return appLock.clear(input);
  });
  // The app's language, for main's own dialogs (the link prompt): 'he' or 'en' only.
  ipcMain.handle('ui:language', (event, lang) => {
    if (!fromUs(event)) return false;
    const l = externalLink.uiLanguage(lang);
    if (l) uiLanguage = l;
    return l !== null;
  });
  ipcMain.handle('badge:set', (event, count) => {
    if (!fromUs(event) || !lockOpen()) return false;
    return unread.set(count);
  });
  ipcMain.handle('logs:open', async (event) => {
    if (!fromUs(event)) return false;
    return (await shell.openPath(app.getPath('logs'))) === '';
  });
  // Copy text for the user (an invite link). Web clipboard permissions stay
  // denied; this writes plain text only, from our own top frame, up to 4 KiB.
  ipcMain.handle('clipboard:write', (event, text) => {
    if (!lockOpen()) return false;
    const frame = event.senderFrame;
    if (!frame || frame !== event.sender.mainFrame || !sec.isInternalUrl(frame.url)) return false;
    if (typeof text !== 'string' || text.length === 0 || text.length > 4096) return false;
    clipboard.writeText(text);
    return true;
  });
}

/** The built UI: next to the app when packaged, ../ui/dist (or MVS_UI_DIR) in a checkout. */
const UI_ROOT = app.isPackaged
  ? path.join(process.resourcesPath, 'ui')
  : process.env.MVS_UI_DIR || path.join(__dirname, '..', '..', 'ui', 'dist');

function serveUi() {
  const csp = sec.cspFromIndexHtml(fs.readFileSync(path.join(UI_ROOT, 'index.html'), 'utf8'));
  protocol.handle(sec.SCHEME, async (request) => {
    const file = sec.resolveAppPath(UI_ROOT, request.url);
    if (!file || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
      return new Response('not found', { status: 404, headers: sec.responseHeaders(csp, 'text/plain') });
    }
    return new Response(await fs.promises.readFile(file), { status: 200, headers: sec.responseHeaders(csp, sec.mimeOf(file)) });
  });
}

/** The app's language as the renderer last reported it (ui:language); null until then. */
let uiLanguage = null;

/** Asks before handing a link to the OS browser, in the app's language. */
async function openExternal(win, url) {
  if (!sec.isExternalWebUrl(url)) return;
  const lang = externalLink.languageFor(uiLanguage, app.getLocale());
  // The parsed form shows punycode, so look-alike hosts are visible.
  const { response } = await dialog.showMessageBox(win, externalLink.confirmOptions(lang, new URL(url).href));
  if (response === 0) await shell.openExternal(url);
}

/** Applied to every webContents, including any created later. */
function lockDown(contents) {
  // Voice: WebRTC gathers candidates only on the default route's interface
  // (public and private address), never every local adapter (VPNs, VMs).
  contents.setWebRTCIPHandlingPolicy(sec.WEBRTC_IP_POLICY);
  contents.setWindowOpenHandler(({ url }) => {
    const win = BrowserWindow.fromWebContents(contents);
    if (win) openExternal(win, url).catch(() => {});
    return { action: 'deny' };
  });
  contents.on('will-navigate', (event, url) => {
    if (!sec.isInternalUrl(url)) event.preventDefault();
  });
  contents.on('will-redirect', (event, url) => {
    if (!sec.isInternalUrl(url)) event.preventDefault();
  });
  contents.on('will-attach-webview', (event) => event.preventDefault());
}

function lockDownSession(ses) {
  // Voice v1: the microphone (audio only) for our own top frame, and only
  // during a call (V-C2); nothing else. Camera and screen capture stay refused (rules in security.js).
  // A destroyed or unreadable webContents gives '' (never internal).
  const urlOf = (wc) => {
    try {
      return wc.isDestroyed() ? '' : wc.getURL();
    } catch {
      return '';
    }
  };
  ses.setPermissionRequestHandler((wc, permission, done, details) => {
    let ok = false;
    try {
      ok = sec.allowPermissionRequest(wc ? urlOf(wc) : '', permission, details, callGate.inCall) === true;
    } catch {
      ok = false;
    }
    done(ok);
  });
  ses.setPermissionCheckHandler((wc, permission, requestingOrigin, details) => {
    try {
      return sec.allowPermissionCheck(wc ? urlOf(wc) : undefined, permission, requestingOrigin, details, callGate.inCall) === true;
    } catch {
      return false;
    }
  });
  ses.setDevicePermissionHandler(() => false);
  ses.setDisplayMediaRequestHandler((_req, done) => done({}));
  // Nothing the UI needs lives on the network; any other request is a bug or an attack.
  ses.webRequest.onBeforeRequest((details, done) => {
    const ok = details.url.startsWith(`${sec.ORIGIN}/`) || (!app.isPackaged && details.url.startsWith('devtools://')) || details.url.startsWith('data:') || details.url.startsWith('blob:');
    done({ cancel: !ok });
  });
}

/**
 * An mvs:// link from the OS. Only a link of an exact format gets through
 * (deeplink.js); neither it nor argv is ever logged.
 * - An invite: main never joins by itself (a link from outside must not
 *   reveal who we are to someone's server without a click). The UI gets
 *   `link.open { link }`, shows the join screen pre-filled, and calls
 *   joinServer only when the user presses Join.
 * - G-30, a message link: the UI gets `link.message { serverId, channelId,
 *   messageId }`, the IDs main already parsed, and goes to that message.
 */
let pendingLink = null;
let healthReported = false;
let uiReady = false;
/** G-30 (SL): the window comes forward for a deep link at most once every 2 s. */
const linkFocus = deeplink.createFocusThrottle();

function bringForward(win) {
  if (win.isMinimized()) win.restore();
  win.focus();
}

/** `parsed`: deeplink.parseLink's answer (never a raw string). */
function openLink(parsed) {
  if (!parsed) return;
  const win = BrowserWindow.getAllWindows()[0];
  if (win && linkFocus.allow()) bringForward(win);
  // Held until the UI is up and unlocked (G-78: one slot, either kind, only the latest).
  if (!uiReady || !win || !sec.isInternalUrl(win.webContents.getURL()) || !lockOpen()) {
    pendingLink = parsed;
    return;
  }
  if (parsed.kind === 'invite') win.webContents.send('core:event', 'link.open', { link: parsed.link });
  else win.webContents.send('core:event', 'link.message', { serverId: parsed.serverId, channelId: parsed.channelId, messageId: parsed.messageId });
}

function flushLink() {
  uiReady = true;
  if (pendingLink) {
    const held = pendingLink;
    pendingLink = null;
    openLink(held);
  }
}

// macOS delivers links as an event (also before ready).
app.on('open-url', (event, url) => {
  event.preventDefault();
  openLink(deeplink.parseLink(url));
});

/**
 * Our own title bar (docs/ux/specs/desktop-chrome.md §2), 32px, drawn by the
 * page. Windows: hidden title bar with the native buttons on an overlay
 * (Snap Layouts keep working). Linux: frameless, the page draws the buttons.
 * macOS keeps its native frame for now.
 */
const FRAME = process.platform === 'win32' ? 'overlay' : process.platform === 'linux' ? 'custom' : 'native';
/** The overlay buttons on --bg-rail, per theme (ui/src/styles/theme.css). */
const OVERLAY = {
  light: { color: '#dde0e6', symbolColor: '#1d2129', height: 32 },
  dark: { color: '#121418', symbolColor: '#e6e8ec', height: 32 },
};
const FRAME_OPTIONS = {
  overlay: { titleBarStyle: 'hidden', titleBarOverlay: OVERLAY.light },
  custom: { frame: false },
  native: {},
}[FRAME];
/** The window icon (Linux; Windows takes the exe's). */
const ICON = app.isPackaged ? path.join(process.resourcesPath, 'icon.png') : path.join(__dirname, '..', 'build', 'icons', '512x512.png');
/** Windows whose close the page confirmed (during a call, it asks first). */
const closeConfirmed = new WeakSet();
/**
 * When a close was last held for the page to ask. A second close within
 * this long always goes through, so a hung or hostile page can never keep
 * the app (and the call's microphone) open (Security Lead, #358).
 */
const closeHeldAt = new WeakMap();
const CLOSE_AGAIN_MS = 10_000;
/** Quitting (OS shutdown, an update restart, a test harness): never held. */
let quitting = false;
app.on('before-quit', () => {
  quitting = true;
});
/** Pages that stopped answering (the 'unresponsive' event) can't be asked either. */
const unresponsive = new WeakSet();

/** G-78: "Lock now": Ctrl+L (Cmd+L on macOS), a window shortcut. */
function lockKey(input) {
  const mod = process.platform === 'darwin' ? input.meta : input.control;
  return mod && !input.alt && !input.shift && input.code === 'KeyL';
}

/** G-78: reload, DevTools, print and find, while locked. */
function blockedWhileLocked(input) {
  const mod = input.control || input.meta;
  if (['F5', 'F12'].includes(input.code)) return true;
  if (mod && ['KeyR', 'KeyP', 'KeyF', 'KeyG'].includes(input.code)) return true;
  if (mod && (input.shift || input.alt) && ['KeyI', 'KeyJ', 'KeyC'].includes(input.code)) return true;
  return false;
}

function createWindow() {
  const win = new BrowserWindow({
    ...FRAME_OPTIONS,
    ...(fs.existsSync(ICON) ? { icon: ICON } : {}),
    width: 1280,
    height: 800,
    minWidth: 360,
    minHeight: 480,
    show: false,
    backgroundColor: '#1e1f22',
    webPreferences: {
      ...sec.WEB_PREFERENCES,
      preload: path.join(__dirname, 'preload.js'),
      devTools: !app.isPackaged,
      // T8-04: tells the preload to leave invoke out (checkout only).
      ...(DEMO ? { additionalArguments: [demo.DEMO_ARG] } : {}),
    },
  });
  win.once('ready-to-show', () => win.show());
  // The title bar shows maximize or restore, and hides in fullscreen.
  const sendState = () => {
    if (sec.isInternalUrl(win.webContents.getURL())) {
      win.webContents.send('core:event', 'window.state', { maximized: win.isMaximized(), fullScreen: win.isFullScreen() });
    }
  };
  for (const e of ['maximize', 'unmaximize', 'enter-full-screen', 'leave-full-screen']) win.on(e, sendState);
  // Close quits; during a call the page asks first ("This will end your
  // call. Close MVS?") and confirms with window:control close.
  // A second close within 10 s closes whatever the page does.
  // Only a live, answering page is asked: a quit, a crashed or killed
  // renderer, or a hung one closes at once (a dead page never answers).
  // G-74: push-to-talk sees our own window's keys only (never the OS's), and
  // losing focus counts as letting go of the key.
  win.webContents.on('before-input-event', (e, input) => {
    if (input.type === 'keyDown' && lockKey(input)) {
      e.preventDefault();
      appLock.lock();
      return;
    }
    if (!lockOpen()) {
      // G-78: nothing gets around the lock screen from the keyboard.
      if (input.type === 'keyDown' && blockedWhileLocked(input)) e.preventDefault();
      return;
    }
    pushToTalk.onInput(input);
  });
  win.on('blur', () => pushToTalk.onBlur());
  win.on('unresponsive', () => unresponsive.add(win));
  win.on('responsive', () => unresponsive.delete(win));
  win.webContents.on('render-process-gone', () => {
    unread.set(0);
    // The page held the call's audio; the call ends with it.
    if (callGate.inCall) {
      callGate.end();
      core?.request('leaveCall', {}).catch(() => {});
    }
    syncCall();
  });
  win.on('close', (e) => {
    if (!callGate.inCall) return;
    const held = closeHeldAt.get(win);
    const pageCanAnswer = !quitting && !win.webContents.isCrashed() && !unresponsive.has(win);
    const askPage = FRAME !== 'native' && pageCanAnswer && !closeConfirmed.has(win) && sec.isInternalUrl(win.webContents.getURL());
    if (askPage && (held === undefined || Date.now() - held > CLOSE_AGAIN_MS)) {
      closeHeldAt.set(win, Date.now());
      e.preventDefault();
      win.webContents.send('core:event', 'window.closeRequest', {});
      return;
    }
    // Closing during a call ends it here, not by trusting the page: the
    // microphone gate shuts now and the core leaves the call.
    callGate.end();
    syncCall();
    core?.request('leaveCall', {}).catch(() => {});
  });
  // Every load (a reload too) gets the current core status.
  win.webContents.on('did-finish-load', () => {
    // QA (voice-e2e, dcc1e48): the lock changed while this load was on its
    // way (e.g. a slow core's "off" right after the 10 s fail-closed start):
    // load the page for the lock as it is now, never a stale lock screen.
    const loaded = win.webContents.getURL();
    if (sec.isInternalUrl(loaded) && applock.wrongPage(loaded, appLock.state, OPEN_QUERY)) {
      win.loadURL(`${sec.ORIGIN}/index.html${pageQuery(appLock.state)}`);
      return;
    }
    flushLink();
    // The page may have missed earlier changes; the preload keeps this for the UI.
    if (sec.isInternalUrl(win.webContents.getURL())) win.webContents.send('core:event', 'core.status', statusForPage(coreStatus));
    // Required updates (#577, TL): every load (cold start, reload, the lock's
    // reload) gets the gate's state, so the banner never goes missing.
    // 0.7.0: a launch-gate hold too (checking / unverified).
    if (sec.isInternalUrl(win.webContents.getURL()) && requiredGate.state.active) win.webContents.send('core:event', 'update.gate', requiredGate.state);
    // QA MR.1: state events held while locked, now that an open page is loaded.
    deliverHeld();
    // Commit this version once the UI is up and the core answers (main only, once).
    if (!healthReported) {
      healthReported = true;
      update.reportHealthy(UPDATE, (cmd, args) => (core ? core.request(cmd, args) : Promise.resolve({ error: { code: 'core-unavailable' } })));
    }
  });
  // The mock demo (?demo) is for checkouts only, never a release build.
  win.loadURL(`${sec.ORIGIN}/index.html${pageQuery(appLock.state)}`);
  return win;
}

app.on('web-contents-created', (_e, contents) => lockDown(contents));

app.whenReady().then(async () => {
  // No default menu (and with it no DevTools) in a release build.
  if (app.isPackaged) Menu.setApplicationMenu(null);
  lockDownSession(session.defaultSession);
  serveUi();
  serveCoreIpc();
  // The OS sends mvs:// links to the installed app only; a checkout never registers.
  // `--` before the link: whatever the link holds can never become a switch.
  // With updates on, links go to the launcher, which starts the healthy version.
  if (app.isPackaged) app.setAsDefaultProtocolClient(deeplink.SCHEME, UPDATE ? UPDATE.launcher : process.execPath, ['--']);
  startCore();
  meteredWatch = metered.watchMetered({ onChange: () => sendMetered() });
  powerWatch = power.watchPower({ powerMonitor, onChange: () => sendOnBattery() });
  // G-78: the first page load already matches the lock (no flash of data).
  await Promise.race([appLock.start(), new Promise((r) => setTimeout(r, applock.START_TIMEOUT_MS))]);
  createWindow();
  // Idle (system-wide, never during a call) and OS lock or sleep.
  setInterval(() => appLock.idleTick(powerMonitor.getSystemIdleTime()), 15_000).unref();
  powerMonitor.on('lock-screen', () => appLock.onSleep());
  powerMonitor.on('suspend', () => appLock.onSleep());
  openLink(deeplink.linkFromArgv(process.argv));
  app.on('activate', () => BrowserWindow.getAllWindows().length === 0 && createWindow());
});

app.on('second-instance', (_event, argv) => {
  // A link brings the window forward itself (throttled); so does a malformed
  // mvs:// argument (SL), which is otherwise ignored. A plain relaunch always does.
  const link = deeplink.linkFromArgv(argv);
  if (link) return openLink(link);
  const win = BrowserWindow.getAllWindows()[0];
  if (!win) return;
  if (deeplink.hasLinkArg(argv)) {
    if (linkFocus.allow()) bringForward(win);
    return;
  }
  bringForward(win);
});

app.on('will-quit', () => {
  globalShortcut.unregisterAll();
  meteredWatch?.stop();
  powerWatch?.stop();
  callGate.end();
  core?.stop();
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') app.quit();
});
