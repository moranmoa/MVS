// Checks each live update channel's signed manifest for expiry, so the owner
// re-signs well before clients refuse it (SL ops rule: every live channel
// always carries a signed, unexpired manifest). Dependency-free, Node >= 18.
//
//   node check-manifest-expiry.mjs [--channels "alpha beta"] [--warn-days 5] [--file <channel>=<path> ...]
//
// For each channel it reads
//   https://github.com/<repo>/releases/download/update-<channel>/manifest.json
// (GITHUB_REPOSITORY, default moranmoa/MVS) or, with --file, a local copy
// (tests, offline). It decodes `signed` (the manifest body as a JSON string,
// core/updater/src/manifest.rs) and reports version, issued_at and
// expires_at. It does NOT verify signatures (that needs the trust root and
// `updater verify`); it only checks that some are present.
//
// Exit status: 0 all channels have more than --warn-days left; 1 at least one
// is within --warn-days (warning), expired, missing, unreadable, unsigned, or
// for the wrong channel (error). A scheduled run that fails notifies the
// owner. Prints one line per channel and, under GitHub Actions, annotations
// and a step summary.
import { appendFileSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const DAY = 86400;

function args(argv) {
  const out = { channels: "alpha beta", "warn-days": "5", file: [] };
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i]?.replace(/^--/, "");
    const value = argv[i + 1];
    if (!argv[i]?.startsWith("--") || value === undefined || !(key in out)) {
      console.error(`usage: check-manifest-expiry.mjs [--channels "alpha beta"] [--warn-days 5] [--file <channel>=<path> ...]`);
      process.exit(2);
    }
    if (key === "file") out.file.push(value);
    else out[key] = value;
  }
  return out;
}

// Decodes a signed manifest; returns the body or throws a short reason.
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
  return body;
}

// One channel's verdict: { level: "ok" | "warning" | "error", text }.
export function judge(channel, body, now, warnDays) {
  if (body.channel !== channel) {
    return { level: "error", text: `${channel}: manifest is for channel "${body.channel}"` };
  }
  const left = (body.expires_at - now) / DAY;
  const when = new Date(body.expires_at * 1000).toISOString().replace(".000", "");
  const base = `${channel}: v${body.version}, issued ${new Date(body.issued_at * 1000).toISOString().slice(0, 10)}, expires ${when}`;
  if (left <= 0) {
    return { level: "error", text: `${base}: EXPIRED ${(-left).toFixed(1)} days ago; clients refuse it. Re-sign now (RELEASING.md).` };
  }
  if (left <= warnDays) {
    return { level: "warning", text: `${base}: ${left.toFixed(1)} days left; re-sign soon (RELEASING.md).` };
  }
  return { level: "ok", text: `${base}: ${left.toFixed(1)} days left.` };
}

async function fetchManifest(repo, channel) {
  const url = `https://github.com/${repo}/releases/download/update-${channel}/manifest.json`;
  const res = await fetch(url, { redirect: "follow" });
  if (res.status === 404) throw new Error("no manifest.json in the release (or no release)");
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.text();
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
  for (const channel of channels) {
    try {
      const text = files[channel] ? readFileSync(files[channel], "utf8") : await fetchManifest(repo, channel);
      results.push(judge(channel, readManifest(text), now, warnDays));
    } catch (e) {
      results.push({ level: "error", text: `${channel}: ${e.message}` });
    }
  }
  const gha = process.env.GITHUB_ACTIONS === "true";
  for (const r of results) {
    console.log(gha && r.level !== "ok" ? `::${r.level}::${r.text}` : `${r.level.toUpperCase()} ${r.text}`);
  }
  if (gha && process.env.GITHUB_STEP_SUMMARY) {
    const rows = results.map((r) => `| ${r.level} | ${r.text.replace(/\|/g, "\\|")} |`).join("\n");
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### Update manifest expiry (warn at ${warnDays} days)\n\n| | |\n|---|---|\n${rows}\n`);
  }
  process.exit(results.every((r) => r.level === "ok") ? 0 : 1);
}

// Run only as a script, not when the test imports it.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await main();
}
