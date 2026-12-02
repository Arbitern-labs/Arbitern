const mode = document.querySelector("#mode");
const streamCount = document.querySelector("#stream-count");
const gapCount = document.querySelector("#gap-count");
const notice = document.querySelector("#notice");
const empty = document.querySelector("#empty");
const table = document.querySelector("#streams");
const body = document.querySelector("#streams tbody");
const refresh = document.querySelector("#refresh");

// Complete the workbench sandbox handshake even though this read-only panel has
// no host capabilities. The host uses the opaque iframe origin as its boundary.
const nonce = new URLSearchParams(location.hash.slice(1)).get("arbitern");
let hostOrigin;
let port;
window.addEventListener("message", (event) => {
  if (event.source !== parent || event.data?.protocol !== 1 || !nonce) return;
  if (event.data.type === "arbitern:probe") {
    hostOrigin = event.origin;
    parent.postMessage({ type: "arbitern:hello", nonce }, hostOrigin);
    return;
  }
  if (event.origin !== hostOrigin || event.data.type !== "arbitern:connect"
      || event.data.id !== "notifications" || event.data.version !== "0.1.0"
      || event.ports.length !== 1) return;
  port?.close();
  port = event.ports[0];
  port.start();
  port.postMessage({ type: "ack", protocol: 1 });
});
window.addEventListener("pagehide", () => {
  port?.postMessage({ type: "bye" });
  port?.close();
  port = undefined;
});

// Capture the served script URL before any asynchronous work. This remains
// explicit when the sandbox gives the iframe an opaque origin; credentials are
// never sent.
const statusUrl = new URL("status", document.currentScript?.src || location.href);
const number = (value) => Number.isFinite(Number(value)) ? String(Number(value)) : "—";

function statePill(value) {
  const text = typeof value === "string" && value ? value : "未知";
  const lower = text.toLowerCase();
  const kind = lower.includes("error") || lower.includes("fail") || lower.includes("stop")
    || lower.includes("resync") || lower.includes("unauthor") || lower.includes("disconnect")
    ? "error" : lower.includes("gap") || lower.includes("warn") || lower.includes("stale") ? "warn" : "ok";
  const pill = document.createElement("span");
  pill.className = `pill ${kind}`;
  pill.textContent = text;
  return pill;
}

function render(payload) {
  const streams = Array.isArray(payload?.streams) ? payload.streams : [];
  const gaps = streams.reduce((total, stream) => total + (Number(stream?.gaps) || 0), 0);
  mode.textContent = typeof payload?.mode === "string" && payload.mode ? payload.mode : "—";
  streamCount.textContent = String(streams.length);
  gapCount.textContent = String(gaps);
  body.replaceChildren();
  for (const stream of streams) {
    const row = document.createElement("tr");
    const subjects = document.createElement("td");
    subjects.textContent = number(stream?.subjects);
    row.append(subjects);
    const state = document.createElement("td");
    state.append(statePill(stream?.state));
    row.append(state);
    const gaps = document.createElement("td");
    gaps.textContent = number(stream?.gaps);
    row.append(gaps);
    body.append(row);
  }
  const hasStreams = streams.length > 0;
  table.hidden = !hasStreams;
  empty.hidden = hasStreams;
  notice.textContent = `上次更新：${new Date().toLocaleTimeString()}`;
  notice.className = "notice muted";
}

async function load() {
  refresh.disabled = true;
  try {
    const response = await fetch(statusUrl, {
      cache: "no-store", credentials: "omit", mode: "cors",
      signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    render(await response.json());
  } catch (error) {
    notice.textContent = `狀態暫不可用：${error instanceof Error ? error.message : "讀取失敗"}`;
    notice.className = "notice pill error";
  } finally {
    refresh.disabled = false;
  }
}

refresh.addEventListener("click", () => void load());
void load();
setInterval(() => { if (!document.hidden) void load(); }, 5000);
