/* Cookies travel directly to loopback. Other credentials persist only by opt-in. */
const DEFAULT_BRIDGE = "http://127.0.0.1:9099";
const PROTOCOL = "2026-07-28";

class BridgeError extends Error {
  constructor(message, status = 0) { super(message); this.status = status; }
}

function bridgeEndpoint(value = DEFAULT_BRIDGE) {
  if (typeof value !== "string" || !/^http:\/\/(127\.0\.0\.1|localhost|\[::1\])(?::([0-9]{1,5}))?\/?$/i.test(value)) {
    throw new BridgeError("Use an HTTP loopback endpoint at 127.0.0.1, localhost, or [::1].");
  }
  let url;
  try { url = new URL(value); } catch { throw new BridgeError("Enter a valid bridge port (1-65535)."); }
  if (url.port === "0") throw new BridgeError("Enter a valid bridge port (1-65535).");
  // Chromium's CSP host grammar cannot allow an IPv6 literal. Do not silently
  // send the bridge token to a different listener by rewriting its hostname.
  if (url.hostname === "[::1]") throw new BridgeError("Chrome cannot allow an IPv6 literal in this extension's connection policy. Use http://localhost:<port> for an IPv6 loopback bridge.");
  return url.origin;
}

function browserOrigin(value) {
  try {
    const url = new URL(value);
    if (["http:", "https:"].includes(url.protocol) && !url.username && !url.password &&
        url.pathname === "/" && !url.search && !url.hash) return url.origin;
  } catch { /* Report one validation error without echoing input. */ }
  throw new BridgeError("Enter complete HTTP(S) origins without paths or credentials.");
}

function headerBundle(value) {
  if (typeof value === "string" && value.length > 65536) throw new BridgeError("Use at most 128 headers and 64 KiB of header data.");
  let headers;
  try { headers = typeof value === "string" ? JSON.parse(value) : value; }
  catch { throw new BridgeError("Enter headers as a JSON object with string values."); }
  if (!headers || typeof headers !== "object" || Array.isArray(headers)) throw new BridgeError("Enter headers as a JSON object with string values.");
  const entries = Object.entries(headers);
  if (entries.length > 128) throw new BridgeError("Use at most 128 headers and 64 KiB of header data.");
  const normalized = Object.create(null);
  let bytes = 0;
  for (const [key, value] of entries) {
    const name = key.toLowerCase();
    bytes += key.length + (typeof value === "string" ? value.length : 0);
    if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(key) || typeof value !== "string" ||
        !/^[\t\x20-\x7E]+$/.test(value) || !value.trim() || Object.hasOwn(normalized, name) ||
        ["cookie", "user-agent", "host", "content-length", "transfer-encoding", "connection", "upgrade", "te", "trailer",
          "keep-alive", "content-type", "content-encoding", "x-reify-tenant", "reify-mount"].includes(name) ||
        name.startsWith("proxy-") || name.startsWith("sec-")) {
      throw new BridgeError("Use valid auth or CSRF headers. Cookie, browser, and transport headers are managed automatically.");
    }
    normalized[name] = value;
  }
  if (bytes > 65536) throw new BridgeError("Use at most 128 headers and 64 KiB of header data.");
  return normalized;
}

function originScope(value = []) {
  const origins = typeof value === "string" ? value.split(/\r?\n/).map(item => item.trim()).filter(Boolean) : value;
  if (!Array.isArray(origins) || origins.length > 32) throw new BridgeError("Use at most 32 additional origins, one per line.");
  return [...new Set(origins.map(browserOrigin))].sort();
}

async function configuration() {
  const [local, session] = await Promise.all([
    chrome.storage.local.get(["bridgeEndpoint", "rememberToken", "bridgeToken"]), chrome.storage.session.get("bridgeToken"),
  ]);
  const token = local.rememberToken === true ? local.bridgeToken : session.bridgeToken;
  return {
    endpoint: bridgeEndpoint(local.bridgeEndpoint), rememberToken: local.rememberToken === true,
    token: typeof token === "string" && /^[A-Za-z0-9._~-]{16,256}$/.test(token) ? token : undefined,
  };
}

async function savedBundle(origin) {
  const [local, session] = await Promise.all([
    chrome.storage.local.get("authBundles"), chrome.storage.session.get("authBundles"),
  ]);
  const bundle = local.authBundles?.[origin] || session.authBundles?.[origin];
  return bundle ? { headers: headerBundle(bundle.headers), allowed_origins: originScope(bundle.allowed_origins),
    storage: local.authBundles?.[origin] ? "local" : "session" } : { headers: {}, allowed_origins: [], storage: "none" };
}

async function saveBundle(origin, bundle, storage) {
  for (const area of ["local", "session"]) {
    const { authBundles = {} } = await chrome.storage[area].get("authBundles");
    delete authBundles[origin];
    if (storage === area) authBundles[origin] = bundle;
    if (Object.keys(authBundles).length) await chrome.storage[area].set({ authBundles });
    else await chrome.storage[area].remove("authBundles");
  }
}

async function request(endpoint, path, { token, method = "GET", body } = {}) {
  let response;
  try {
    response = await fetch(`${endpoint}${path}`, {
      method,
      headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body ? { "Content-Type": "application/json" } : {}),
      },
      ...(body ? { body: JSON.stringify(body) } : {}),
      credentials: "omit", cache: "no-store", redirect: "error",
      signal: AbortSignal.timeout(3000),
    });
  } catch {
    throw new BridgeError("Cannot reach the local bridge. Run 'reify bridge' and try again.");
  }
  if (response.status === 401) throw new BridgeError("Bridge token was rejected. Connect with the token used by 'reify bridge'.", 401);
  if (!response.ok) throw new BridgeError("The bridge could not complete this request. Check that Reify is up to date.", response.status);
  return response.status === 204 ? null : response.json();
}

async function currentTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  try {
    const url = new URL(tab?.url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || tab.incognito) return null;
    return { url: url.href, origin: url.origin, domain: url.host };
  } catch { return null; }
}

async function saveSessions(sessions) {
  const live = sessions.filter(session => {
    try {
      const url = new URL(session.origin);
      return ["http:", "https:"].includes(url.protocol) && url.origin === session.origin &&
        Number.isFinite(Date.parse(session.expires_at)) && Date.parse(session.expires_at) > Date.now();
    } catch { return false; }
  }).map(({ origin, expires_at, allowed_origins = [] }) => ({ origin, expires_at,
    ...(allowed_origins.length ? { allowed_origins: originScope(allowed_origins) } : {}) }));
  await chrome.storage.local.set({ bridgedOrigins: live });
  return live;
}

async function status() {
  const [tab, saved, config] = await Promise.all([
    currentTab(), chrome.storage.local.get("bridgedOrigins"), configuration(),
  ]);
  const bundle = await savedBundle(tab?.origin);
  let sessions = await saveSessions(saved.bridgedOrigins || []);
  let online = false;
  let paired = false;
  let message = "";
  try {
    const health = await request(config.endpoint, "/health");
    online = health.status === "ok" && health.protocol_version === PROTOCOL;
    if (!online) message = "Update Reify to use this extension's bridge protocol.";
  } catch { /* Offline is a normal popup state. */ }
  if (online && config.token) {
    try {
      const remote = await request(config.endpoint, "/sessions", { token: config.token });
      sessions = await saveSessions(remote.sessions);
      paired = true;
    } catch (error) {
      message = error.message;
      if (error.status === 401) {
        await chrome.storage.session.remove(["bridgeToken", "authBundles"]);
        await chrome.storage.local.remove(["bridgeToken", "authBundles"]);
      }
    }
  }
  return { online, paired, tab, sessions, message, endpoint: config.endpoint, rememberToken: config.rememberToken,
    hasHeaders: Object.keys(bundle.headers).length > 0, headerStorage: bundle.storage, allowedOrigins: bundle.allowed_origins };
}

function cookieHeader(cookies) {
  const token = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const octets = /^[\x21\x23-\x2B\x2D-\x3A\x3C-\x5B\x5D-\x7E]*$/;
  return [...cookies].sort((a, b) => b.path.length - a.path.length).map(cookie => {
    const value = cookie.value.startsWith('"') && cookie.value.endsWith('"')
      ? cookie.value.slice(1, -1) : cookie.value;
    if (!token.test(cookie.name) || !octets.test(value)) throw new BridgeError("This site uses a cookie format the bridge cannot share.");
    return `${cookie.name}=${cookie.value}`;
  }).join("; ");
}

async function dispatch(message) {
  if (!await storageReady) throw new BridgeError("Trusted extension storage is unavailable. Reopen Chrome and try again.");
  if (message.type === "STATUS") return status();
  const config = await configuration();
  if (message.type === "PAIR") {
    const endpoint = bridgeEndpoint(message.endpoint ?? config.endpoint);
    const token = (typeof message.token === "string" ? message.token.trim() : "") || (endpoint === config.endpoint ? config.token : "");
    if (typeof token !== "string" || !/^[A-Za-z0-9._~-]{16,256}$/.test(token)) throw new BridgeError("Enter a bridge token with 16-256 safe ASCII characters.");
    const remote = await request(endpoint, "/sessions", { token });
    if (endpoint !== config.endpoint || token !== config.token) {
      await chrome.storage.local.remove("authBundles");
      await chrome.storage.session.remove("authBundles");
    }
    await chrome.storage.local.remove("bridgeToken");
    await chrome.storage.session.remove("bridgeToken");
    const rememberToken = message.rememberToken === undefined ? config.rememberToken : message.rememberToken === true;
    await chrome.storage.local.set({ bridgeEndpoint: endpoint, rememberToken });
    await chrome.storage[rememberToken ? "local" : "session"].set({ bridgeToken: token });
    await saveSessions(remote.sessions);
    return status();
  }
  const token = config.token;
  if (!token) throw new BridgeError("Connect your local bridge first.");
  if (message.type === "FORGET_HEADERS") {
    const origin = browserOrigin(message.origin);
    await saveBundle(origin, {}, "none");
    return status();
  }
  if (message.type === "BRIDGE") {
    const tab = await currentTab();
    if (!tab || tab.origin !== message.origin) throw new BridgeError("The active tab changed. Refresh this popup before sharing.");
    const stored = await savedBundle(tab.origin);
    const headers = message.headers?.trim() ? headerBundle(message.headers) : stored.headers;
    const allowed_origins = originScope(message.allowedOrigins ?? stored.allowed_origins);
    const storage = message.headerStorage ?? stored.storage;
    if (!["none", "session", "local"].includes(storage)) throw new BridgeError("Choose a valid header storage option.");
    if (storage === "local" && !config.rememberToken) throw new BridgeError("Remember the bridge token on this device before saving headers there.");
    const cookies = (await chrome.cookies.getAll({ url: tab.url }))
      .filter(cookie => !cookie.partitionKey && (cookie.expirationDate === undefined || cookie.expirationDate > Date.now() / 1000));
    if (!cookies.length && !Object.keys(headers).length) throw new BridgeError("Sign in or configure auth headers before sharing this tab.");
    const ttl = Math.max(1, Math.min(3600, ...cookies.filter(cookie => cookie.expirationDate !== undefined)
      .map(cookie => Math.floor(cookie.expirationDate - Date.now() / 1000))));
    const session = await request(config.endpoint, "/session", { token, method: "POST", body: {
      origin: tab.origin, headers: { ...headers, ...(cookies.length ? { cookie: cookieHeader(cookies) } : {}), "user-agent": navigator.userAgent },
      ttl_seconds: ttl, ...(allowed_origins.length ? { allowed_origins } : {}),
    } });
    await saveBundle(tab.origin, { headers, allowed_origins }, storage);
    const { bridgedOrigins = [] } = await chrome.storage.local.get("bridgedOrigins");
    await saveSessions([...bridgedOrigins.filter(item => item.origin !== tab.origin), session]);
    return status();
  }
  if (message.type === "REVOKE") {
    const origin = browserOrigin(message.origin);
    await request(config.endpoint, "/session", { token, method: "DELETE", body: { origin } });
    await saveBundle(origin, {}, "none");
    const { bridgedOrigins = [] } = await chrome.storage.local.get("bridgedOrigins");
    await saveSessions(bridgedOrigins.filter(item => item.origin !== origin));
    return status();
  }
  throw new BridgeError("Unknown extension request.");
}

const storageReady = Promise.all(["local", "session"].map(area =>
  chrome.storage[area].setAccessLevel({ accessLevel: "TRUSTED_CONTEXTS" }))).then(() => true, () => false);
// Pairing, status reconciliation and sharing must not race across identities.
let pending = Promise.resolve();
function handle(message) {
  const result = pending.then(() => dispatch(message));
  pending = result.catch(() => {});
  return result;
}
chrome.runtime.onMessage.addListener((message, sender, respond) => {
  if (sender.id !== chrome.runtime.id || sender.tab || sender.url !== chrome.runtime.getURL("popup.html")) return false;
  handle(message).then(data => respond({ ok: true, data }), error => respond({
    ok: false, error: error instanceof BridgeError ? error.message : "Could not share this session. Reopen the popup and try again.",
  }));
  return true;
});
