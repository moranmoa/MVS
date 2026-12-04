// Diagnostics privacy check (NC-1; run.sh with SCRIPT=diag.mjs). Testers
// attach this file to PUBLIC issues, so: the owner A and a member B join and
// exchange messages (so the network counters fill), then each exports its
// diagnostics and checks the file has only the fixed shape and vocabulary,
// and nothing that could identify anyone.

import { spawn } from 'node:child_process';
import { createWriteStream, existsSync, mkdtempSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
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
async function take(name, timeout = 240_000) {
  const end = Date.now() + timeout;
  const f = join(RV, `${OTHER}.${name}.json`);
  while (Date.now() < end) {
    if (existsSync(f)) {
      try {
        return JSON.parse(readFileSync(f, 'utf8'));
      } catch {}
    }
    await sleep(200);
  }
  throw new Error(`timed out waiting for ${OTHER}'s ${name}`);
}
async function until(fn, timeout) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const v = await fn().catch(() => null);
    if (v) return v;
    await sleep(500);
  }
  return null;
}

const child = spawn('/core/mvs-core', ['--data-dir', mkdtempSync(join(tmpdir(), `mvs-${ROLE}-`)), '--relay', process.env.MVS_RELAY], {
  stdio: ['pipe', 'pipe', 'pipe'],
  env: { ...process.env, RUST_LOG: 'info' },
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

// ---- the rules (core/api/src/netdiag.rs, QA's NC-1 conditions) ----------
// secretRotationsIgnored: a count since #742 (G-53r-2, SL), CONFORMANCE.md.
const TOP = ['app', 'exportedAtMs', 'hasIdentity', 'network', 'secretRotationsIgnored', 'servers', 'storageBytes'];
const PURPOSES = ['join', 'sync', 'call'];
const PATHS = ['direct-lan', 'direct-holepunch', 'direct-public', 'member-relay', 'our-relay', 'none'];
const BUCKETS = ['0', '1-5', '6-20', '21-100', '>100'];
const REACH = ['public', 'port-mapped', 'nat', 'cgnat-likely', 'unknown'];
/** Everything that must never appear anywhere in the file. */
const LEAKS = [
  [/\b(?:\d{1,3}\.){3}\d{1,3}\b/, 'an IPv4 address'],
  [/\b[0-9a-f]{1,4}(?::[0-9a-f]{0,4}){2,7}\b/i, 'an IPv6 address'],
  [/\/(?:ip4|ip6|dns4?|dns6|tcp|udp|p2p|quic|ws)\//, 'a multiaddr'],
  [/12D3KooW[1-9A-HJ-NP-Za-km-z]{20,}/, 'a peer ID'],
  [/[0-9a-f]{64}/i, 'a 64-hex ID'],
  [/mvs:\/\//, 'an invite link'],
  [/@[A-Za-z0-9.-]+\.[a-z]{2,}/, 'an email or host'],
  [/\b[a-z0-9-]+\.(?:vip|com|net|org|io|app|dev|local)\b/i, 'a host name'],
];

function checkFile(text, me) {
  const problems = [];
  let d;
  try {
    d = JSON.parse(text);
  } catch (e) {
    return [`not JSON: ${e.message}`];
  }
  const extra = Object.keys(d).filter((k) => !TOP.includes(k));
  if (extra.length) problems.push(`unexpected top-level keys: ${extra.join(', ')}`);
  if (d.exportedAtMs % 60_000 !== 0) problems.push('exportedAtMs is not rounded to the minute');
  if (d.storageBytes % (1024 * 1024) !== 0) problems.push('storageBytes is not rounded to the MiB');
  if ('secretRotationsIgnored' in d && !(Number.isSafeInteger(d.secretRotationsIgnored) && d.secretRotationsIgnored >= 0))
    problems.push('secretRotationsIgnored is not a count');
  const net = d.network ?? {};
  const netExtra = Object.keys(net).filter((k) => !['connections', 'reachability'].includes(k));
  if (netExtra.length) problems.push(`unexpected network keys: ${netExtra.join(', ')}`);
  if (!REACH.includes(net.reachability)) problems.push(`reachability "${net.reachability}" is not in the vocabulary`);
  const conns = net.connections ?? {};
  for (const k of Object.keys(conns)) if (!PURPOSES.includes(k)) problems.push(`unknown purpose "${k}"`);
  for (const p of PURPOSES) {
    const e = conns[p];
    if (!e) {
      problems.push(`no connections.${p}`);
      continue;
    }
    const keys = Object.keys(e).filter((k) => !['total', 'shares'].includes(k));
    if (keys.length) problems.push(`connections.${p} has extra keys: ${keys.join(', ')}`);
    if (!BUCKETS.includes(e.total)) problems.push(`connections.${p}.total "${e.total}" is not a bucket`);
    const small = ['0', '1-5'].includes(e.total);
    if (e.shares && small) problems.push(`connections.${p} has shares with total ${e.total} (only from 6)`);
    if (!e.shares && !small && BUCKETS.includes(e.total)) problems.push(`connections.${p} has no shares with total ${e.total}`);
    if (e.shares) {
      let sum = 0;
      for (const [path, v] of Object.entries(e.shares)) {
        if (!PATHS.includes(path)) problems.push(`connections.${p}.shares has unknown path "${path}"`);
        if (!Number.isInteger(v) || v < 0 || v > 100 || v % 10 !== 0) problems.push(`connections.${p}.shares.${path} = ${v} (must be 0..100 in steps of 10)`);
        sum += v;
      }
      if (Math.abs(sum - 100) > 20) problems.push(`connections.${p}.shares sum to ${sum}`);
    }
  }
  for (const [re, what] of LEAKS) {
    const m = text.match(re);
    if (m) problems.push(`contains ${what}: "${m[0].slice(0, 12)}…"`);
  }
  for (const secret of me) if (secret && text.includes(secret)) problems.push(`contains this side's own ${secret.length > 20 ? 'identity ID' : 'name or code'}`);
  return problems;
}

try {
  await call('createIdentity', { input: { locale: 'en', country: 'IL', birthDate: '1990-01-01' } });
  const words = await call('getRecoveryWords');
  const ch = await call('getRecoveryChallenge').catch(() => null);
  const pos = ch?.positions ?? [1, 5, 9];
  await call('checkRecoveryWords', { answers: Object.fromEntries(pos.map((p) => [p, words[p - 1]])) });
  const name = `diag-${ROLE}-tester`;
  await call('updateProfile', { input: { displayName: name } });
  const id = await call('getIdentity');
  let channel;
  if (ROLE === 'a') {
    const s = await call('createServer', { input: { name: 'diag server', ageRestriction: 'none' } });
    channel = (await call('listChannels', { serverId: s.id }))[0].id;
    put('ready', { link: s.inviteLink });
    await take('joined');
  } else {
    const { link } = await take('ready');
    await call('joinServer', { link });
    const s = await until(async () => (await call('listServers')).find((x) => x.name === 'diag server'), 180_000);
    result(!!s, 'joined the owner\'s server');
    if (!s) throw new Error('join failed');
    channel = (await call('listChannels', { serverId: s.id }))[0].id;
    put('joined');
  }
  for (let i = 0; i < 3; i++) await call('sendMessage', { channelId: channel, body: `diag ${ROLE} ${i}` });
  await sleep(20_000); // let sync rounds count connections
  const text = await call('exportDiagnostics');
  writeFileSync(join(RV, `diagnostics-${ROLE}.json`), text);
  const problems = checkFile(text, [name, id.shortCode, id.id]);
  result(problems.length === 0, 'the diagnostics file has only the fixed shape and vocabulary, and nothing identifying', problems.join('; '));
  const net = JSON.parse(text).network;
  console.log(`INFO ${ROLE}: network block ${JSON.stringify(net)}`);
  // NC-1 (#658): the joiner's own join is counted, so B's join total is never "0".
  if (ROLE === 'b') {
    const jt = net?.connections?.join?.total;
    result(jt !== undefined && jt !== '0', 'the joiner counts its own join (connections.join.total is not "0", NC-1 #658)', `total ${jt}`);
  }
  put('done', { failed });
  await take('done').catch(() => {});
} catch (e) {
  result(false, 'the check stopped', e.message);
  put('done', { error: e.message });
}
await sleep(500);
child.stdin.end();
process.exit(failed ? 1 : 0);
