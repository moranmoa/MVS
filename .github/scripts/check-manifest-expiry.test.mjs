// node --test .github/scripts/check-manifest-expiry.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { judge, readManifest } from "./check-manifest-expiry.mjs";

const DAY = 86400;
const NOW = 1_800_000_000;
const manifest = (body, signatures = [{ keyid: "k", sig: "00" }]) =>
  JSON.stringify({ signed: JSON.stringify(body), signatures });
const body = (channel, expiresIn) => ({
  format: 1, channel, version: "0.6.0", issued_at: NOW - 3 * DAY, expires_at: NOW + expiresIn, artifacts: {},
});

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
