const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const ROOT = path.join(__dirname, "..");

class Element {
  constructor() {
    this.children = []; this.listeners = {}; this.attributes = {}; this.value = "";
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
  const context = vm.createContext({ URL, setInterval() {}, document: {
    getElementById(id) { assert.ok(elements.has(id), `Missing popup element ${id}`); return elements.get(id); },
    createElement() { return new Element(); },
  }, chrome: { runtime: { async sendMessage(message) { sent.push(message); return { ok: true, data: state }; } } } });
  vm.runInContext(fs.readFileSync(path.join(ROOT, "popup.js"), "utf8"), context);
  await vm.runInContext("refresh()", context);
  return { elements, sent };
}
function state(overrides = {}) {
  return { online: false, paired: false, tab: { origin: "https://app.example.com", domain: "app.example.com" },
    sessions: [], endpoint: "http://localhost:9123", ...overrides };
}

test("offline popup shows the configured bridge address and permits reconnecting", async () => {
  const { elements } = await harness(state());
  assert.equal(elements.get("status-label").textContent, "Bridge offline (localhost:9123)");
  assert.equal(elements.get("connect").disabled, false);
  assert.equal(elements.get("bridge-tab").disabled, true);
  assert.equal(elements.get("connection").open, true);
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
  elements.get("pair-form").listeners.submit({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(sent.find(message => message.type === "PAIR").token, "development-popup-fixture-token");
  assert.equal(sent.find(message => message.type === "PAIR").rememberToken, false);
  assert.equal(elements.get("token").value, "");
  assert.equal(elements.get("connection").open, false);
});
