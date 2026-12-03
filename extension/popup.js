const byId = id => document.getElementById(id);
let snapshot;
let busy = false;
let connectionFieldsInitialized = false;

async function send(message) {
  const response = await chrome.runtime.sendMessage(message);
  if (!response?.ok) throw new Error(response?.error || "Could not reach the extension. Reopen this popup.");
  return response.data;
}

function feedback(message = "", error = false) {
  byId("feedback").textContent = message;
  byId("feedback").classList.toggle("error", error);
}

function connectionEndpoint() {
  const host = byId("bridge-host").value.trim();
  const formattedHost = host === "::1" ? "[::1]" : host;
  return `http://${formattedHost}:${byId("bridge-port").value.trim()}`;
}

function render(state) {
  snapshot = state;
  if (!connectionFieldsInitialized) {
    const endpoint = new URL(state.endpoint);
    byId("bridge-host").value = endpoint.hostname;
    byId("bridge-port").value = endpoint.port || "80";
    byId("remember-token").checked = state.rememberToken === true;
    connectionFieldsInitialized = true;
  }
  byId("bridge-status").classList.toggle("online", state.online);
  byId("status-label").textContent = state.online
    ? `Bridge online (${new URL(state.endpoint).host})` : `Bridge offline (${new URL(state.endpoint).host})`;
  byId("domain").textContent = state.tab?.domain || "Open a website";
  byId("bridge-tab").disabled = busy || !state.online || !state.paired || !state.tab;
  byId("connect").disabled = busy;
  if (!state.paired) byId("connection").open = true;
  byId("saved-headers").hidden = !state.hasHeaders;
  byId("saved-headers").textContent = state.headerStorage === "local"
    ? "Custom headers saved on this device."
    : "Custom headers saved for this browser session.";
  byId("session-count").textContent = String(state.sessions.length);
  byId("empty-state").hidden = state.sessions.length > 0;
  byId("sessions-note").hidden = !state.sessions.length || (state.online && state.paired);
  byId("session-list").replaceChildren();
  for (const session of state.sessions) {
    const row = document.createElement("li");
    row.className = "session";
    const info = document.createElement("div");
    info.className = "session-info";
    const origin = document.createElement("span");
    origin.className = "session-origin";
    origin.textContent = new URL(session.origin).host;
    origin.title = [session.origin, ...(session.allowed_origins || [])].join("\n");
    const expiry = document.createElement("span");
    expiry.className = "session-expiry";
    const minutes = Math.max(1, Math.ceil((Date.parse(session.expires_at) - Date.now()) / 60000));
    const scope = (session.allowed_origins || []).map(origin => new URL(origin).host).join(", ");
    expiry.textContent = `${new URL(session.origin).protocol === "https:" ? "HTTPS" : "HTTP"} · ${minutes} min left${scope ? ` · Also shared with ${scope}` : ""}`;
    const revoke = document.createElement("button");
    revoke.className = "revoke";
    revoke.type = "button";
    revoke.textContent = "Revoke";
    revoke.setAttribute("aria-label", `Revoke session for ${new URL(session.origin).host}`);
    revoke.disabled = busy || !state.online || !state.paired;
    revoke.addEventListener("click", () => perform({ type: "REVOKE", origin: session.origin }, "Session revoked."));
    info.append(origin, expiry);
    row.append(info, revoke);
    byId("session-list").append(row);
  }
}

async function refresh() {
  if (busy) return;
  try {
    const state = await send({ type: "STATUS" });
    render(state);
    feedback(state.message || "", Boolean(state.message));
  } catch (error) { feedback(error.message, true); }
}

async function perform(message, success) {
  if (busy) return;
  busy = true;
  if (snapshot) render(snapshot);
  feedback();
  if (message.type === "BRIDGE") byId("bridge-tab").textContent = "Bridging…";
  try {
    const state = await send(message);
    busy = false;
    if (message.type === "PAIR") connectionFieldsInitialized = false;
    render(state);
    if (message.type === "PAIR") { byId("token").value = ""; byId("connection").open = false; }
    if (message.type === "BRIDGE") {
      byId("authorization").value = "";
      byId("csrf-token").value = "";
    }
    feedback(success);
  } catch (error) {
    busy = false;
    await refresh();
    feedback(error.message, true);
  } finally {
    busy = false;
    byId("bridge-tab").textContent = "Bridge Current Tab";
  }
}

byId("bridge-tab").addEventListener("click", () => {
  const headers = {};
  if (byId("authorization").value.trim()) headers.Authorization = byId("authorization").value.trim();
  if (byId("csrf-token").value.trim()) headers["X-CSRF-Token"] = byId("csrf-token").value.trim();
  perform({
    type: "BRIDGE",
    origin: snapshot?.tab?.origin,
    ...(Object.keys(headers).length ? { headers: JSON.stringify(headers), headerStorage: "session" } : {}),
  }, "Session shared with your local gateway.");
});
byId("pair-form").addEventListener("submit", event => {
  event.preventDefault();
  const rememberToken = byId("remember-token").checked;
  perform({ type: "PAIR", token: byId("token").value, endpoint: connectionEndpoint(), rememberToken },
    rememberToken ? "Connected. Token saved on this device." : "Connected for this browser session.");
});
refresh();
setInterval(refresh, 10000);
