// 0.6.0 relay gate check (run.sh with SCRIPT=relaygate.mjs): RELAY-02 core
// steps, RELAY-03 and the core side of PORTMAP-01/02 from
// qa/manual/0.6.0-checklist.md, over the real JSON-lines sidecar. A is an
// adult who owns a server (relaying "auto" with a role); B is under 18.

import { spawn } from 'node:child_process';
import { createWriteStream, mkdtempSync, renameSync, writeFileSync, existsSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const ROLE = process.env.ROLE;
const OTHER = ROLE === 'a' ? 'b' : 'a';
const RV = '/rendezvous';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failed = 0;
const result = (ok, text, detail = '') => {
  if (!ok) failed++;
  console.log(`${ok ? 'PASS' : 'FAIL'} ${ROLE}: ${text}${detail ? ` (${detail})` : ''}`);
};
const put = (name, data = {}) => {
  const f = join(RV, `${ROLE}.${name}.json`);
  writeFileSync(`${f}.tmp`, JSON.stringify(data));
  renameSync(`${f}.tmp`, f);
};
async function take(name, timeout = 600_000) {
  const end = Date.now() + timeout;
  const f = join(RV, `${OTHER}.${name}.json`);
  while (Date.now() < end) {
    if (existsSync(f)) {
      try {
        return JSON.parse(readFileSync(f, 'utf8'));
      } catch {}
    }
    await sleep(500);
  }
  throw new Error(`timed out waiting for ${OTHER}'s ${name}`);
}

const dataDir = mkdtempSync(join(tmpdir(), `mvs-${ROLE}-`));
let child;
const waiting = new Map();
let next = 1;
function start() {
  child = spawn('/core/mvs-core', ['--data-dir', dataDir, '--relay', process.env.MVS_RELAY], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, RUST_LOG: 'info' },
  });
  child.stderr.pipe(createWriteStream(join(RV, `core-${ROLE}.log`), { flags: 'a' }));
  createInterface({ input: child.stdout }).on('line', (line) => {
    let m;
    try {
      m = JSON.parse(line);
    } catch {
      return;
    }
    if (m.id === undefined || !waiting.has(m.id)) return;
    const { resolve } = waiting.get(m.id);
    waiting.delete(m.id);
    resolve(m);
  });
}
/** The raw answer: { ok } or { error }. */
const raw = (cmd, a = {}) =>
  new Promise((resolve) => {
    const id = next++;
    waiting.set(id, { resolve });
    child.stdin.write(`${JSON.stringify({ id, cmd, args: a })}\n`);
  });
const call = async (cmd, a = {}) => {
  const m = await raw(cmd, a);
  if (m.error) throw new Error(`${cmd}: ${JSON.stringify(m.error)}`);
  return m.ok;
};
const mr = () => call('getMemberRelay');
const show = (r) => `effective=${r.effective} reason=${r.reason ?? '-'} portMap=${JSON.stringify(r.portMap)}`;
async function restart() {
  const gone = new Promise((r) => child.once('exit', r));
  child.stdin.end();
  setTimeout(() => child.kill('SIGTERM'), 5000);
  await gone;
  start();
  await sleep(1500);
}

start();
try {
  const birthDate = ROLE === 'a' ? '1990-01-01' : '2012-01-01';
  await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate } });
  const words = await call('getRecoveryWords');
  const ch = await call('getRecoveryChallenge').catch(() => null);
  const pos = ch?.positions ?? [1, 5, 9];
  await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
  await call('createServer', { input: { name: `gate ${ROLE}`, ageRestriction: 'none' } });
  await call('markMemberRelayDisclosureSeen');

  if (ROLE === 'a') {
    // RELAY-02 [QA] 1: fails closed before the shell's first report.
    let r = await mr();
    console.log(`INFO a: fresh ${show(r)}`);
    result(!r.effective && ['metered', 'on-battery'].includes(r.reason), 'RELAY-02.1 fresh core: off until the shell reports (fails closed)', show(r));
    // PORTMAP-01.1 (core): off by default, never on by itself.
    result(r.portMap.on === false && r.portMap.state?.kind === 'off', 'PORTMAP-01.1 port mapping off by default', JSON.stringify(r.portMap));
    // PORTMAP-02.5: no ask while paused.
    result(r.portMap.ask === false, 'PORTMAP-02.5 no ask while paused on battery');

    // RELAY-02.2
    await call('setMetered', { metered: false });
    r = await mr();
    result(!r.effective && r.reason === 'on-battery', 'RELAY-02.1 not metered, battery not reported yet: off, reason on-battery', show(r));
    await call('setOnBattery', { onBattery: false });
    r = await mr();
    result(r.effective && !r.reason, 'RELAY-02.2 on AC and not metered: relaying effective', show(r));

    // RELAY-02.3: the order, metered before on-battery.
    await call('setOnBattery', { onBattery: true });
    r = await mr();
    result(!r.effective && r.reason === 'on-battery', 'RELAY-02.3a on battery: off, reason on-battery', show(r));
    await call('setMetered', { metered: true });
    r = await mr();
    result(!r.effective && r.reason === 'metered', 'RELAY-02.3b on battery and metered: reason metered first', show(r));
    await call('setMetered', { metered: false });
    await call('setOnBattery', { onBattery: false });

    // RELAY-02.4: strict args (the page allow-list is the desktop's test, #573).
    for (const bad of [{ onBattery: 'yes' }, {}, { onBattery: true, x: 1 }]) {
      const m = await raw('setOnBattery', bad);
      result(m.error?.code === 'bad-request', `RELAY-02.4 setOnBattery ${JSON.stringify(bad)} refused`, JSON.stringify(m.error ?? m.ok));
    }

    // PORTMAP-01.2 (core): the choice, the state, no address.
    let m = await raw('setPortMap', { on: true });
    result(m.ok?.portMap?.on === true, 'PORTMAP-01.2 setPortMap on stores the choice', JSON.stringify(m.ok?.portMap ?? m.error));
    for (const bad of [{ on: 'yes' }, {}, { on: true, x: 1 }]) {
      const e = await raw('setPortMap', bad);
      result(e.error?.code === 'bad-request', `PORTMAP-01.2 setPortMap ${JSON.stringify(bad)} refused`);
    }
    await sleep(15_000); // a sync round or two: the router (none here) answers
    r = await mr();
    console.log(`INFO a: mapping on, no router in Docker: ${show(r)}`);
    const text = JSON.stringify(r);
    result(!/\b(?:\d{1,3}\.){3}\d{1,3}\b|\/ip[46]\//.test(text), 'PORTMAP-01.2 member relay state carries no address');
    result(r.portMap.ask === false, 'PORTMAP-02.2 no ask once a choice was made');

    // PORTMAP-01.3: paused keeps the choice, state off.
    await call('setOnBattery', { onBattery: true });
    await sleep(2000);
    r = await mr();
    result(r.portMap.on === true && r.portMap.state?.kind === 'off' && !r.portMap.ask, 'PORTMAP-01.3 paused: choice kept, state off, no ask', show(r));
    await call('setOnBattery', { onBattery: false });

    // PORTMAP-01.4 / RELAY-03.2: relay only.
    await call('setRelayOnly', { on: true });
    await sleep(2000);
    r = await mr();
    result(!r.effective && r.reason === 'relay-only', 'RELAY-03.2 relay only: off, reason relay-only', show(r));
    result(r.portMap.on === true && r.portMap.state?.kind === 'off' && !r.portMap.ask, 'PORTMAP-01.4 relay only: no mapping, choice kept', JSON.stringify(r.portMap));
    await call('setRelayOnly', { on: false });

    // Relaying off.
    await call('setMemberRelay', { setting: 'off' });
    await sleep(2000);
    r = await mr();
    result(!r.effective && r.portMap.state?.kind === 'off' && !r.portMap.ask, 'PORTMAP-01.4 relaying off: no mapping, no ask', show(r));
    await call('setMemberRelay', { setting: 'auto' });

    // PORTMAP-01.5: turned off.
    await call('setPortMap', { on: false });
    r = await mr();
    result(r.portMap.on === false && r.portMap.state?.kind === 'off', 'PORTMAP-01.5 turned off: state off', JSON.stringify(r.portMap));

    // RELAY-02.5: restart resets on-battery; the port choice persists.
    await call('setPortMap', { on: true });
    await restart();
    r = await mr();
    result(!r.effective && ['metered', 'on-battery'].includes(r.reason), 'RELAY-02.5 after a restart: off again until the shell reports (fails closed)', show(r));
    result(r.portMap.on === true, 'PORTMAP the port choice survives a restart', JSON.stringify(r.portMap));
  } else {
    // RELAY-03.1: under 18.
    await call('setMetered', { metered: false });
    await call('setOnBattery', { onBattery: false });
    let r = await mr();
    result(!r.effective && r.reason === 'minor', 'RELAY-03.1 under 18: off, reason minor', show(r));
    await call('setMemberRelay', { setting: 'on' });
    const m = await raw('setPortMap', { on: true });
    await sleep(5000);
    r = await mr();
    console.log(`INFO b: minor setPortMap answer ${JSON.stringify(m.error ?? m.ok?.portMap)}`);
    result(!r.effective && r.portMap.state?.kind === 'off' && !r.portMap.ask, 'RELAY-03.1/PORTMAP-02.5 under 18: no mapping, no ask', show(r));
  }
  put('done', { failed });
  await take('done', 120_000).catch(() => {});
} catch (e) {
  result(false, 'the check stopped', e.message);
  put('done', { error: e.message });
}
await sleep(500);
child.stdin.end();
process.exit(failed ? 1 : 0);
