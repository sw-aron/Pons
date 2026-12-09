import assert from "node:assert/strict";
import { test } from "node:test";
import { accessHeaders, checkPairing, normalizeHostUrl, PairingError, parsePairingUrl } from "../src/pairing";

const TOKEN = "pons_" + "ab".repeat(32);

test("parses the desktop's pairing link", () => {
  const p = parsePairingUrl(`pons://pair?url=https%3A%2F%2Fpons.example.com&token=${TOKEN}&name=my%20phone`);
  assert.deepEqual(p, { url: "https://pons.example.com", token: TOKEN, name: "my phone", cfId: null, cfSecret: null });
});

test("keeps a Cloudflare Access service token and makes its headers", () => {
  const p = parsePairingUrl(`pons://pair?url=https%3A%2F%2Fh.example&token=${TOKEN}&cf_id=abc.access&cf_secret=s%2Fx%2By`);
  assert.equal(p.cfId, "abc.access");
  assert.equal(p.cfSecret, "s/x+y");
  assert.deepEqual(accessHeaders(p), { "CF-Access-Client-Id": "abc.access", "CF-Access-Client-Secret": "s/x+y" });
  assert.deepEqual(accessHeaders({ cfId: null, cfSecret: null }), {});
});

test("accepts the forms Expo dev builds and the OS hand over", () => {
  for (const link of [
    `pons:///pair?url=h.example&token=${TOKEN}`,
    `exp+pons://pair?url=h.example&token=${TOKEN}`,
    `exp://192.168.1.2:8081/--/pair?url=h.example&token=${TOKEN}`,
  ]) {
    assert.equal(parsePairingUrl(link).url, "https://h.example", link);
  }
});

test("refuses links that aren't pairing codes, or are incomplete", () => {
  const bad: [string, RegExp][] = [
    ["https://example.com", /isn't a Pons pairing code/],
    [`pons://open?url=h&token=${TOKEN}`, /isn't a Pons pairing code/],
    [`pons://pair?token=${TOKEN}`, /no host address/],
    ["pons://pair?url=h.example", /no token/],
    ["pons://pair?url=h.example&token=pons_short", /64 hex/],
    [`pons://pair?url=h.example&token=${TOKEN}&cf_id=only`, /both the client id and the secret/],
    [`pons://pair?url=%E0%A4%A&token=${TOKEN}`, /damaged/],
  ];
  for (const [link, why] of bad) {
    assert.throws(() => parsePairingUrl(link), (e: unknown) => e instanceof PairingError && why.test(e.message), link);
  }
});

test("normalises typed-in addresses", () => {
  assert.equal(normalizeHostUrl(" pons.example.com/ "), "https://pons.example.com");
  assert.equal(normalizeHostUrl("HTTP://100.64.0.2:7878"), "http://100.64.0.2:7878");
  assert.equal(normalizeHostUrl("https://h.example/base//"), "https://h.example/base");
  assert.throws(() => normalizeHostUrl(""), PairingError);
  assert.throws(() => normalizeHostUrl("https://user:pw@h.example"), /user name or password/);
  assert.throws(() => normalizeHostUrl("https://h.example?x=1"), PairingError);
  assert.throws(() => normalizeHostUrl("ftp://h.example"), PairingError);
});

test("plain http only for tailnet and local addresses", () => {
  for (const ok of [
    "http://100.101.102.103:7878",
    "http://arons-mac.tail1234.ts.net:7878",
    "http://[fd7a:115c:a1e0::1]:7878",
    "http://localhost:7878",
    "http://192.168.1.4:7878",
    "http://mac.local:7878",
  ]) {
    assert.equal(normalizeHostUrl(ok), ok);
  }
  assert.throws(() => normalizeHostUrl("http://pons.example.com"), /tailnet or local/);
  assert.throws(() => normalizeHostUrl("http://8.8.8.8:7878"), /tailnet or local/);
  assert.throws(() => normalizeHostUrl("http://100.128.0.1"), /tailnet or local/);
  assert.equal(normalizeHostUrl("https://pons.example.com"), "https://pons.example.com");
});

test("manual entry is checked the same way", () => {
  const p = checkPairing({ url: "h.example", token: ` ${TOKEN} `, name: "", cfId: "", cfSecret: " " });
  assert.deepEqual(p, { url: "https://h.example", token: TOKEN, name: null, cfId: null, cfSecret: null });
});
