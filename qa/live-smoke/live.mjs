// Live release smoke, one side (ROLE=a owner, ROLE=b member): a release's
// mvs-core against the LIVE relay from that release's mvs-config.json.
// A creates a fresh server each round; B joins it by invite and sends; A
// answers. Per round: time to join, and time to first message each way.
//
// The two containers sit on separate Docker networks, so they meet only
// through the relay (run.sh). The relay address is never printed here.

import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const ROLE = process.env.ROLE;
const OTHER = ROLE === 'a' ? 'b' : 'a';
const ROUNDS = Number(process.env.ROUNDS ?? 10);
const cfg = JSON.parse(readFileSync('/cfg/mvs-config.json', 'utf8'));
const RV = '/rendezvous';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// Written whole (tmp + rename), since RV can be a folder two machines sync.
const put = (name, data = {}) => {
  const f = join(RV, `${ROLE}.${name}.json`);
  writeFileSync(`${f}.tmp`, JSON.stringify(data));
  renameSync(`${f}.tmp`, f);
};
async function take(name, timeout = 300_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const f = join(RV, `${OTHER}.${name}.json`);
    if (existsSync(f)) {
      try {
        return JSON.parse(readFileSync(f, 'utf8'));
      } catch {
        // half-synced: read it again
      }
    }
    await sleep(100);
  }
  throw new Error(`timed out waiting for ${OTHER}'s ${name}`);
}

// --update-root, as the packaged shell passes it: a release core from 0.7.0
// on (built with MVS_APP_VERSION) never syncs without it and refuses writes
// with update-required. With it, the launch check runs against the public
// update manifest first (always-required-update.md §2). A core without
// MVS_APP_VERSION ignores it (in-app update stays off).
const args = [
  '--data-dir', mkdtempSync(join(tmpdir(), `mvs-live-${ROLE}-`)),
  '--update-root', mkdtempSync(join(tmpdir(), `mvs-root-${ROLE}-`)),
  '--relay', cfg.relay,
];
for (const b of (cfg.bootstrap ?? []).slice(0, 4)) args.push('--bootstrap', b);
// JOIN_LOG=1: the core's join steps and sync's debug lines (the desktop's
// MVS_DEBUG_LOG filter) go to stdout as "core: ...", and run.sh masks them.
// Otherwise stderr is dropped: the core logs addresses.
const JOIN_LOG = process.env.JOIN_LOG === '1';
const child = spawn('/core/mvs-core', args, {
  stdio: ['pipe', 'pipe', 'pipe'],
  env: { ...process.env, ...(JOIN_LOG ? { RUST_LOG: 'off,mvs::join=debug,mvs::keys=debug,mvs::lock=debug,sync=debug' } : {}) },
});
if (JOIN_LOG) createInterface({ input: child.stderr }).on('line', (l) => console.log(`core: ${l}`));
else child.stderr.on('data', () => {});
const waiting = new Map();
let next = 1;
// #288: a held send ends with a message.updated that replaces its pending-… ID (or fails it).
// That update can come in the same stdout chunk as the sendMessage reply, so
// readline hands it over before sendTimed has registered the ID: every
// outcome is kept in `settled` too (with its arrival time) for sendTimed to find.
const held = new Map();
const settled = new Map();
createInterface({ input: child.stdout }).on('line', (line) => {
  let m;
  try {
    m = JSON.parse(line);
  } catch {
    return;
  }
  if (m.event === 'message.updated') {
    const p = m.payload ?? {};
    const id = p.replaces ?? (p.sendState === 'failed' ? p.id : null);
    if (id) {
      const done = { outcome: p.replaces ? 'sent' : 'failed', at: Date.now() };
      if (held.has(id)) {
        held.get(id)(done);
        held.delete(id);
      } else {
        settled.set(id, done);
        if (settled.size > 100) settled.delete(settled.keys().next().value);
      }
    }
    return;
  }
  if (m.id === undefined || !waiting.has(m.id)) return;
  const { resolve, reject } = waiting.get(m.id);
  waiting.delete(m.id);
  m.error ? reject(new Error(JSON.stringify(m.error))) : resolve(m.ok);
});
const call = (cmd, a = {}) =>
  new Promise((resolve, reject) => {
    const id = next++;
    waiting.set(id, { resolve, reject: (e) => reject(new Error(`${cmd}: ${e.message}`)) });
    child.stdin.write(`${JSON.stringify({ id, cmd, args: a })}\n`);
  });
async function until(fn, timeout) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const v = await fn().catch(() => null);
    if (v) return v;
    await sleep(200);
  }
  return null;
}
/**
 * Sends, and when the core holds the message for its channel key (#288: a
 * member's first send right after joining returns as `pending-…`), waits for
 * the real send. Returns { keyWait: ms, or null when not held; at: when it
 * really went out }, so delivery times leave the key wait out.
 */
async function sendTimed(channelId, body) {
  const start = Date.now();
  const m = await call('sendMessage', { channelId, body });
  if (!String(m?.id ?? '').startsWith('pending-')) return { keyWait: null, at: Date.now() };
  const early = settled.get(m.id);
  settled.delete(m.id);
  const { outcome, at } =
    early ??
    (await new Promise((resolve) => {
      held.set(m.id, resolve);
      setTimeout(() => {
        if (held.delete(m.id)) resolve({ outcome: 'timeout', at: Date.now() });
      }, 150_000);
    }));
  if (outcome !== 'sent') throw new Error(`held send ${outcome} after ${at - start} ms`);
  return { keyWait: at - start, at };
}
const general = async (serverId) => (await call('listChannels', { serverId }))[0].id;
const bodies = async (channelId) => {
  const n = await call('getMessageCount', { channelId });
  return n ? (await call('getMessages', { channelId, start: 0, end: n })).messages.map((m) => m.body) : [];
};
/**
 * Starts watching the channel for a message starting with `prefix` before
 * the other side's rendezvous file can arrive, and stamps its arrival on the
 * local clock. Across two machines the file comes through a synced folder,
 * often after the message itself, so waiting for the file first would time
 * the folder sync, not delivery. `.done` resolves { at, body }, or null on
 * timeout or stop().
 */
function watch(channelId, prefix, timeout) {
  let stopped = false;
  const done = until(async () => {
    if (stopped) return { at: null, body: null };
    const body = (await bodies(channelId)).find((b) => b.startsWith(prefix));
    return body ? { at: Date.now(), body } : null;
  }, timeout).then((v) => (v?.at == null ? null : v));
  return { done, stop: () => (stopped = true) };
}

const rows = [];
try {
  let info = await call('getAppInfo');
  console.log(`${ROLE}: core ${info.version}`);
  // The launch check (0.7.0+, LAUNCH_CHECK_TIMEOUT 15 s): wait for it to settle.
  const t = Date.now();
  while (info.updateHold === 'checking' && Date.now() - t < 30_000) {
    await sleep(250);
    info = await call('getAppInfo');
  }
  if (info.updateHold !== undefined) console.log(`${ROLE}: launch check settled to ${info.updateHold ?? 'no hold'} after ${Date.now() - t} ms`);
  if (info.updateHold) throw new Error(`held as ${info.updateHold}: writes would be refused`);
  await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate: '1990-01-01' } });
  const words = await call('getRecoveryWords');
  const ch = await call('getRecoveryChallenge').catch(() => null);
  const pos = ch?.positions ?? [1, 5, 9];
  await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
  await call('updateProfile', { input: { displayName: `live-${ROLE}` } });

  for (let r = 1; r <= ROUNDS; r++) {
    if (ROLE === 'a') {
      const s = await call('createServer', { input: { name: `live smoke ${r}`, ageRestriction: 'none' } });
      const chan = await general(s.id);
      put(`invite-${r}`, { link: s.inviteLink });
      // B's join (up to 120 s), refusals (60 s) and key wait (150 s) come first.
      const arrival = watch(chan, `hello ${r} `, 400_000);
      const { at, text } = await take(`sent-${r}`, 400_000).catch((e) => {
        arrival.stop();
        throw e;
      });
      if (text === '(no join)') arrival.stop();
      const got = await arrival.done;
      const bToA = got && got.body === text ? got.at - at : null;
      const reply = `reply ${r} ${Date.now()}`;
      const sent = await sendTimed(chan, reply);
      put(`reply-${r}`, { at: sent.at, text: reply });
      const { aToB, keyWait } = await take(`got-${r}`);
      rows.push({ round: r, bKeyWait: keyWait ?? null, bToA, aToB, aKeyWait: sent.keyWait });
      // Both directions count from the real send; B's first-send key wait (#288) is reported apart.
      const kw = keyWait == null ? 'not held' : `${keyWait} ms`;
      const aHeld = sent.keyWait == null ? '' : ` (A's reply held ${sent.keyWait} ms)`;
      console.log(`round ${r}: B key wait ${kw}, B->A ${bToA ?? 'MISSING'} ms, A->B ${aToB ?? 'MISSING'} ms${aHeld}`);
    } else {
      const { link } = await take(`invite-${r}`);
      console.log(`round ${r}: join start ${new Date().toISOString()}`);
      const t0 = Date.now();
      await call('joinServer', { link });
      const s = await until(async () => (await call('listServers')).find((x) => x.name === `live smoke ${r}`), 120_000);
      const join = s ? Date.now() - t0 : null;
      console.log(`round ${r}: join ${join === null ? 'FAILED (120 s)' : `${(join / 1000).toFixed(1)} s`}`);
      if (!s) {
        put(`sent-${r}`, { at: Date.now(), text: '(no join)' });
        put(`got-${r}`, { aToB: null });
        rows.push({ round: r, join: null });
        continue;
      }
      const chan = await general(s.id);
      const text = `hello ${r} ${Date.now()}`;
      // The joiner may be refused (not-allowed) until its join is accepted: wait, and say how long.
      const t1 = Date.now();
      let refusals = 0;
      let sent;
      for (;;) {
        try {
          sent = await sendTimed(chan, text);
          break;
        } catch (e) {
          if (!/not-allowed/.test(e.message) || Date.now() - t1 > 60_000) throw e;
          refusals++;
          await sleep(500);
        }
      }
      // #285: the first send right after the join must succeed (no not-allowed).
      console.log(
        refusals
          ? `round ${r}: FAIL first send refused ${refusals}x (not-allowed); it worked ${((Date.now() - t1) / 1000).toFixed(1)} s after joining`
          : `round ${r}: first send OK (${Date.now() - t1} ms${sent.keyWait == null ? ', not held' : `, of which ${sent.keyWait} ms held for the channel key`})`,
      );
      const arrival = watch(chan, `reply ${r} `, 300_000);
      put(`sent-${r}`, { at: sent.at, text });
      const reply = await take(`reply-${r}`).catch((e) => {
        arrival.stop();
        throw e;
      });
      const got = await arrival.done;
      put(`got-${r}`, { aToB: got && got.body === reply.text ? got.at - reply.at : null, keyWait: sent.keyWait });
      rows.push({ round: r, join, keyWait: sent.keyWait });
    }
  }
} catch (e) {
  console.log(`${ROLE}: FAIL ${e.message}`);
  put('abort');
}
writeFileSync(join(RV, `rows-${ROLE}.json`), JSON.stringify(rows));
child.stdin.end();
process.exit(0);
