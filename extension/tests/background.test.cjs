const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ROOT = path.join(__dirname, "..");
const TOKEN = "development-fixture-token-123456";

function harness(saved = {}) {
  const state = {
    online: true, local: structuredClone(saved.local || {}), session: structuredClone(saved.session || {}), remote: new Map(), requests: [], cookieReads: 0,
    tab: { url: "https://github.com/private/repos?view=all", incognito: false },
    cookies: [
      { name: "user_session", value: "fixture-session", path: "/" },
      { name: "__Host-user", value: "fixture-user", path: "/" },
    ],
  };
  function storage(name) {
    return {
      async get(key) { return Object.fromEntries((Array.isArray(key) ? key : [key]).map(item => [item, structuredClone(state[name][item]) ])); },
      async set(values) { Object.assign(state[name], structuredClone(values)); },
      async remove(key) { for (const item of Array.isArray(key) ? key : [key]) delete state[name][item]; },
      async setAccessLevel(options) { assert.equal(options.accessLevel, "TRUSTED_CONTEXTS"); if (saved.storageDenied) throw new Error("denied"); },
    };
  }
  const chrome = {
    tabs: { async query() { return [state.tab]; } },
    cookies: { async getAll(filter) { state.cookieReads++; state.cookieFilter = filter; return state.cookies; } },
    storage: { local: storage("local"), session: storage("session") },
    runtime: { id: "abcdefghijklmnopabcdefghijklmnop", getURL(file) { return `chrome-extension://${this.id}/${file}`; },
      onMessage: { addListener(listener) { state.listener = listener; } } },
  };
  const context = vm.createContext({ chrome, URL, AbortSignal, navigator: { userAgent: "Mozilla/5.0 ReifyExtensionFixture" },
    fetch: async (url, options) => {
      state.requests.push({ url, ...options });
      assert.ok(["127.0.0.1", "localhost", "[::1]"].includes(new URL(url).hostname));
      assert.equal(new URL(url).protocol, "http:");
      assert.equal(options.credentials, "omit");
      assert.equal(options.redirect, "error");
      if (!state.online) throw new Error("offline");
      const route = new URL(url).pathname;
      if (route === "/health") return Response.json({ status: "ok", protocol_version: "2026-07-28" });
      if (options.headers.Authorization !== `Bearer ${TOKEN}`) return Response.json({}, { status: 401 });
      if (route === "/sessions") return Response.json({ sessions: [...state.remote.values()] });
      const body = JSON.parse(options.body);
      if (options.method === "DELETE") { state.remote.delete(body.origin); return new Response(null, { status: 204 }); }
      state.payload = body;
      const shared = { origin: body.origin, expires_at: new Date(Date.now() + body.ttl_seconds * 1000).toISOString() };
      state.remote.set(body.origin, shared);
      return Response.json(shared);
    },
  });
  vm.runInContext(fs.readFileSync(path.join(ROOT, "background.js"), "utf8"), context);
  state.send = (message) => vm.runInContext("handle", context)(message);
  state.formatCookies = (cookies) => vm.runInContext("cookieHeader", context)(cookies);
  return state;
}

test("health checks never read cookies and offline is a normal state", async () => {
  const h = harness(); h.online = false;
  const state = await h.send({ type: "STATUS" });
  assert.equal(state.online, false);
  assert.equal(h.cookieReads, 0);
  assert.equal(h.requests.length, 1);
});

test("pairing keeps the token in session storage and sends the specified payload only on a click", async () => {
  const h = harness();
  await h.send({ type: "PAIR", token: TOKEN });
  assert.equal(h.cookieReads, 0);
  assert.equal(h.session.bridgeToken, TOKEN);
  assert.ok(!JSON.stringify(h.local).includes(TOKEN));
  const status = await h.send({ type: "BRIDGE", origin: "https://github.com" });
  assert.equal(status.sessions.length, 1);
  assert.equal(h.cookieReads, 1);
  assert.equal(h.cookieFilter.url, h.tab.url);
  const fixture = JSON.parse(fs.readFileSync(path.join(__dirname, "fixtures/session.json"), "utf8"));
  assert.deepEqual(h.payload, fixture);
  const local = JSON.stringify(h.local);
  assert.ok(!local.includes("fixture-session"));
  assert.ok(!local.includes("fixture-user"));
  assert.deepEqual(Object.keys(h.session), ["bridgeToken"]);
});

test("cookie order retains duplicate names and rejects header injection", () => {
  const h = harness();
  assert.equal(h.formatCookies([
    { name: "sid", value: "root", path: "/" }, { name: "sid", value: "scoped", path: "/private" },
  ]), "sid=scoped; sid=root");
  assert.equal(h.formatCookies([{ name: "quoted", value: '"value"', path: "/" }]), 'quoted="value"');
  assert.throws(() => h.formatCookies([{ name: "sid", value: "bad\r\nInjected: true", path: "/" }]));
  assert.throws(() => h.formatCookies([{ name: "bad;name", value: "x", path: "/" }]));
});

test("sharing expires no later than the first cookie and excludes expired cookies", async () => {
  const h = harness(); await h.send({ type: "PAIR", token: TOKEN });
  h.cookies[0].expirationDate = Date.now() / 1000 + 600;
  h.cookies.push({ name: "expired", value: "never-share", path: "/", expirationDate: 1 });
  await h.send({ type: "BRIDGE", origin: "https://github.com" });
  assert.ok(h.payload.ttl_seconds <= 600 && h.payload.ttl_seconds >= 590);
  assert.ok(!h.payload.headers.cookie.includes("never-share"));
});

test("revocation reaches the backend before clearing local metadata", async () => {
  const h = harness(); await h.send({ type: "PAIR", token: TOKEN });
  await h.send({ type: "BRIDGE", origin: "https://github.com" });
  h.online = false;
  await assert.rejects(h.send({ type: "REVOKE", origin: "https://github.com" }));
  assert.equal(h.local.bridgedOrigins.length, 1);
  h.online = true;
  const status = await h.send({ type: "REVOKE", origin: "https://github.com" });
  assert.equal(status.sessions.length, 0);
  assert.equal(h.remote.size, 0);
  assert.equal(h.local.bridgedOrigins.length, 0);
});

test("restarting the bridge clears stale origin metadata and rejects an old token", async () => {
  const h = harness(); await h.send({ type: "PAIR", token: TOKEN });
  await h.send({ type: "BRIDGE", origin: "https://github.com" });
  h.remote.clear();
  assert.equal((await h.send({ type: "STATUS" })).sessions.length, 0);
  h.session.bridgeToken = "old-token-no-longer-valid";
  assert.equal((await h.send({ type: "STATUS" })).paired, false);
  assert.equal(h.session.bridgeToken, undefined);
});

test("changed tabs, browser pages, incognito, missing tokens, and empty cookies cannot share", async () => {
  const h = harness();
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com" }));
  await h.send({ type: "PAIR", token: TOKEN });
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://other.example" }));
  h.tab = { url: "chrome://extensions" };
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com" }));
  h.tab = { url: "https://github.com", incognito: true };
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com" }));
  assert.equal(h.cookieReads, 0);
  h.tab = { url: "https://github.com" }; h.cookies = [];
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com" }));
  assert.ok(!h.requests.some(request => request.method === "POST"));
});

test("only the extension popup can send session messages", () => {
  const h = harness();
  const callback = () => assert.fail("untrusted sender received a response");
  assert.equal(h.listener({ type: "PAIR", token: TOKEN }, { id: "other", url: "https://evil.test" }, callback), false);
  assert.equal(h.listener({ type: "PAIR", token: TOKEN }, {
    id: "abcdefghijklmnopabcdefghijklmnop", url: "https://evil.test", tab: { id: 1 },
  }, callback), false);
  assert.equal(h.requests.length, 0);
});

test("trusted popup messages receive background status responses", async () => {
  const h = harness();
  const response = new Promise(resolve => {
    assert.equal(h.listener({ type: "STATUS" }, {
      id: "abcdefghijklmnopabcdefghijklmnop",
      url: "chrome-extension://abcdefghijklmnopabcdefghijklmnop/popup.html",
    }, resolve), true);
  });
  const result = await response;
  assert.equal(result.ok, true);
  assert.equal(result.data.endpoint, "http://127.0.0.1:9099");
  assert.equal(result.data.online, true);
});

test("manifest assets exist and Chrome icons have the declared raster dimensions", () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(ROOT, "manifest.json"), "utf8"));
  assert.equal(manifest.manifest_version, 3);
  assert.deepEqual(manifest.permissions, ["cookies", "activeTab", "storage"]);
  const csp = manifest.content_security_policy.extension_pages;
  assert.ok(csp.includes("script-src 'self'"));
  assert.ok(csp.includes("object-src 'none'"));
  assert.equal(csp.split("connect-src ")[1], "http:");
  assert.ok(manifest.host_permissions.includes("http://[::1]/*"));
  for (const [size, file] of Object.entries(manifest.icons)) {
    const png = fs.readFileSync(path.join(ROOT, file));
    assert.equal(png.readUInt32BE(16), Number(size));
    assert.equal(png.readUInt32BE(20), Number(size));
  }
  for (const file of [manifest.background.service_worker, manifest.action.default_popup, "popup.js", "popup.css", "icons/emblem.svg"]) {
    assert.ok(fs.existsSync(path.join(ROOT, file)));
  }
});

test("custom ports and loopback names work without exposing tokens in status", async () => {
  for (const endpoint of ["http://127.0.0.1:4567", "http://localhost:9123/", "http://localhost"]) {
    const h = harness();
    const status = await h.send({ type: "PAIR", token: TOKEN, endpoint });
    assert.equal(status.endpoint, new URL(endpoint).origin);
    assert.equal(status.paired, true);
    assert.equal(h.local.bridgeEndpoint, new URL(endpoint).origin);
    assert.ok(h.requests.every(request => new URL(request.url).origin === status.endpoint));
    assert.ok(!JSON.stringify(status).includes(TOKEN));
  }
});

test("IPv6 loopback endpoints retain their literal host and custom port", async () => {
  const h = harness();
  const state = await h.send({ type: "PAIR", token: TOKEN, endpoint: "http://[::1]:5678" });
  assert.equal(state.endpoint, "http://[::1]:5678");
  assert.equal(new URL(h.requests[0].url).hostname, "[::1]");
  assert.ok(h.requests.every(request => new URL(request.url).origin === state.endpoint));
  assert.ok(!JSON.stringify(state).includes(TOKEN));
});

test("invalid endpoints and tokens fail before sending any credentials", async () => {
  for (const endpoint of ["https://127.0.0.1:9099", "http://example.com:9099", "http://127.0.0.2", "http://localhost.evil.test", "http://127.1", "http://2130706433", "http://0x7f000001", "http://[::ffff:127.0.0.1]", "http://secret@127.0.0.1:9099", "http://127.0.0.1:9099/path", "http://127.0.0.1:9099/?secret=1", "http://localhost#secret", "http://localhost:0", "http://localhost:65536", "http://localhost:9099\n"]) {
    const h = harness();
    await assert.rejects(h.send({ type: "PAIR", token: TOKEN, endpoint }));
    assert.equal(h.requests.length, 0, endpoint);
  }
  for (const token of ["short", "x".repeat(257), "bad\r\nInjected: true"]) {
    const h = harness();
    await assert.rejects(h.send({ type: "PAIR", token }));
    assert.equal(h.requests.length, 0);
  }
});

test("persistent pairing survives a browser restart and can return to session-only storage", async () => {
  const first = harness();
  await first.send({ type: "PAIR", token: TOKEN, endpoint: "http://localhost:9123", rememberToken: true });
  assert.equal(first.local.bridgeToken, TOKEN);
  assert.equal(first.session.bridgeToken, undefined);
  const restarted = harness({ local: first.local });
  assert.equal((await restarted.send({ type: "STATUS" })).paired, true);
  await restarted.send({ type: "PAIR", token: "", rememberToken: false });
  assert.equal(restarted.local.bridgeToken, undefined);
  assert.equal(restarted.session.bridgeToken, TOKEN);
  restarted.session = {};
  assert.equal((await restarted.send({ type: "STATUS" })).paired, false);
});

test("cookie-less CSRF and custom auth are shared on click and never persisted by default", async () => {
  const h = harness(); h.cookies = [];
  await h.send({ type: "PAIR", token: TOKEN });
  await h.send({ type: "BRIDGE", origin: "https://github.com", headers: JSON.stringify({ "X-CSRF-Token": "csrf-fixture", "X-API-Key": "api-fixture", Authorization: "Bearer fixture" }), allowedOrigins: "https://api.github.com" });
  assert.equal(h.payload.headers["x-csrf-token"], "csrf-fixture");
  assert.equal(h.payload.headers["x-api-key"], "api-fixture");
  assert.equal(h.payload.headers.authorization, "Bearer fixture");
  assert.equal(h.payload.headers.cookie, undefined);
  assert.deepEqual(h.payload.allowed_origins, ["https://api.github.com"]);
  assert.ok(!JSON.stringify(h.local).includes("fixture"));
  assert.equal(h.session.authBundles, undefined);
});

test("saved auth bundles are origin scoped and require opt-in for persistence", async () => {
  const h = harness(); h.cookies = [];
  await h.send({ type: "PAIR", token: TOKEN });
  await h.send({ type: "BRIDGE", origin: "https://github.com", headers: '{"x-xsrf-token":"session-csrf"}', headerStorage: "session" });
  assert.equal(h.session.authBundles["https://github.com"].headers["x-xsrf-token"], "session-csrf");
  assert.ok(!JSON.stringify(h.local).includes("session-csrf"));
  await h.send({ type: "BRIDGE", origin: "https://github.com" });
  assert.equal(h.payload.headers["x-xsrf-token"], "session-csrf");
  h.tab.url = "https://api.github.com";
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://api.github.com" }));
  h.tab.url = "https://github.com";
  await h.send({ type: "FORGET_HEADERS", origin: "https://github.com" });
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com" }));
  await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com", headers: '{"x-api-key":"local-api"}', headerStorage: "local" }));
  await h.send({ type: "PAIR", token: TOKEN, rememberToken: true });
  await h.send({ type: "BRIDGE", origin: "https://github.com", headers: '{"x-api-key":"local-api"}', headerStorage: "local" });
  const restarted = harness({ local: h.local }); restarted.cookies = [];
  await restarted.send({ type: "BRIDGE", origin: "https://github.com" });
  assert.equal(restarted.payload.headers["x-api-key"], "local-api");
  await restarted.send({ type: "REVOKE", origin: "https://github.com" });
  assert.equal(restarted.local.authBundles, undefined);
});

test("pairing another endpoint or identity clears saved bundles", async () => {
  const h = harness();
  await h.send({ type: "PAIR", token: TOKEN });
  await h.send({ type: "BRIDGE", origin: "https://github.com", headers: '{"x-api-key":"old-tenant"}', headerStorage: "session" });
  await assert.rejects(h.send({ type: "PAIR", token: "", endpoint: "http://localhost:9123" }));
  await h.send({ type: "PAIR", token: TOKEN, endpoint: "http://localhost:9123" });
  assert.equal(h.session.authBundles, undefined);
  assert.equal(h.local.authBundles, undefined);
});

test("header and origin admission rejects injections, duplicates, reserved headers and excessive bundles", async () => {
  for (const headers of ['{"x-api-key":"value\\r\\nInjected: yes"}', '{"x-api-key":"x","X-API-Key":"y"}', '{"cookie":"secret=1"}', '{"host":"evil.test"}', '{"x-reify-tenant":"b"}', '{"content-type":"application/json"}', '{"connection":"close"}', '{"x-api-key":1}', "[]", "null", JSON.stringify(Object.fromEntries(Array.from({ length: 129 }, (_, i) => [`x-${i}`, "v"]))), JSON.stringify({ "x-api-key": "x".repeat(65536) })]) {
    const h = harness(); await h.send({ type: "PAIR", token: TOKEN });
    await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com", headers }));
    assert.ok(!h.requests.some(request => request.method === "POST"));
  }
  for (const allowedOrigins of ["https://api.github.com/path", "https://user:secret@api.github.com", "javascript:evil", Array(33).fill("https://api.github.com")]) {
    const h = harness(); await h.send({ type: "PAIR", token: TOKEN });
    await assert.rejects(h.send({ type: "BRIDGE", origin: "https://github.com", allowedOrigins }));
    assert.ok(!h.requests.some(request => request.method === "POST"));
  }
});

test("rejected persistent tokens and storage protection failures fail closed", async () => {
  const h = harness({ local: { rememberToken: true, bridgeToken: "old-token-no-longer-valid", authBundles: { "https://github.com": { headers: { "x-api-key": "old-api" } } } } });
  assert.equal((await h.send({ type: "STATUS" })).paired, false);
  assert.equal(h.local.bridgeToken, undefined);
  assert.equal(h.local.authBundles, undefined);
  const denied = harness({ storageDenied: true });
  await assert.rejects(denied.send({ type: "PAIR", token: TOKEN, rememberToken: true }));
  assert.equal(denied.requests.length, 0);
  assert.equal(denied.local.bridgeToken, undefined);
});

test("partitioned cookies are excluded and concurrent pairing cannot race sharing", async () => {
  const h = harness();
  h.cookies.push({ name: "partitioned", value: "never-share", path: "/", partitionKey: { topLevelSite: "https://other.test" } });
  await Promise.all([h.send({ type: "PAIR", token: TOKEN }), h.send({ type: "BRIDGE", origin: "https://github.com" })]);
  assert.ok(!h.payload.headers.cookie.includes("never-share"));
});
