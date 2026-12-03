// Required updates (#577): the read-only gate (src/required.js).
'use strict';

const test = require('node:test');
const assert = require('node:assert');
const { COMMANDS } = require('../src/commands');
const { READ_ONLY, UPDATE, NOT_READ_ONLY, CHECK_EVERY_MS, cleanRequired, cleanHold, cleanPercent, createRequiredGate, createCheckThrottle } = require('../src/required');

test('every command in commands.js is classified exactly once', () => {
  const all = Object.keys(COMMANDS);
  const unclassified = all.filter((c) => !READ_ONLY.has(c) && !UPDATE.has(c) && !NOT_READ_ONLY.has(c));
  assert.deepEqual(unclassified, [], 'classify these in src/required.js');
  for (const c of all) {
    const n = [READ_ONLY, UPDATE, NOT_READ_ONLY].filter((s) => s.has(c)).length;
    assert.equal(n, 1, c);
  }
  // Nothing stale: every classified name is a real command.
  for (const c of [...READ_ONLY, ...UPDATE, ...NOT_READ_ONLY]) assert.ok(Object.hasOwn(COMMANDS, c), c);
  // checkForUpdate stays main/core only (B8 A2): the page reaches it through update:check.
  assert.equal(Object.hasOwn(COMMANDS, 'checkForUpdate'), false);
});

test('the read-only side never writes to or talks to the network', () => {
  for (const c of ['sendMessage', 'editMessage', 'deleteMessage', 'react', 'joinServer', 'createServer', 'createInvite', 'joinCall', 'sendSignal', 'kickMember', 'updateProfile', 'startDeviceLink', 'setTyping', 'restoreIdentity', 'setMemberRelay']) {
    assert.equal(READ_ONLY.has(c) || UPDATE.has(c), false, c);
  }
});

test('cleanRequired: { version } or null', () => {
  assert.deepEqual(cleanRequired({ version: '0.6.0' }), { version: '0.6.0' });
  assert.deepEqual(cleanRequired({ version: null }), { version: null }, 'revoked, nothing newer yet');
  assert.deepEqual(cleanRequired({ version: '<b>' }), { version: null });
  assert.equal(cleanRequired(null), null);
  assert.equal(cleanRequired(true), null);
});

function harness({ inCall = false } = {}) {
  const st = { inCall, t: 0, ended: 0 };
  const timers = [];
  const states = [];
  const gate = createRequiredGate({
    inCall: () => st.inCall,
    endCall: () => {
      st.ended++;
      st.inCall = false;
    },
    onChange: (s) => states.push(s),
    now: () => st.t,
    setTimer: (fn, ms) => {
      const tm = { fn, at: st.t + ms };
      timers.push(tm);
      return tm;
    },
    clearTimer: (tm) => timers.splice(timers.indexOf(tm), 1),
  });
  const advance = (ms) => {
    st.t += ms;
    for (const tm of timers.filter((x) => x.at <= st.t)) {
      timers.splice(timers.indexOf(tm), 1);
      tm.fn();
    }
  };
  return { gate, st, states, advance, timers };
}

test('not required: everything passes', () => {
  const { gate } = harness();
  assert.equal(gate.allows('sendMessage'), true);
  assert.equal(gate.state.active, false);
});

test('required: reads and update pass; writes and the network are refused; it never clears', () => {
  const { gate, states } = harness();
  assert.equal(gate.set({ version: '0.6.0' }), true);
  assert.equal(gate.state.active, true);
  for (const c of ['listServers', 'getMessages', 'exportDiagnostics', 'getAppInfo', 'restartToUpdate', 'leaveCall', 'signOut']) assert.equal(gate.allows(c), true, c);
  for (const c of ['sendMessage', 'joinServer', 'joinCall', 'sendSignal', 'updateProfile']) assert.equal(gate.allows(c), false, c);
  assert.equal(gate.allows('somethingNew'), false, 'unknown: refused');
  assert.equal(gate.set(null), false);
  assert.equal(gate.state.active, true, 'a null payload never clears it');
  assert.deepEqual(states.at(-1), { required: true, version: '0.6.0', active: true, phase: 'gated', endedCall: false, downloadPercent: null, reason: 'required', lastVerifiedAt: null });
});

test('in a call: a required update ends it at once, no grace (TL, PO)', () => {
  const { gate, st, states } = harness({ inCall: true });
  gate.set({ version: '0.6.0' });
  assert.equal(st.ended, 1, 'main ended the call right away');
  assert.equal(st.inCall, false);
  assert.equal(gate.state.phase, 'gated');
  assert.equal(gate.state.active, true);
  // The banner says the call ended for the update (update.required.callEnded).
  assert.equal(gate.state.endedCall, true);
  assert.equal(states.at(-1).endedCall, true);
  assert.equal(Object.hasOwn(gate.state, 'callEndsAt'), false, 'no countdown');
  for (const c of ['sendSignal', 'setMuted', 'setDeafened', 'joinCall']) assert.equal(gate.allows(c), false, c);
  assert.equal(gate.allows('leaveCall'), true);
  assert.equal(gate.allows('checkForUpdate'), false, 'Retry goes through main, not core:invoke');
});

test('Retry (update:check): main runs the check at most every 30 s; only a code goes back', async () => {
  let t = 0;
  const runs = [];
  let answer = { ok: { status: 'upToDate', secret: 'x' } };
  const check = createCheckThrottle({ run: async () => (runs.push(t), answer), now: () => t });
  assert.equal(await check(), 'ok');
  t = CHECK_EVERY_MS - 1;
  assert.equal(await check(), 'too-soon');
  t = CHECK_EVERY_MS;
  answer = { error: { code: 'offline', detail: 'x' } };
  assert.equal(await check(), 'offline');
  assert.deepEqual(runs, [0, CHECK_EVERY_MS]);
  // Two at once: the second waits its turn.
  t = 10 * CHECK_EVERY_MS;
  let release;
  const slow = createCheckThrottle({ run: () => new Promise((r) => (release = () => r({ ok: null }))), now: () => t });
  const first = slow();
  assert.equal(await slow(), 'too-soon');
  release();
  assert.equal(await first, 'ok');
  // Only a plain code goes back.
  for (const code of ['<b>x</b>', 'Offline', 'x'.repeat(41), 42, '']) {
    const odd = createCheckThrottle({ run: async () => ({ error: { code } }) });
    assert.equal(await odd(), 'internal', String(code));
  }
  // A throw is 'internal', never an exception to the page.
  const bad = createCheckThrottle({ run: async () => { throw new Error('no'); } });
  assert.equal(await bad(), 'internal');
});

test('the state for a page that asks: phase and version, never cleared', () => {
  const { gate } = harness();
  assert.deepEqual(gate.state, { required: false, version: null, active: false, phase: 'none', endedCall: false, downloadPercent: null, reason: null, lastVerifiedAt: null });
  gate.set({ version: '0.6.0' });
  assert.deepEqual(gate.state, { required: true, version: '0.6.0', active: true, phase: 'gated', endedCall: false, downloadPercent: null, reason: 'required', lastVerifiedAt: null });
});

test('not in a call: nothing is ended, and the banner gets no "call ended"', () => {
  const { gate, st } = harness();
  gate.set({ version: '0.6.0' });
  assert.equal(st.ended, 0);
  assert.equal(gate.state.endedCall, false);
});

test('a new call under a required update is ended at once too, and the page hears it', () => {
  const { gate, st, states } = harness();
  gate.set({ version: '0.6.0' });
  const before = states.length;
  st.inCall = true; // e.g. a join that raced the gate
  gate.callChanged();
  assert.equal(st.ended, 1);
  assert.equal(gate.state.active, true);
  assert.equal(states.length, before + 1, 'onChange after ending the racing call (TL)');
  assert.equal(states.at(-1).endedCall, true);
  // No call: callChanged() says nothing new.
  gate.callChanged();
  assert.equal(states.length, before + 1);
});

test('downloadPercent (0.7.0): 25 % steps from update.progress, null when staged or stopped', () => {
  const { gate, states } = harness();
  gate.set({ version: '0.7.0' });
  const before = states.length;
  for (const p of [0, 25, 50, 75, 100]) assert.equal(gate.progress({ version: '0.7.0', percent: p }), true);
  assert.deepEqual(
    states.slice(before).map((s) => s.downloadPercent),
    [0, 25, 50, 75, 100],
    'one update.gate per step',
  );
  // A repeat changes nothing; the page hears nothing new.
  assert.equal(gate.progress({ version: '0.7.0', percent: 100 }), false);
  assert.equal(states.length, before + 5);
  // Staged (main passes null on update.ready), or the download stopped.
  assert.equal(gate.progress(null), true);
  assert.equal(gate.state.downloadPercent, null);
  gate.progress({ version: '0.7.0', percent: 50 });
  assert.equal(gate.progress({ version: '0.7.0', percent: null }), true);
  assert.equal(gate.state.downloadPercent, null);
  // The rest of the state is untouched.
  assert.equal(gate.state.phase, 'gated');
  assert.equal(gate.state.version, '0.7.0');
});

test('cleanPercent: only 25 % steps or null; anything else is ignored', () => {
  for (const p of [0, 25, 50, 75, 100]) assert.equal(cleanPercent({ percent: p }), p);
  assert.equal(cleanPercent({ percent: null }), null);
  assert.equal(cleanPercent(null), null);
  for (const bad of [{ percent: 10 }, { percent: -25 }, { percent: 125 }, { percent: 25.5 }, { percent: '25' }, { percent: true }, {}, 'x', 7, undefined]) {
    assert.equal(cleanPercent(bad), undefined, JSON.stringify(bad));
  }
  const { gate, states } = harness();
  const before = states.length;
  assert.equal(gate.progress({ percent: 33 }), false);
  assert.equal(gate.progress('100'), false);
  assert.equal(states.length, before);
  assert.equal(gate.state.downloadPercent, null);
});

// 0.7.0 launch gate (#712, #714): the core holds sync while it checks, or when
// no check has worked for 7 days; main maps that onto update.gate.
test('cleanHold: getAppInfo and update.hold shapes; lastVerifiedAt only with unverified', () => {
  assert.deepEqual(cleanHold({ updateHold: 'checking' }), { reason: 'checking', lastVerifiedAt: null });
  assert.deepEqual(cleanHold({ updateHold: 'unverified', updateLastVerifiedAt: 1700000000000 }), { reason: 'unverified', lastVerifiedAt: 1700000000000 });
  assert.deepEqual(cleanHold({ reason: 'unverified', lastVerifiedAt: 5 }), { reason: 'unverified', lastVerifiedAt: 5 });
  assert.deepEqual(cleanHold({ reason: 'checking', lastVerifiedAt: 5 }), { reason: 'checking', lastVerifiedAt: null }, 'only with unverified');
  assert.deepEqual(cleanHold({ reason: 'unverified' }), { reason: 'unverified', lastVerifiedAt: null }, '#712 without #714');
  for (const at of [-1, 1.5, '5', NaN, Infinity, 2 ** 60, null]) {
    assert.deepEqual(cleanHold({ reason: 'unverified', lastVerifiedAt: at }), { reason: 'unverified', lastVerifiedAt: null }, String(at));
  }
  assert.equal(cleanHold({ reason: null }), null);
  assert.equal(cleanHold({ updateHold: null, updateLastVerifiedAt: 5 }), null);
  // Unknown or missing: ignored (an older core's getAppInfo has no updateHold).
  for (const v of [{ reason: 'required' }, { reason: 'Checking' }, { updateHold: 1 }, { version: '0.7.0' }, {}, null, undefined, 'checking', []]) {
    assert.equal(cleanHold(v), undefined, JSON.stringify(v));
  }
});

test('checking: active and read-only, required false, reason checking; cleared by null', () => {
  const { gate, states } = harness();
  assert.equal(gate.setHold({ updateHold: 'checking', updateLastVerifiedAt: 9 }), true);
  assert.deepEqual(gate.state, { required: false, version: null, active: true, phase: 'none', endedCall: false, downloadPercent: null, reason: 'checking', lastVerifiedAt: null });
  assert.deepEqual(states.at(-1), gate.state, 'the page hears it (update.gate)');
  // The TL's blocker: the first seconds of every start stay readable.
  for (const c of ['listServers', 'getMessages', 'getAppInfo', 'exportDiagnostics', 'restartToUpdate', 'leaveCall']) assert.equal(gate.allows(c), true, c);
  for (const c of ['sendMessage', 'joinServer', 'joinCall', 'sendSignal', 'createInvite']) assert.equal(gate.allows(c), false, c);
  assert.equal(gate.setHold({ reason: null, lastVerifiedAt: null }), true);
  assert.deepEqual(gate.state, { required: false, version: null, active: false, phase: 'none', endedCall: false, downloadPercent: null, reason: null, lastVerifiedAt: null });
  assert.equal(gate.allows('sendMessage'), true);
});

test('unverified: lastVerifiedAt for Details; Try again clears it; repeats say nothing new', () => {
  const { gate, states } = harness();
  gate.setHold({ updateHold: 'checking' });
  gate.setHold({ reason: 'unverified', lastVerifiedAt: 1700000000000 });
  assert.equal(gate.state.reason, 'unverified');
  assert.equal(gate.state.required, false);
  assert.equal(gate.state.active, true);
  assert.equal(gate.state.lastVerifiedAt, 1700000000000);
  assert.equal(gate.allows('sendMessage'), false);
  const n = states.length;
  assert.equal(gate.setHold({ reason: 'unverified', lastVerifiedAt: 1700000000000 }), false, 'same state: no event');
  assert.equal(gate.setHold({ reason: 'bogus' }), false, 'ignored');
  assert.equal(states.length, n);
  assert.equal(gate.state.reason, 'unverified');
  gate.setHold({ reason: null, lastVerifiedAt: null });
  assert.equal(gate.state.active, false);
  assert.equal(states.at(-1).reason, null);
});

test('a hold never ends a call (no sync, so no call to end); join stays refused', () => {
  const { gate, st } = harness({ inCall: true });
  gate.setHold({ reason: 'unverified' });
  gate.callChanged();
  assert.equal(st.ended, 0);
  assert.equal(gate.state.endedCall, false);
  assert.equal(gate.allows('joinCall'), false);
  assert.equal(gate.allows('leaveCall'), true);
});

test('required wins over a hold, and a cleared hold never clears required', () => {
  const { gate } = harness();
  gate.setHold({ reason: 'unverified', lastVerifiedAt: 7 });
  gate.set({ version: '0.7.1' });
  assert.equal(gate.state.reason, 'required');
  assert.equal(gate.state.required, true);
  assert.equal(gate.state.lastVerifiedAt, null, 'no Details under required');
  gate.setHold({ reason: null });
  assert.equal(gate.state.active, true);
  assert.equal(gate.state.reason, 'required');
  assert.equal(gate.allows('sendMessage'), false);
});

test('SL nit (#727): a getAppInfo answer older than the latest update.hold never re-applies the hold', () => {
  const { gate } = harness();
  const asked = gate.holdMark(); // getAppInfo sent
  gate.setHold({ reason: null, lastVerifiedAt: null }); // the core clears it; this line is read first
  assert.equal(gate.setHold({ updateHold: 'checking' }, asked), false, 'the stale answer is dropped');
  assert.equal(gate.state.active, false);
  // No event in between: the answer counts.
  const fresh = gate.holdMark();
  assert.equal(gate.setHold({ updateHold: 'unverified', updateLastVerifiedAt: 3 }, fresh), true);
  assert.equal(gate.state.reason, 'unverified');
  // A hold is never 'gated' (phase is the required case only, for optional downloads' banner check).
  assert.equal(gate.state.phase, 'none');
});
