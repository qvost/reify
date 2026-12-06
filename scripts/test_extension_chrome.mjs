import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { createConnection } from "node:net";
import { createServer } from "node:http";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

if (process.env.REIFY_CHROME_EXTENSION_E2E !== "1") {
  console.log("Skipped. Set REIFY_CHROME_EXTENSION_E2E=1 to run the real Chrome extension test.");
  process.exit(0);
}

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const extensionPath = path.join(root, "extension");
const chromePath = process.env.CHROME_BIN || "chromium";
const reifyPath = process.env.REIFY_BIN || path.join(root, "target/debug/reify");
const token = `extension-e2e-${randomBytes(18).toString("hex")}`;
const profile = await mkdtemp(path.join(tmpdir(), "reify-extension-e2e-"));
const artifactDir = process.env.REIFY_EXTENSION_ARTIFACT_DIR || path.join(root, "target/extension-e2e");
const headed = process.env.REIFY_CHROME_EXTENSION_HEADED === "1";
let chrome;
let bridge;
let httpServer;
let chromeOutput = "";
let bridgeOutput = "";

class DevTools {
  #socket;
  #buffer = Buffer.alloc(0);
  #nextId = 1;
  #pending = new Map();
  exceptions = 0;
  consoleErrors = 0;

  constructor(socket) {
    this.#socket = socket;
    socket.on("data", chunk => this.#read(chunk));
    socket.on("error", error => {
      for (const pending of this.#pending.values()) pending.reject(error);
      this.#pending.clear();
    });
  }

  static async connect(address) {
    const endpoint = new URL(address);
    const socket = createConnection(Number(endpoint.port), endpoint.hostname);
    await new Promise((resolve, reject) => {
      socket.once("connect", resolve);
      socket.once("error", reject);
    });
    const key = randomBytes(16).toString("base64");
    socket.write(
      `GET ${endpoint.pathname}${endpoint.search} HTTP/1.1\r\n` +
      `Host: ${endpoint.host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n` +
      `Sec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`,
    );
    let handshake = Buffer.alloc(0);
    const client = await new Promise((resolve, reject) => {
      const onData = chunk => {
        handshake = Buffer.concat([handshake, chunk]);
        const end = handshake.indexOf("\r\n\r\n");
        if (end < 0) return;
        socket.off("data", onData);
        const header = handshake.subarray(0, end).toString("latin1");
        if (!header.startsWith("HTTP/1.1 101 ")) {
          reject(new Error(`Chrome DevTools websocket rejected the handshake: ${header.split("\r\n", 1)[0]}`));
          return;
        }
        const client = new DevTools(socket);
        const remainder = handshake.subarray(end + 4);
        if (remainder.length) client.#read(remainder);
        resolve(client);
      };
      socket.on("data", onData);
      socket.once("error", reject);
    });
    return client;
  }

  #frame(opcode, payload) {
    const mask = randomBytes(4);
    let header;
    if (payload.length < 126) {
      header = Buffer.from([0x80 | opcode, 0x80 | payload.length]);
    } else if (payload.length <= 0xffff) {
      header = Buffer.alloc(4);
      header[0] = 0x80 | opcode;
      header[1] = 0x80 | 126;
      header.writeUInt16BE(payload.length, 2);
    } else {
      header = Buffer.alloc(10);
      header[0] = 0x80 | opcode;
      header[1] = 0x80 | 127;
      header.writeBigUInt64BE(BigInt(payload.length), 2);
    }
    const masked = Buffer.from(payload);
    for (let index = 0; index < masked.length; index++) masked[index] ^= mask[index % 4];
    return Buffer.concat([header, mask, masked]);
  }

  #read(chunk) {
    this.#buffer = Buffer.concat([this.#buffer, chunk]);
    assert.ok(this.#buffer.length <= 32 * 1024 * 1024, "DevTools response exceeds 32 MiB");
    while (this.#buffer.length >= 2) {
      const opcode = this.#buffer[0] & 0x0f;
      const masked = (this.#buffer[1] & 0x80) !== 0;
      let length = this.#buffer[1] & 0x7f;
      let offset = 2;
      if (length === 126) {
        if (this.#buffer.length < 4) return;
        length = this.#buffer.readUInt16BE(2);
        offset = 4;
      } else if (length === 127) {
        if (this.#buffer.length < 10) return;
        const size = this.#buffer.readBigUInt64BE(2);
        assert.ok(size <= BigInt(Number.MAX_SAFE_INTEGER), "DevTools websocket frame exceeds safe size");
        length = Number(size);
        offset = 10;
      }
      if (masked) offset += 4;
      if (this.#buffer.length < offset + length) return;
      let payload = this.#buffer.subarray(offset, offset + length);
      if (masked) {
        const mask = this.#buffer.subarray(offset - 4, offset);
        payload = Buffer.from(payload);
        for (let index = 0; index < payload.length; index++) payload[index] ^= mask[index % 4];
      }
      this.#buffer = this.#buffer.subarray(offset + length);
      if (opcode === 9) this.#socket.write(this.#frame(10, payload));
      if (opcode !== 1) continue;
      const message = JSON.parse(payload.toString("utf8"));
      if (message.method === "Runtime.exceptionThrown") this.exceptions++;
      if (message.method === "Runtime.consoleAPICalled" && message.params?.type === "error") this.consoleErrors++;
      if (!message.id) continue;
      const pending = this.#pending.get(message.id);
      if (!pending) continue;
      this.#pending.delete(message.id);
      if (message.error) pending.reject(new Error(message.error.message));
      else pending.resolve(message.result || {});
    }
  }

  send(method, params = {}, sessionId) {
    const id = this.#nextId++;
    const payload = Buffer.from(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new Error(`Timed out waiting for Chrome DevTools ${method}`));
      }, 10000);
      this.#pending.set(id, {
        resolve: value => { clearTimeout(timer); resolve(value); },
        reject: error => { clearTimeout(timer); reject(error); },
      });
      this.#socket.write(this.#frame(1, payload));
    });
  }

  close() { this.#socket.destroy(); }
}

async function waitFor(read, description, timeout = 15000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await read();
    if (value) return value;
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function evaluate(devtools, sessionId, expression) {
  const response = await devtools.send("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  }, sessionId);
  if (response.exceptionDetails) {
    throw new Error(response.exceptionDetails.exception?.description || response.exceptionDetails.text);
  }
  return response.result?.value;
}

async function stop(child) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = new Promise(resolve => child.once("exit", resolve));
  try { process.kill(-child.pid, "SIGTERM"); }
  catch { child.kill("SIGTERM"); }
  await Promise.race([exited, delay(3000)]);
  if (child.exitCode === null && child.signalCode === null) {
    try { process.kill(-child.pid, "SIGKILL"); }
    catch { child.kill("SIGKILL"); }
    await exited;
  }
}

try {
  const manifest = JSON.parse(await readFile(path.join(extensionPath, "manifest.json"), "utf8"));
  assert.equal(manifest.manifest_version, 3);

  httpServer = createServer((_request, response) => {
    response.setHeader("Set-Cookie", "session=chrome-e2e-cookie; HttpOnly; SameSite=Lax; Path=/");
    response.setHeader("Content-Type", "text/html; charset=utf-8");
    response.end("<!doctype html><title>Extension test page</title><main>Loopback test page</main>");
  });
  await new Promise(resolve => httpServer.listen(0, "127.0.0.1", resolve));
  const pagePort = httpServer.address().port;
  const pageOrigin = `http://127.0.0.1:${pagePort}`;

  bridge = spawn(reifyPath, ["bridge", "--port", "0", "--token", token], {
    cwd: root,
    env: { ...Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("REIFY_"))), REIFY_BRIDGE_TOKEN: token },
    stdio: ["ignore", "pipe", "pipe"],
    detached: true,
  });
  bridge.on("error", error => { bridgeOutput += `Bridge startup failed: ${error.message}`; });
  bridge.stdout.setEncoding("utf8").on("data", chunk => { bridgeOutput = (bridgeOutput + chunk).slice(-16384); });
  bridge.stderr.setEncoding("utf8").on("data", chunk => { bridgeOutput = (bridgeOutput + chunk).slice(-16384); });
  const endpoint = await waitFor(() => {
    const endpoint = bridgeOutput.match(/http:\/\/127\.0\.0\.1:(\d+)/)?.[0];
    if (!endpoint && (bridge.exitCode !== null || bridgeOutput.includes("Bridge startup failed:"))) {
      throw new Error("The Reify bridge failed to start");
    }
    return endpoint;
  }, "the loopback bridge listener");
  const bridgePort = Number(new URL(endpoint).port);
  const health = await waitFor(async () => {
    try { return await fetch(`${endpoint}/health`, { signal: AbortSignal.timeout(3000) }).then(response => response.json()); }
    catch { return null; }
  }, "bridge health");
  assert.equal(health.status, "ok");

  chrome = spawn(chromePath, [
    ...(headed ? [] : ["--headless=new"]),
    "--no-sandbox",
    "--disable-gpu",
    "--no-first-run",
    "--no-default-browser-check",
    `--user-data-dir=${profile}`,
    `--disable-extensions-except=${extensionPath}`,
    `--load-extension=${extensionPath}`,
    "--remote-debugging-port=0",
    "about:blank",
  ], { stdio: ["ignore", "ignore", "pipe"], detached: true });
  chrome.on("error", error => { chromeOutput += `Chrome startup failed: ${error.message}`; });
  chrome.stderr.setEncoding("utf8").on("data", chunk => { chromeOutput = (chromeOutput + chunk).slice(-16384); });
  const activePortFile = path.join(profile, "DevToolsActivePort");
  const devtoolsPort = Number(await waitFor(async () => {
    if (chrome.exitCode !== null || chromeOutput.includes("Chrome startup failed:")) {
      throw new Error("Chrome failed to start. Set CHROME_BIN to a full Chrome/Chromium executable supporting --load-extension.");
    }
    try { return (await readFile(activePortFile, "utf8")).split("\n", 1)[0]; }
    catch { return null; }
  }, "Chrome DevTools endpoint"));
  const version = await fetch(`http://127.0.0.1:${devtoolsPort}/json/version`, { signal: AbortSignal.timeout(3000) }).then(response => response.json());
  const devtools = await DevTools.connect(version.webSocketDebuggerUrl);

  try {
    const worker = await waitFor(async () => {
      const { targetInfos } = await devtools.send("Target.getTargets");
      for (const target of targetInfos.filter(target => target.type === "service_worker" && target.url.endsWith("/background.js"))) {
        const attached = await devtools.send("Target.attachToTarget", { targetId: target.targetId, flatten: true });
        await devtools.send("Runtime.enable", {}, attached.sessionId);
        const name = await evaluate(devtools, attached.sessionId, "chrome.runtime.getManifest().name");
        if (name === manifest.name) return { ...attached, url: target.url };
        await devtools.send("Target.detachFromTarget", { sessionId: attached.sessionId });
      }
    }, "the loaded extension service worker");
    const extensionId = new URL(worker.url).host;
    assert.match(extensionId, /^[a-p]{32}$/);
    const pageTarget = await devtools.send("Target.createTarget", { url: `${pageOrigin}/` });
    await devtools.send("Target.activateTarget", { targetId: pageTarget.targetId });
    const page = await devtools.send("Target.attachToTarget", { targetId: pageTarget.targetId, flatten: true });
    await devtools.send("Runtime.enable", {}, page.sessionId);
    await waitFor(async () => evaluate(devtools, page.sessionId, "document.readyState === 'complete'"),
      "the local tab and its HttpOnly cookie");

    const opened = await devtools.send("Runtime.evaluate", {
      expression: "chrome.action.openPopup()",
      awaitPromise: true,
      returnByValue: true,
      userGesture: true,
    }, worker.sessionId);
    assert.equal(opened.exceptionDetails, undefined, JSON.stringify(opened.exceptionDetails));
    const popupTarget = await waitFor(async () => {
      const { targetInfos } = await devtools.send("Target.getTargets");
      return targetInfos.find(target => target.type === "page" &&
        target.url === `chrome-extension://${extensionId}/popup.html`);
    }, "the opened extension action popup");
    const popup = await devtools.send("Target.attachToTarget", {
      targetId: popupTarget.targetId,
      flatten: true,
    });
    const sessionId = popup.sessionId;
    await devtools.send("Runtime.enable", {}, sessionId);
    await devtools.send("Page.enable", {}, sessionId);
    await devtools.send("Emulation.setEmulatedMedia", {
      features: [{ name: "prefers-reduced-motion", value: "reduce" }],
    }, sessionId);
    try {
      await waitFor(async () => evaluate(devtools, sessionId,
        "document.readyState === 'complete' && !!document.getElementById('bridge-status')"), "the extension popup document");
    } catch (error) {
      const state = await evaluate(devtools, sessionId,
        "({href:location.href,readyState:document.readyState,body:document.body?.innerText?.slice(0,200)})");
      const targets = await devtools.send("Target.getTargets");
      error.message += `\nPopup state: ${JSON.stringify(state)}\nTargets: ${JSON.stringify(targets.targetInfos.map(({type,url})=>({type,url})))}`;
      throw error;
    }

    const csp = await evaluate(devtools, sessionId,
      "chrome.runtime.getManifest().content_security_policy.extension_pages");
    assert.equal(csp, manifest.content_security_policy.extension_pages);
    assert.match(csp, /script-src 'self'/);
    assert.match(csp, /object-src 'none'/);
    assert.match(csp, /connect-src http:/);
    const inline = await evaluate(devtools, sessionId, `(() => new Promise(resolve => {
      let blocked = false;
      addEventListener('securitypolicyviolation', event => {
        if (event.violatedDirective === 'script-src-elem' || event.violatedDirective === 'script-src') blocked = true;
      }, {once:true});
      const script = document.createElement('script');
      script.textContent = 'window.__reifyInlineScriptRan = true';
      document.documentElement.append(script);
      setTimeout(() => resolve({ran: window.__reifyInlineScriptRan === true, blocked}), 50);
    }))()`);
    assert.equal(inline.ran, false, "Chrome must enforce the extension page's no-inline-script CSP");
    assert.equal(inline.blocked, true, "Chrome must report the blocked inline script");

    await waitFor(async () => evaluate(devtools, sessionId,
      `document.getElementById('domain').textContent === ${JSON.stringify(`127.0.0.1:${pagePort}`)}`), "the popup's active-tab rendering");
    const layout = await evaluate(devtools, sessionId, `({
      viewportWidth: innerWidth, bodyWidth: document.body.getBoundingClientRect().width,
      scrollWidth: document.documentElement.scrollWidth
    })`);
    assert.equal(layout.bodyWidth, 376, "the browser action must retain the popup's intended width");
    assert.ok(layout.viewportWidth >= 376, "Chrome must size the action popup from its content");
    assert.ok(layout.scrollWidth <= layout.viewportWidth, "the popup must not overflow horizontally");
    assert.equal(await evaluate(devtools, sessionId,
      "getComputedStyle(document.getElementById('bridge-tab')).transitionDuration"), "0s",
    "reduced motion must disable button transitions");

    assert.equal(await evaluate(devtools, sessionId, "document.getElementById('remember-token').checked"), false,
      "a new Chrome profile must default to session-only token storage");
    await evaluate(devtools, sessionId, `(() => {
      document.getElementById('bridge-host').value = '127.0.0.1';
      document.getElementById('bridge-port').value = ${bridgePort};
      document.getElementById('token').value = ${JSON.stringify(token)};
      document.getElementById('token').focus();
    })()`);
    assert.equal(await evaluate(devtools, sessionId, "document.activeElement.id"), "token");
    await devtools.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" }, sessionId);
    await devtools.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 }, sessionId);
    await waitFor(async () => evaluate(devtools, sessionId,
      "document.getElementById('feedback').textContent === 'Connected for this browser session.'"), "extension pairing through the real bridge");
    const storage = await evaluate(devtools, sessionId, `Promise.all([
      chrome.storage.local.get(['bridgeEndpoint','rememberToken','bridgeToken','bridgedOrigins']),
      chrome.storage.session.get(null)
    ])`);
    assert.equal(storage[0].bridgeEndpoint, endpoint);
    assert.equal(storage[0].rememberToken, false);
    assert.equal(storage[0].bridgeToken, undefined);
    assert.equal(storage[1].bridgeToken, token);
    assert.equal(await evaluate(devtools, sessionId, "document.getElementById('token').value"), "");

    await waitFor(async () => evaluate(devtools, sessionId,
      "!document.getElementById('bridge-tab').disabled"), "the enabled bridge action");
    await evaluate(devtools, sessionId, "document.getElementById('bridge-tab').click()");
    await waitFor(async () => evaluate(devtools, sessionId,
      "document.getElementById('feedback').textContent === 'Session shared with your local gateway.'"), "cookie sharing through the extension popup");
    const shared = await fetch(`${endpoint}/session/auth?origin=${encodeURIComponent(pageOrigin)}`, {
      headers: { authorization: `Bearer ${token}` },
      signal: AbortSignal.timeout(3000),
    }).then(response => response.json());
    assert.ok(JSON.stringify(shared.auth).includes("session=chrome-e2e-cookie"), "the bridge must receive the browser's HttpOnly cookie");
    const afterShare = await evaluate(devtools, sessionId, `Promise.all([
      chrome.storage.local.get(null), chrome.storage.session.get(null)
    ])`);
    assert.ok(!JSON.stringify(afterShare).includes("chrome-e2e-cookie"), "cookies must not enter extension storage");
    assert.equal(await evaluate(devtools, sessionId, "document.getElementById('status-label').textContent"), `Bridge online (127.0.0.1:${bridgePort})`);

    await mkdir(artifactDir, { recursive: true });
    const screenshot = await devtools.send("Page.captureScreenshot", { format: "png", captureBeyondViewport: false }, sessionId);
    await writeFile(path.join(artifactDir, "popup.png"), Buffer.from(screenshot.data, "base64"));

    await waitFor(async () => evaluate(devtools, sessionId,
      "document.querySelectorAll('#session-list .revoke').length === 1 && !document.querySelector('#session-list .revoke').disabled"), "the shared session revoke control");
    await evaluate(devtools, sessionId, "document.querySelector('#session-list .revoke').scrollIntoView(); document.querySelector('#session-list .revoke').focus()");
    await devtools.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" }, sessionId);
    await devtools.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 }, sessionId);
    await waitFor(async () => evaluate(devtools, sessionId,
      "document.getElementById('feedback').textContent === 'Session revoked.' && document.getElementById('session-count').textContent === '0'"), "revocation through the action popup");
    const revoked = await fetch(`${endpoint}/session/auth?origin=${encodeURIComponent(pageOrigin)}`, {
      headers: { authorization: `Bearer ${token}` },
      signal: AbortSignal.timeout(3000),
    }).then(response => response.json());
    assert.equal(revoked.auth, null, "revoking must remove credentials from the real bridge");
    const afterRevoke = await evaluate(devtools, sessionId, "chrome.storage.local.get('bridgedOrigins')");
    assert.equal(Object.keys(afterRevoke.bridgedOrigins || {}).length, 0);

    await evaluate(devtools, sessionId, `(() => {
      document.getElementById('connection').open = true;
      document.getElementById('remember-token').checked = true;
      document.getElementById('token').value = ${JSON.stringify(token)};
      document.getElementById('pair-form').requestSubmit();
    })()`);
    await waitFor(async () => evaluate(devtools, sessionId,
      "document.getElementById('feedback').textContent === 'Connected. Token saved on this device.'"), "explicit persistent pairing");
    const persisted = await evaluate(devtools, sessionId,
      "Promise.all([chrome.storage.local.get('bridgeToken'), chrome.storage.session.get('bridgeToken')])");
    assert.equal(persisted[0].bridgeToken, token);
    assert.equal(persisted[1].bridgeToken, undefined);
    assert.equal(devtools.exceptions, 0, "popup and background must not throw uncaught exceptions");
    assert.equal(devtools.consoleErrors, 0, "popup and background must not log console errors");
    await writeFile(path.join(artifactDir, "result.json"), JSON.stringify({
      status: "pass", chrome: version.Browser, mode: headed ? "headed" : "headless",
      surface: "chrome.action.openPopup", layout, manifestCsp: true, inlineScriptBlocked: true,
      defaultTokenStorage: "session", explicitPersistentStorage: true,
      realBridge: true, httpOnlyCookieShared: true, cookiesAbsentFromExtensionStorage: true,
      revokedCredentialsRemoved: true, keyboardPairAndRevoke: true, reducedMotion: true,
      uncaughtExceptions: devtools.exceptions, consoleErrors: devtools.consoleErrors, popupScreenshot: "popup.png",
    }, null, 2) + "\n");
    console.log("Chrome extension E2E passed: actual action popup, CSP, default session token, explicit persistence, real bridge sharing and revocation.");
    console.log(`Popup capture: ${path.join(artifactDir, "popup.png")}`);
  } finally {
    devtools.close();
  }
} catch (error) {
  if (chromeOutput) error.message += `\nChrome: ${chromeOutput.slice(-2000)}`;
  if (bridgeOutput) error.message += `\nBridge: ${bridgeOutput.slice(-2000)}`;
  console.error((error.stack || error.message).replaceAll(token, "<REDACTED>"));
  process.exitCode = 1;
} finally {
  httpServer?.close();
  await stop(chrome);
  await stop(bridge);
  await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
