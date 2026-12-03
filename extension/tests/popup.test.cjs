const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ROOT = path.join(__dirname, "..");

class Element {
  constructor() {
    this.children = []; this.listeners = {}; this.attributes = {}; this.value = "";
    this.checked = false;
    this.classList = { toggle() {} };
  }
  append(...children) { this.children.push(...children); }
  replaceChildren() { this.children = []; }
  setAttribute(name, value) { this.attributes[name] = value; }
  addEventListener(name, listener) { this.listeners[name] = listener; }
}
async function harness(state) {
  const html = fs.readFileSync(path.join(ROOT, "popup.html"), "utf8");
  const elements = new Map([...html.matchAll(/id="([^"]+)"/g)].map(([, id]) => [id, new Element()]));
  const sent = [];
  let interval;
  const context = vm.createContext({ URL, setInterval(callback, milliseconds) { interval = { callback, milliseconds }; }, document: {
    getElementById(id) { assert.ok(elements.has(id), `Missing popup element ${id}`); return elements.get(id); },
    createElement() { return new Element(); },
  }, chrome: { runtime: { async sendMessage(message) { sent.push(message); return { ok: true, data: state }; } } } });
  vm.runInContext(fs.readFileSync(path.join(ROOT, "popup.js"), "utf8"), context);
  await vm.runInContext("refresh()", context);
  return { elements, sent, interval };
}
function state(overrides = {}) {
  return { online: false, paired: false, tab: { origin: "https://app.example.com", domain: "app.example.com" },
    sessions: [], endpoint: "http://localhost:9123", hasHeaders: false, headerStorage: "none", rememberToken: false, ...overrides };
}

test("offline popup shows the configured bridge address and permits reconnecting", async () => {
  const { elements } = await harness(state());
  assert.equal(elements.get("status-label").textContent, "Bridge offline (localhost:9123)");
  assert.equal(elements.get("connect").disabled, false);
  assert.equal(elements.get("bridge-tab").disabled, true);
  assert.equal(elements.get("connection").open, true);
});

test("popup renders IPv6 health status without rewriting the configured endpoint", async () => {
  const { elements } = await harness(state({ endpoint: "http://[::1]:5678", online: true }));
  assert.equal(elements.get("status-label").textContent, "Bridge online ([::1]:5678)");
  assert.equal(elements.get("bridge-host").value, "[::1]");
  assert.equal(elements.get("bridge-port").value, "5678");
});

test("popup displays explicitly authorized API origins alongside the shared session", async () => {
  const session = { origin: "https://app.example.com", allowed_origins: ["https://api.example.com:8443"], expires_at: new Date(Date.now() + 60_000).toISOString() };
  const { elements } = await harness(state({ online: true, paired: true, sessions: [session] }));
  assert.equal(elements.get("status-label").textContent, "Bridge online (localhost:9123)");
  const [row] = elements.get("session-list").children;
  const [origin, expiry] = row.children[0].children;
  assert.ok(origin.title.includes("https://api.example.com:8443"));
  assert.ok(expiry.textContent.includes("Also shared with api.example.com:8443"));
});

test("popup pairing selects session storage and clears the token input", async () => {
  const { elements, sent } = await harness(state({ online: true, paired: true, rememberToken: true }));
  elements.get("token").value = "development-popup-fixture-token";
  elements.get("remember-token").checked = false;
  elements.get("pair-form").listeners.submit({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(sent.find(message => message.type === "PAIR").token, "development-popup-fixture-token");
  assert.equal(sent.find(message => message.type === "PAIR").rememberToken, false);
  assert.equal(sent.find(message => message.type === "PAIR").endpoint, "http://localhost:9123");
  assert.equal(elements.get("token").value, "");
  assert.equal(elements.get("connection").open, false);
});

test("popup pairing sends the custom host, port, and persistent-token choice", async () => {
  const { elements, sent } = await harness(state());
  elements.get("bridge-host").value = "::1";
  elements.get("bridge-port").value = "4567";
  elements.get("remember-token").checked = true;
  elements.get("token").value = "development-popup-fixture-token";
  elements.get("pair-form").listeners.submit({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.deepEqual(JSON.parse(JSON.stringify(sent.find(message => message.type === "PAIR"))), {
    type: "PAIR", token: "development-popup-fixture-token", endpoint: "http://[::1]:4567", rememberToken: true,
  });
});

test("popup sends optional auth headers and revokes a session through background messages", async () => {
  const session = { origin: "https://app.example.com", expires_at: new Date(Date.now() + 60_000).toISOString() };
  const { elements, sent } = await harness(state({ online: true, paired: true, sessions: [session] }));
  elements.get("authorization").value = "Bearer target-secret";
  elements.get("csrf-token").value = "csrf-secret";
  elements.get("bridge-tab").listeners.click();
  await new Promise(setImmediate);
  const bridge = sent.find(message => message.type === "BRIDGE");
  assert.equal(bridge.origin, session.origin);
  assert.equal(bridge.headerStorage, "session");
  assert.deepEqual(JSON.parse(bridge.headers), { Authorization: "Bearer target-secret", "X-CSRF-Token": "csrf-secret" });
  assert.equal(elements.get("authorization").value, "");
  assert.equal(elements.get("csrf-token").value, "");

  const [row] = elements.get("session-list").children;
  row.children[1].listeners.click();
  await new Promise(setImmediate);
  assert.ok(sent.some(message => message.type === "REVOKE" && message.origin === session.origin));
});

test("popup polls status and contains no inline scripts or styles", async () => {
  const { interval } = await harness(state());
  const html = fs.readFileSync(path.join(ROOT, "popup.html"), "utf8");
  const css = fs.readFileSync(path.join(ROOT, "popup.css"), "utf8");
  assert.equal(interval.milliseconds, 10000);
  assert.match(html, /<script src="popup\.js" defer><\/script>/);
  assert.match(html, /<link rel="stylesheet" href="popup\.css">/);
  assert.doesNotMatch(html, /<script\b(?![^>]*\bsrc=)[^>]*>[\s\S]*?<\/script>/i);
  assert.doesNotMatch(html, /<style\b|\sstyle\s*=/i);
  assert.match(css, /width:\s*min\(376px,\s*100%\)/);
});

test("popup clears a recovered status error on the next live poll", async () => {
  const response = state({ message: "Bridge is unavailable." });
  const { elements, interval } = await harness(response);
  assert.equal(elements.get("feedback").textContent, "Bridge is unavailable.");
  response.message = "";
  await interval.callback();
  assert.equal(elements.get("feedback").textContent, "");
});
