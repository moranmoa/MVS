// Checks each live update channel's signed manifest, so the owner re-signs
// well before clients refuse it (SL ops rule: every live channel always
// carries a signed, unexpired manifest). Dependency-free, Node >= 18.
//
//   node check-manifest-expiry.mjs [--channels "alpha beta"] [--warn-days 5]
//        [--root core/updater/trust/root.json] [--newest <version>|none]
//        [--file <channel>=<path> ...]
//
// For each channel it reads
//   https://github.com/<repo>/releases/download/update-<channel>/manifest.json
// (GITHUB_REPOSITORY, default moranmoa/MVS) or, with --file, a local copy
// (tests, offline). It decodes `signed` (the manifest body as a JSON string,
// core/updater/src/manifest.rs) and reports version, issued_at and
// expires_at. Per channel:
// - error: expired, missing, unreadable, unsigned, or for the wrong channel;
// - warning: --warn-days or less left;
// - warning: fewer signatures by the pinned root's keys (--root) than its
//   threshold. That is not a signature check (`updater verify` does that when
//   publishing); it catches a manifest signed by an unexpected key, or a root
//   rotation the pinned root.json hasn't caught up with;
// - warning: the channel serves an older version than the newest published
//   release (a non-draft v* GitHub release, or --newest; "none" skips it), so
//   in-app updates never offered the newer one.
//
// Exit status 0 when every channel is ok, 1 otherwise. Prints one line per
// channel and, under GitHub Actions, annotations and a step summary
// (also written to manifest-expiry-report.md for the workflow's issue step).
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const DAY = 86400;
const VERSION = /^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const RANK = { ok: 0, warning: 1, error: 2 };

function args(argv) {
  const out = { channels: "alpha beta", "warn-days": "5", root: "core/updater/trust/root.json", newest: "", file: [] };
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i]?.replace(/^--/, "");
    const value = argv[i + 1];
    if (!argv[i]?.startsWith("--") || value === undefined || !(key in out)) {
      console.error(`usage: check-manifest-expiry.mjs [--channels "alpha beta"] [--warn-days 5] [--root <root.json>] [--newest <version>|none] [--file <channel>=<path> ...]`);
      process.exit(2);
    }
    if (key === "file") out.file.push(value);
    else out[key] = value;
  }
  return out;
}

// Decodes a signed manifest: { body, signers } (signers = the signatures'
// hex public keys), or throws a short reason.
export function readManifest(text) {
  let outer;
  try {
    outer = JSON.parse(text);
  } catch {
    throw new Error("not JSON");
  }
  if (typeof outer?.signed !== "string") throw new Error("no `signed` body");
  if (!Array.isArray(outer.signatures) || outer.signatures.length === 0) throw new Error("no signatures");
  let body;
  try {
    body = JSON.parse(outer.signed);
  } catch {
    throw new Error("`signed` is not a JSON body");
  }
  for (const k of ["channel", "version", "issued_at", "expires_at"]) {
    if (body[k] === undefined) throw new Error(`body has no ${k}`);
  }
  if (!Number.isInteger(body.issued_at) || !Number.isInteger(body.expires_at)) throw new Error("bad timestamps");
  const signers = outer.signatures.map((s) => String(s?.key ?? "").toLowerCase());
  return { body, signers };
}

// Compares x.y.z versions (a leading "v" is ignored): <0, 0, >0.
export function compareVersions(a, b) {
  const pa = VERSION.exec(a)?.slice(1).map(Number);
  const pb = VERSION.exec(b)?.slice(1).map(Number);
  if (!pa || !pb) return NaN;
  for (let i = 0; i < 3; i++) if (pa[i] !== pb[i]) return pa[i] - pb[i];
  return 0;
}

// One channel's verdict: { level: "ok" | "warning" | "error", text }.
// `root` ({ keys, threshold }) and `newest` (a version) are optional.
export function judge(channel, { body, signers = [] }, now, warnDays, { root, newest } = {}) {
  if (body.channel !== channel) {
    return { level: "error", text: `${channel}: manifest is for channel "${body.channel}"` };
  }
  const left = (body.expires_at - now) / DAY;
  const when = new Date(body.expires_at * 1000).toISOString().replace(".000", "");
  const base = `${channel}: v${body.version}, issued ${new Date(body.issued_at * 1000).toISOString().slice(0, 10)}, expires ${when}`;
  const found = [];
  if (left <= 0) {
    found.push(["error", `EXPIRED ${(-left).toFixed(1)} days ago; clients refuse it. Re-sign now (RELEASING.md).`]);
  } else if (left <= warnDays) {
    found.push(["warning", `${left.toFixed(1)} days left; re-sign soon (RELEASING.md).`]);
  }
  if (root) {
    const pinned = new Set(root.keys.map((k) => k.toLowerCase()));
    const byRoot = new Set(signers.filter((k) => pinned.has(k))).size;
    if (byRoot < root.threshold) {
      found.push(["warning", `signed by ${byRoot} of the pinned root's keys (threshold ${root.threshold}): unexpected signer, or root.json is behind a rotation.`]);
    }
  }
  if (newest && compareVersions(body.version, newest) < 0) {
    found.push(["warning", `serves v${body.version} but v${newest.replace(/^v/, "")} is published: in-app updates don't offer it until this channel is signed for it.`]);
  }
  if (found.length === 0) return { level: "ok", text: `${base}: ${left.toFixed(1)} days left.` };
  const level = found.reduce((worst, [l]) => (RANK[l] > RANK[worst] ? l : worst), "ok");
  return { level, text: `${base}: ${found.map(([, t]) => t).join(" ")}` };
}

async function fetchManifest(repo, channel) {
  const url = `https://github.com/${repo}/releases/download/update-${channel}/manifest.json`;
  const res = await fetch(url, { redirect: "follow" });
  if (res.status === 404) throw new Error("no manifest.json in the release (or no release)");
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.text();
}

// The newest non-draft v<x.y.z> release (pre-releases count: every stable
// version is published as one). Uses GITHUB_TOKEN when set.
async function newestRelease(repo) {
  const headers = { accept: "application/vnd.github+json" };
  if (process.env.GITHUB_TOKEN) headers.authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
  const res = await fetch(`https://api.github.com/repos/${repo}/releases?per_page=100`, { headers });
  if (!res.ok) throw new Error(`releases list: HTTP ${res.status}`);
  const tags = (await res.json()).filter((r) => !r.draft && VERSION.test(r.tag_name)).map((r) => r.tag_name);
  return tags.sort(compareVersions).pop() ?? "";
}

async function main() {
  const opts = args(process.argv.slice(2));
  const warnDays = Number(opts["warn-days"]);
  if (!(warnDays >= 0 && warnDays <= 30)) {
    console.error("--warn-days must be 0..30");
    process.exit(2);
  }
  const files = Object.fromEntries(opts.file.map((f) => [f.slice(0, f.indexOf("=")), f.slice(f.indexOf("=") + 1)]));
  const channels = opts.channels.split(/[\s,]+/).filter(Boolean);
  const repo = process.env.GITHUB_REPOSITORY || "moranmoa/MVS";
  const now = Math.floor(Date.now() / 1000);
  const results = [];
  let root;
  try {
    root = JSON.parse(readFileSync(opts.root, "utf8"));
    if (!Array.isArray(root.keys) || !Number.isInteger(root.threshold)) throw new Error("no keys/threshold");
  } catch (e) {
    results.push({ level: "warning", text: `pinned root ${opts.root}: ${e.message}; signer check skipped` });
    root = undefined;
  }
  let newest = opts.newest === "none" ? "" : opts.newest;
  if (!opts.newest) {
    try {
      newest = await newestRelease(repo);
    } catch (e) {
      results.push({ level: "warning", text: `${e.message}; version check skipped` });
    }
  }
  for (const channel of channels) {
    try {
      const text = files[channel] ? readFileSync(files[channel], "utf8") : await fetchManifest(repo, channel);
      results.push(judge(channel, readManifest(text), now, warnDays, { root, newest }));
    } catch (e) {
      results.push({ level: "error", text: `${channel}: ${e.message}` });
    }
  }
  const gha = process.env.GITHUB_ACTIONS === "true";
  for (const r of results) {
    console.log(gha && r.level !== "ok" ? `::${r.level}::${r.text}` : `${r.level.toUpperCase()} ${r.text}`);
  }
  const rows = results.map((r) => `| ${r.level} | ${r.text.replace(/\|/g, "\\|")} |`).join("\n");
  const report = `### Update manifest check (warn at ${warnDays} days)\n\n| | |\n|---|---|\n${rows}\n`;
  if (gha) {
    writeFileSync("manifest-expiry-report.md", report);
    if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
  }
  process.exit(results.every((r) => r.level === "ok") ? 0 : 1);
}

// Run only as a script, not when the test imports it.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await main();
}
