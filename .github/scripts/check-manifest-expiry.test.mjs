// node --test .github/scripts/check-manifest-expiry.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { compareVersions, judge, readManifest } from "./check-manifest-expiry.mjs";

const DAY = 86400;
const NOW = 1_800_000_000;
const KEY = "aa".repeat(32);
const OTHER = "bb".repeat(32);
const manifest = (body, signatures = [{ key: KEY, sig: "00" }]) =>
  JSON.stringify({ signed: JSON.stringify(body), signatures });
const body = (channel, expiresIn, version = "0.6.0") => ({
  format: 1, channel, version, issued_at: NOW - 3 * DAY, expires_at: NOW + expiresIn, artifacts: {},
});
const root = { keys: [KEY.toUpperCase()], threshold: 1 };

test("plenty of time left is ok", () => {
  assert.equal(judge("beta", readManifest(manifest(body("beta", 9 * DAY))), NOW, 5).level, "ok");
});

test("within the warning window warns", () => {
  const r = judge("alpha", readManifest(manifest(body("alpha", 4 * DAY))), NOW, 5);
  assert.equal(r.level, "warning");
  assert.match(r.text, /4\.0 days left/);
});

test("expired is an error", () => {
  const r = judge("alpha", readManifest(manifest(body("alpha", -2 * DAY))), NOW, 5);
  assert.equal(r.level, "error");
  assert.match(r.text, /EXPIRED 2\.0 days ago/);
});

test("a manifest for another channel is an error", () => {
  assert.equal(judge("alpha", readManifest(manifest(body("beta", 9 * DAY))), NOW, 5).level, "error");
});

test("unsigned or malformed manifests are rejected", () => {
  assert.throws(() => readManifest(manifest(body("beta", 9 * DAY), [])), /no signatures/);
  assert.throws(() => readManifest("{"), /not JSON/);
  assert.throws(() => readManifest(JSON.stringify({ signed: "x", signatures: [{}] })), /not a JSON body/);
  const { expires_at, ...noExpiry } = body("beta", 9 * DAY);
  assert.throws(() => readManifest(manifest(noExpiry)), /no expires_at/);
});

test("signer check: pinned root key passes, any other key warns", () => {
  assert.equal(judge("beta", readManifest(manifest(body("beta", 9 * DAY))), NOW, 5, { root }).level, "ok");
  const r = judge("beta", readManifest(manifest(body("beta", 9 * DAY), [{ key: OTHER, sig: "00" }])), NOW, 5, { root });
  assert.equal(r.level, "warning");
  assert.match(r.text, /signed by 0 of the pinned root's keys \(threshold 1\)/);
});

test("version lag warns; same or newer is fine", () => {
  const m = readManifest(manifest(body("alpha", 9 * DAY, "0.4.5")));
  const r = judge("alpha", m, NOW, 5, { newest: "v0.6.0" });
  assert.equal(r.level, "warning");
  assert.match(r.text, /serves v0\.4\.5 but v0\.6\.0 is published/);
  assert.equal(judge("alpha", m, NOW, 5, { newest: "0.4.5" }).level, "ok");
});

test("expired plus lag reports both, worst level wins", () => {
  const r = judge("beta", readManifest(manifest(body("beta", -DAY, "0.4.5"))), NOW, 5, { newest: "0.6.0" });
  assert.equal(r.level, "error");
  assert.match(r.text, /EXPIRED.*serves v0\.4\.5/);
});

test("compareVersions orders numerically", () => {
  assert.ok(compareVersions("0.10.0", "0.9.9") > 0);
  assert.equal(compareVersions("v1.2.3", "1.2.3"), 0);
  assert.ok(Number.isNaN(compareVersions("update-alpha", "0.1.0")));
});
