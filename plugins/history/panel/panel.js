const symbolInput = document.querySelector("#symbol");
const fromInput = document.querySelector("#from");
const toInput = document.querySelector("#to");
const intervalInput = document.querySelector("#interval");
const kindInput = document.querySelector("#kind");
const loadCandlesButton = document.querySelector("#load-candles");
const loadRatesButton = document.querySelector("#load-rates");
const notice = document.querySelector("#notice");
const candleCount = document.querySelector("#candle-count");
const rateCount = document.querySelector("#rate-count");
const candlesEmpty = document.querySelector("#candles-empty");
const ratesEmpty = document.querySelector("#rates-empty");
const candlesTable = document.querySelector("#candles");
const ratesTable = document.querySelector("#rates");
const candlesBody = document.querySelector("#candles tbody");
const ratesBody = document.querySelector("#rates tbody");
const candlesRaw = document.querySelector("#candles-raw");
const ratesRaw = document.querySelector("#rates-raw");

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
      || event.data.id !== "history" || event.data.version !== "0.1.0"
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

// Capture the served script URL before asynchronous work. An opaque sandbox
// has no usable location origin, so every request is built from this explicit
// same-origin script URL. Credentials are never sent.
const scriptUrl = document.currentScript?.src || location.href;
const apiUrl = (path, params) => {
  const url = new URL(path, scriptUrl);
  url.search = new URLSearchParams(params).toString();
  return url;
};
const finite = (value) => Number.isFinite(Number(value));
const display = (value) => value === undefined || value === null || value === "" ? "—" : String(value);
const formatTime = (value) => finite(value) ? new Date(Number(value)).toLocaleString() : display(value);

function setNotice(message, error = false) {
  notice.textContent = message;
  notice.className = error ? "notice error" : "notice muted";
}

function queryWindow() {
  const symbol = symbolInput.value.trim();
  const from = Number(fromInput.value);
  const to = Number(toInput.value);
  if (!symbol) throw new Error("請輸入 Symbol");
  if (!Number.isSafeInteger(from) || !Number.isSafeInteger(to) || from >= to) {
    throw new Error("開始和結束時間必須是有效的毫秒時間，且開始早於結束");
  }
  return { symbol, from, to };
}

async function getJson(url) {
  const response = await fetch(url, {
    cache: "no-store",
    credentials: "omit",
    mode: "cors",
    signal: AbortSignal.timeout(35_000),
  });
  if (!response.ok) {
    let detail = `HTTP ${response.status}`;
    try {
      const body = await response.json();
      const message = body?.error?.message || body?.message || body?.error;
      if (message) detail += `：${message}`;
    } catch (_) {
      // Keep the HTTP status when the failure body is not JSON.
    }
    throw new Error(detail);
  }
  return response.json();
}

function cell(value) {
  const element = document.createElement("td");
  element.textContent = display(value);
  return element;
}

function setRaw(element, payload) {
  element.textContent = JSON.stringify(payload, null, 2);
  element.hidden = false;
}

function renderCandles(payload) {
  const rows = Array.isArray(payload?.candles) ? payload.candles : [];
  candlesBody.replaceChildren();
  for (const candle of rows) {
    const row = document.createElement("tr");
    row.append(cell(formatTime(candle?.timestamp)), cell(candle?.open), cell(candle?.high),
      cell(candle?.low), cell(candle?.close), cell(candle?.volume));
    candlesBody.append(row);
  }
  candleCount.textContent = `${rows.length} 筆`;
  candlesTable.hidden = rows.length === 0;
  candlesEmpty.hidden = rows.length > 0;
  setRaw(candlesRaw, payload);
}

function renderRates(payload) {
  const rows = Array.isArray(payload?.points) ? payload.points : [];
  ratesBody.replaceChildren();
  for (const point of rows) {
    const row = document.createElement("tr");
    row.append(cell(formatTime(point?.timestamp)), cell(point?.value));
    ratesBody.append(row);
  }
  rateCount.textContent = `${rows.length} 筆`;
  ratesTable.hidden = rows.length === 0;
  ratesEmpty.hidden = rows.length > 0;
  setRaw(ratesRaw, payload);
}

async function loadCandles() {
  loadCandlesButton.disabled = true;
  try {
    const query = queryWindow();
    const url = apiUrl("/api/v1/markets/minute-candles", {
      symbol: query.symbol,
      from: String(query.from),
      to: String(query.to),
      interval: intervalInput.value,
    });
    const payload = await getJson(url);
    renderCandles(payload);
    setNotice(`K 線已更新：${new Date().toLocaleTimeString()}`);
  } catch (error) {
    setNotice(`K 線讀取失敗：${error instanceof Error ? error.message : "讀取失敗"}`, true);
  } finally {
    loadCandlesButton.disabled = false;
  }
}

async function loadRates() {
  loadRatesButton.disabled = true;
  try {
    const query = queryWindow();
    const url = apiUrl("/api/v1/markets/rate-history", {
      symbol: query.symbol,
      from: String(query.from),
      to: String(query.to),
      kind: kindInput.value,
    });
    const payload = await getJson(url);
    renderRates(payload);
    setNotice(`費率已更新：${new Date().toLocaleTimeString()}`);
  } catch (error) {
    setNotice(`費率讀取失敗：${error instanceof Error ? error.message : "讀取失敗"}`, true);
  } finally {
    loadRatesButton.disabled = false;
  }
}

const now = Date.now();
fromInput.value = String(now - 60 * 60 * 1000);
toInput.value = String(now);
loadCandlesButton.addEventListener("click", () => void loadCandles());
loadRatesButton.addEventListener("click", () => void loadRates());
