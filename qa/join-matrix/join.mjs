// One side of a cross-version join check (run.sh): ROLE=a is the owner,
// ROLE=b the joiner. MODE=new gives B its own identity; MODE=restore
// restores B from A's recovery words (the same identity joining again from
// a second computer). Each side runs its own release's mvs-core, with
// RUST_LOG on; stderr goes to /rendezvous/core-<role>.log (run.sh masks it).

import { spawn } from 'node:child_process';
import { createWriteStream, existsSync, mkdtempSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const ROLE = process.env.ROLE;
const OTHER = ROLE === 'a' ? 'b' : 'a';
const MODE = process.env.MODE ?? 'new';
const JOIN_TIMEOUT = Number(process.env.JOIN_TIMEOUT ?? 120) * 1000;
const PRESERVERS = Number(process.env.PRESERVERS ?? 0);
const MSGS = Number(process.env.MSGS ?? 0);
const ROUNDS = Number(process.env.ROUNDS ?? 1);
const RV = '/rendezvous';
const t0 = Date.now();
const log = (...m) => console.log(`[${ROLE} +${((Date.now() - t0) / 1000).toFixed(1)}s]`, ...m);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// Written then renamed, so the other side never reads a half-written file.
const put = (name, data = {}) => {
  const f = join(RV, `${ROLE}.${name}.json`);
  writeFileSync(`${f}.tmp`, JSON.stringify(data));
  renameSync(`${f}.tmp`, f);
};
async function take(name, timeout = 300_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const f = join(RV, `${OTHER}.${name}.json`);
    if (existsSync(f)) return JSON.parse(readFileSync(f, 'utf8'));
    await sleep(100);
  }
  throw new Error(`timed out waiting for ${OTHER}'s ${name}`);
}

const child = spawn('/core/mvs-core', ['--data-dir', mkdtempSync(join(tmpdir(), `mvs-${ROLE}-`)), '--relay', process.env.MVS_RELAY], {
  stdio: ['pipe', 'pipe', 'pipe'],
  env: { ...process.env, RUST_LOG: process.env.RUST_LOG ?? 'info,sync=debug,api=debug' },
});
child.stderr.pipe(createWriteStream(join(RV, `core-${ROLE}.log`)));
const waiting = new Map();
let next = 1;
createInterface({ input: child.stdout }).on('line', (line) => {
  let m;
  try {
    m = JSON.parse(line);
  } catch {
    return;
  }
  if (m.event) {
    const { link, ...rest } = m.payload ?? {};
    log(`event ${m.event}`, JSON.stringify(rest).slice(0, 160));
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

let result = 'error';
try {
  log(`core ${(await call('getAppInfo')).version}, mode ${MODE}`);
  if (ROLE === 'a' || MODE === 'new') {
    await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate: '1990-01-01' } });
    const words = await call('getRecoveryWords');
    const ch = await call('getRecoveryChallenge').catch(() => null);
    const pos = ch?.positions ?? [1, 5, 9];
    await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
    await call('updateProfile', { input: { displayName: `join-${ROLE}` } });
    if ((process.env.RELAY_ONLY ?? '').split(',').includes(ROLE) || process.env.RELAY_ONLY === 'both') {
      await call('setRelayOnly', { on: true });
      log('relay-only on');
    }
    if (ROLE === 'a') {
      // A long-used identity: PRESERVERS servers, MSGS messages each, before the joins.
      const t1 = Date.now();
      for (let i = 1; i <= PRESERVERS; i++) {
        const p = await call('createServer', { input: { name: `owner server ${i}`, ageRestriction: 'none' } });
        const ch = (await call('listChannels', { serverId: p.id }))[0].id;
        for (let m = 1; m <= MSGS; m++) await call('sendMessage', { channelId: ch, body: `message ${m} in server ${i}` });
      }
      if (PRESERVERS) log(`pre-created ${PRESERVERS} servers x ${MSGS} messages in ${((Date.now() - t1) / 1000).toFixed(1)} s`);
      put('prepared');
      for (let r = 1; r <= ROUNDS; r++) {
        const s = await call('createServer', { input: { name: `join matrix ${r}`, ageRestriction: 'none' } });
        const channel = (await call('listChannels', { serverId: s.id }))[0].id;
        await call('sendMessage', { channelId: channel, body: 'hello from the owner' });
        // The words cross only through the run's private rendezvous folder.
        put(`ready-${r}`, { link: s.inviteLink, words, ownerId: (await call('getIdentity')).id });
        // Sent once the joiner is in: this one it must get (the one above
        // predates its join, so it can't open it: GAP-8, by design).
        const joined = await take(`joined-${r}`, JOIN_TIMEOUT + 30_000).catch(() => null);
        if (joined) await call('sendMessage', { channelId: channel, body: 'hello after the join' });
        const done = await take(`done-${r}`, JOIN_TIMEOUT + 150_000).catch((e) => ({ error: e.message }));
        log(`round ${r}: joiner reports:`, JSON.stringify(done));
        if (r === ROUNDS) log('members now:', JSON.stringify((await call('listMembers', { serverId: s.id })).map((m) => m.displayName || m.id.slice(0, 8))));
      }
      result = 'owner-done';
    }
  }
  for (let r = 1; ROLE === 'b' && r <= ROUNDS; r++) {
    const { link, words, ownerId } = await take(`ready-${r}`, PRESERVERS ? 900_000 : 300_000);
    if (MODE === 'restore' && r === 1) {
      const id = await call('restoreIdentity', { words });
      log(`restored: same identity as the owner = ${id.id === ownerId}`);
      if (process.env.RELAY_ONLY === 'b' || process.env.RELAY_ONLY === 'both') {
        await call('setRelayOnly', { on: true });
        log('relay-only on');
      }
      log('servers right after restore:', JSON.stringify((await call('listServers')).map((s) => s.name)));
    }
    const started = Date.now();
    log('joinServer ->', JSON.stringify(await call('joinServer', { link })));
    const end = started + JOIN_TIMEOUT;
    let server = null;
    while (Date.now() < end) {
      server = (await call('listServers')).find((s) => s.name === `join matrix ${r}`);
      if (server) break;
      await sleep(500);
    }
    if (server) {
      const s = ((Date.now() - started) / 1000).toFixed(1);
      const channel = (await call('listChannels', { serverId: server.id }))[0].id;
      put(`joined-${r}`);
      const sent = await call('sendMessage', { channelId: channel, body: 'hello from the joiner' }).then(
        () => 'ok',
        (e) => e.message,
      );
      // The one sent after the join must arrive. The owner's message from
      // before the invite is sent only seconds before the join, so from
      // 0.6.0 (LM-2 re-seal, #619: messages up to 60 s before a Join) the
      // joiner reads it; up to 0.5.0 it stayed unreadable. Both are by design.
      const bodies = async () => {
        const n = await call('getMessageCount', { channelId: channel }).catch(() => 0);
        return n ? (await call('getMessages', { channelId: channel, start: 0, end: n })).messages.map((m) => m.body) : [];
      };
      const from = Date.now();
      let got = await bodies();
      while (!got.includes('hello after the join') && Date.now() - from < 120_000) {
        await sleep(1000);
        got = await bodies();
      }
      const after = got.includes('hello after the join') ? `received (${((Date.now() - from) / 1000).toFixed(1)} s)` : 'NOT received in 120 s';
      const before = got.includes('hello from the owner') ? 'shown (LM-2 re-seal, within 60 s of the join)' : 'not shown (older than the re-seal window, or a core before 0.6.0)';
      result = `round ${r}: JOINED in ${s} s; owner's message after the join ${after}; from before the invite ${before}; send ${sent}`;
    } else {
      await call('cancelJoin', { link }).catch(() => {});
      result = `round ${r}: HANG: not joined after ${JOIN_TIMEOUT / 1000} s`;
    }
    log(result);
    put(`done-${r}`, { result });
  }
} catch (e) {
  result = `FAIL ${e.message}`;
  log(result);
  if (ROLE === 'b') for (let r = 1; r <= ROUNDS; r++) put(`done-${r}`, { result });
}
await sleep(1000);
child.stdin.end();
process.exit(0);
