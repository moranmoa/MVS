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
function watch(channelId, match, timeout) {
  const test = typeof match === 'function' ? match : (b) => b.startsWith(match);
  let stopped = false;
  const done = until(async () => {
    if (stopped) return { at: null, body: null };
    const body = (await bodies(channelId)).find(test);
    return body ? { at: Date.now(), body } : null;
  }, timeout).then((v) => (v?.at == null ? null : v));
  return { done, stop: () => (stopped = true) };
}
/**
 * B's first send in a round: the joiner may be refused (not-allowed) until
 * its join is accepted, so it retries for up to 60 s and says how long.
 */
async function firstSend(chan, text, r) {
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
  return sent;
}
/** joinServer, then the time until the new server is listed (null: not in 120 s). */
async function joinTimed(link, match) {
  const t0 = Date.now();
  const st = await call('joinServer', { link });
  if (st?.phase === 'invalid') throw new Error('joinServer: the invite link is invalid (copy the whole link)');
  const s = await until(async () => (await call('listServers')).find(match), 120_000);
  return { s, join: s ? Date.now() - t0 : null };
}

// INVITE_MODE=paste: no shared folder (README "Pasted invite"). A writes the
// first invite to /rendezvous/invite.txt, which run.sh shows on A's terminal
// only; B gets it as MVS_INVITE. Everything after that goes through the
// round-1 server's channel (the control channel): A posts each next round's
// invite there, each round's turnaround ("turn"), then "end"; B answers "done". Times use one clock each:
// B's round trip (hello really sent → reply listed) and A's turnaround
// (hello listed → reply sent), so no clock sync is needed.
const PASTE = process.env.INVITE_MODE === 'paste';
const RUN = process.env.RUN_ID || 'run';
const JOIN_WAIT = Number(process.env.JOIN_WAIT_S ?? 1800) * 1000;

const rows = [];
try {
  let info = await call('getAppInfo');
  console.log(`${ROLE}: core ${info.version}`);
  // The launch check (0.7.0+, LAUNCH_CHECK_TIMEOUT 15 s): wait for it to
  // settle. A core before 0.7.0 has no launch check (no updateHold): nothing
  // to wait for, and no "settled" line.
  const t = Date.now();
  while (info.updateHold === 'checking' && !info.updateRequired && Date.now() - t < 30_000) {
    await sleep(250);
    info = await call('getAppInfo');
  }
  if (info.updateHold !== undefined) console.log(`${ROLE}: launch check settled to ${info.updateHold ?? 'no hold'} after ${Date.now() - t} ms`);
  // A signed manifest revoked this version: every write would fail with
  // update-required. Say so now instead of failing the first createServer.
  if (info.updateRequired) {
    throw new Error(
      `update required: the update manifest revokes core ${info.version} (newer: ${info.updateRequired.version ?? 'none yet'}); run a newer core (TAG or CORE_TGZ)`,
    );
  }
  if (info.updateHold) throw new Error(`held as ${info.updateHold}: writes would be refused`);
  await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate: '1990-01-01' } });
  const words = await call('getRecoveryWords');
  const ch = await call('getRecoveryChallenge').catch(() => null);
  const pos = ch?.positions ?? [1, 5, 9];
  await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
  await call('updateProfile', { input: { displayName: `live-${ROLE}` } });

  if (PASTE && ROLE === 'a') {
    const name = (r) => `live smoke ${RUN} ${r}`;
    const s1 = await call('createServer', { input: { name: name(1), ageRestriction: 'none' } });
    const ctl = await general(s1.id);
    // Never on stdout: the link goes to A's terminal through run.sh only.
    writeFileSync(join(RV, 'invite.txt.tmp'), `${s1.inviteLink}\n`);
    renameSync(join(RV, 'invite.txt.tmp'), join(RV, 'invite.txt'));
    console.log(`a: run ${RUN}: round 1 invite ready; waiting up to ${JOIN_WAIT / 1000} s for side B`);
    for (let r = 1; r <= ROUNDS; r++) {
      let chan = ctl;
      if (r > 1) {
        const s = await call('createServer', { input: { name: name(r), ageRestriction: 'none' } });
        chan = await general(s.id);
        await sendTimed(ctl, `invite ${r} ${s.inviteLink}`);
      }
      const got = await watch(chan, `hello ${r} `, r === 1 ? JOIN_WAIT : 400_000).done;
      if (!got) throw new Error(r === 1 ? `side B sent nothing in ${JOIN_WAIT / 1000} s (did it join?)` : `no hello ${r} from B in 400 s`);
      const sent = await sendTimed(chan, `reply ${r} ${Date.now()}`);
      // Known only once the send is out: B reads it from the control channel.
      await sendTimed(ctl, `turn ${r} ${sent.at - got.at}`);
      rows.push({ round: r, aTurnaround: sent.at - got.at });
      console.log(`round ${r}: B's hello listed, reply sent ${sent.at - got.at} ms later`);
    }
    await sendTimed(ctl, 'end');
    // Stay up until B has the last reply (it answers "done").
    const fin = await watch(ctl, (b) => b === 'done', 300_000).done;
    console.log(fin ? 'a: B is done' : 'a: FAIL no "done" from B in 300 s');
  } else if (PASTE) {
    const link = (process.env.MVS_INVITE ?? '').trim();
    if (!link) throw new Error('MVS_INVITE is empty: paste side A\'s invite link');
    let ctl = null;
    for (let r = 1; r <= 100; r++) {
      let l = link;
      if (r > 1) {
        const m = await watch(ctl, (b) => b === 'end' || b.startsWith(`invite ${r} `), 400_000).done;
        if (!m) throw new Error(`no invite ${r} (or end) from A in 400 s`);
        if (m.body === 'end') break;
        l = m.body.slice(`invite ${r} `.length);
      }
      const known = new Set((await call('listServers')).map((x) => x.id));
      console.log(`round ${r}: join start ${new Date().toISOString()}`);
      const { s, join } = await joinTimed(l, (x) => !known.has(x.id));
      console.log(`round ${r}: join ${join === null ? 'FAILED (120 s)' : `${(join / 1000).toFixed(1)} s`}${s ? ` (${s.name})` : ''}`);
      if (!s) throw new Error(`round ${r}: join failed`);
      const chan = await general(s.id);
      if (r === 1) ctl = chan;
      const sent = await firstSend(chan, `hello ${r} ${Date.now()}`, r);
      const got = await watch(chan, `reply ${r} `, 300_000).done;
      if (!got) throw new Error(`round ${r}: no reply from A in 300 s`);
      const rtt = got.at - sent.at;
      const tm = await watch(ctl, `turn ${r} `, 30_000).done;
      const turn = tm ? Number(tm.body.split(' ')[2]) : NaN;
      // Each way, roughly: half of the round trip without A's turnaround.
      const oneWay = Number.isFinite(turn) ? Math.round((rtt - turn) / 2) : null;
      rows.push({ round: r, join, keyWait: sent.keyWait, roundTrip: rtt, aTurnaround: Number.isFinite(turn) ? turn : null, oneWayEst: oneWay });
      console.log(`round ${r}: round trip ${rtt} ms (A's turnaround ${turn} ms, each way ~${oneWay} ms)`);
    }
    await sendTimed(ctl, 'done');
    await sleep(5000); // let "done" reach A before this core stops
  } else for (let r = 1; r <= ROUNDS; r++) {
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
      const { s, join } = await joinTimed(link, (x) => x.name === `live smoke ${r}`);
      console.log(`round ${r}: join ${join === null ? 'FAILED (120 s)' : `${(join / 1000).toFixed(1)} s`}`);
      if (!s) {
        put(`sent-${r}`, { at: Date.now(), text: '(no join)' });
        put(`got-${r}`, { aToB: null });
        rows.push({ round: r, join: null });
        continue;
      }
      const chan = await general(s.id);
      const text = `hello ${r} ${Date.now()}`;
      const sent = await firstSend(chan, text, r);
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
  if (!PASTE) put('abort');
}
writeFileSync(join(RV, `rows-${ROLE}.json`), JSON.stringify(rows));
// This side's own results, so a run needs no file from the other machine.
console.log(`summary ${ROLE}: ${JSON.stringify(rows)}`);
child.stdin.end();
process.exit(0);
