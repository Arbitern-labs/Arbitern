import { connectHost } from "./host.mjs";

const host = connectHost("notifications", "0.1.0");
const { connected, isConnected, requestSerial: hostRequest } = host;

// The panel uses only the shared sandbox SDK. It never receives an operator
// secret or talks to the notification service directly; configuration remains
// in plugin settings, while channel.test is the sole write path here.

const channelCount = document.querySelector("#channel-count");
const gapCount = document.querySelector("#gap-count");
const attentionCount = document.querySelector("#attention-count");
const notice = document.querySelector("#notice");
const configuration = document.querySelector("#configuration");
const updated = document.querySelector("#updated");
const empty = document.querySelector("#empty");
const channelsWrap = document.querySelector("#channels-wrap");
const channelsBody = document.querySelector("#channels");
const gapsSection = document.querySelector("#gaps-section");
const gapsBody = document.querySelector("#gaps");
const refresh = document.querySelector("#refresh");

const testState = new Map();
let loading = false;

const errorText = (error) => error instanceof Error && error.message
  ? error.message : "工作臺操作失敗";

function setNotice(text, kind = "") {
  notice.textContent = text;
  notice.className = `notice${kind ? ` ${kind}` : ""}`;
}

function applyAppearance() {
  const appearance = host.appearance;
  if (appearance?.theme === "light" || appearance?.theme === "dark") {
    document.documentElement.dataset.theme = appearance.theme;
  }
  if (appearance?.lang === "en") document.documentElement.lang = "en";
  else if (appearance?.lang) document.documentElement.lang = "zh-Hant";
}

const STATUS_KIND = new Map([
  ["listening", "ok"],
  ["delivered", "ok"],
  ["rejected", "error"],
  ["failed", "error"],
  ["unknown_channel", "error"],
]);

function stateKind(value) {
  return STATUS_KIND.get(value) ?? "warn";
}

function pill(value) {
  const text = typeof value === "string" && value ? value : "unknown";
  const result = document.createElement("span");
  result.className = `pill ${stateKind(text)}`;
  result.textContent = text;
  result.title = text;
  return result;
}

function count(value) {
  return Array.isArray(value) ? value.length : "—";
}

function text(value, fallback = "—") {
  return typeof value === "string" && value ? value : fallback;
}

function time(value) {
  const milliseconds = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(milliseconds) || milliseconds <= 0) return "時間未知";
  const date = new Date(milliseconds);
  return Number.isNaN(date.getTime()) ? "時間未知" : date.toLocaleString();
}

function updateTestState(id, state) {
  if (state) testState.set(id, state);
  const row = [...channelsBody.children].find((item) => item.dataset.id === id);
  if (!row) return;
  const button = row.querySelector("button[data-test]");
  const result = row.querySelector(".test-state");
  const current = testState.get(id);
  if (button) {
    button.disabled = Boolean(current?.busy);
    button.textContent = current?.busy ? "測試中…" : "測試投遞";
  }
  if (result) {
    result.textContent = current?.message ?? "";
    result.className = `test-state${current?.kind ? ` ${current.kind}` : ""}`;
  }
}

function renderGaps(gaps) {
  gapsBody.replaceChildren();
  gapsSection.hidden = gaps.length === 0;
  for (const gap of gaps) {
    const item = document.createElement("li");
    const when = document.createElement("span");
    when.className = "gap-time";
    when.textContent = time(gap?.at);
    item.append(when);
    const cursor = document.createElement("span");
    cursor.className = "gap-cursor";
    cursor.textContent = gap?.cursor == null ? "游標不可用" : `cursor: ${String(gap.cursor)}`;
    item.append(cursor);
    gapsBody.append(item);
  }
}

function render(payload) {
  const channels = Array.isArray(payload?.channels) ? payload.channels : [];
  const gaps = Array.isArray(payload?.gaps) ? payload.gaps : [];
  const invalid = payload?.configurationInvalid === true;
  const attention = channels.filter((item) => stateKind(item?.status) !== "ok").length;
  channelCount.textContent = String(channels.length);
  gapCount.textContent = String(gaps.length);
  attentionCount.textContent = String(attention + (invalid ? 1 : 0));
  configuration.hidden = !invalid;
  channelsBody.replaceChildren();
  for (const channel of channels) {
    const id = text(channel?.id, "");
    const row = document.createElement("tr");
    row.dataset.id = id;

    const name = document.createElement("td");
    name.textContent = text(channel?.name, id || "未命名渠道");
    if (id && channel?.name) {
      const identifier = document.createElement("span");
      identifier.className = "secondary";
      identifier.textContent = id;
      name.append(document.createElement("br"), identifier);
    }
    row.append(name);

    const kind = document.createElement("td");
    kind.textContent = text(channel?.kind);
    row.append(kind);

    const status = document.createElement("td");
    status.append(pill(channel?.status));
    row.append(status);

    const cards = document.createElement("td");
    cards.className = "count";
    cards.textContent = String(count(channel?.cards));
    row.append(cards);

    const symbols = document.createElement("td");
    symbols.className = "count";
    symbols.textContent = String(count(channel?.symbols));
    row.append(symbols);

    const action = document.createElement("td");
    action.className = "row-action";
    const button = document.createElement("button");
    button.className = "btn";
    button.type = "button";
    button.dataset.test = "true";
    button.textContent = "測試投遞";
    button.disabled = !id;
    button.addEventListener("click", () => void testChannel(id));
    action.append(button);
    const result = document.createElement("span");
    result.className = "test-state";
    result.setAttribute("role", "status");
    action.append(result);
    row.append(action);
    channelsBody.append(row);
    updateTestState(id);
  }
  const hasChannels = channels.length > 0;
  empty.textContent = invalid ? "渠道設定無效，請先修正插件設置。" : "尚未設定渠道";
  empty.hidden = hasChannels;
  channelsWrap.hidden = !hasChannels;
  updated.textContent = `更新於 ${new Date().toLocaleTimeString()}`;
  renderGaps(gaps);
  return invalid;
}

async function load() {
  if (!isConnected()) {
    setNotice("正在等待工作臺連線…");
    return;
  }
  if (loading) return;
  loading = true;
  refresh.disabled = true;
  setNotice("正在讀取渠道…");
  try {
    const payload = await hostRequest("channels");
    const invalid = render(payload);
    setNotice(invalid ? "渠道設定無效，請到插件設置修正。" : "渠道狀態已更新", invalid ? "error" : "ok");
  } catch (error) {
    setNotice(`讀取渠道失敗：${errorText(error)}`, "error");
  } finally {
    loading = false;
    refresh.disabled = false;
  }
}

async function testChannel(id) {
  if (!id || testState.get(id)?.busy || !isConnected()) return;
  updateTestState(id, { busy: true, message: "正在測試…", kind: "" });
  try {
    const result = await hostRequest("channel.test", { id });
    const ok = result?.ok === true;
    const status = text(result?.status, ok ? "delivered" : "failed");
    updateTestState(id, { message: status, kind: ok ? "ok" : "error" });
    setNotice(`${text(id)}：${status}`, ok ? "ok" : "error");
    if (ok) void load();
  } catch (error) {
    updateTestState(id, { message: `測試失敗：${errorText(error)}`, kind: "error" });
    setNotice(`測試投遞失敗：${errorText(error)}`, "error");
  }
}

connected.addEventListener("appearance", applyAppearance);
connected.addEventListener("ready", () => {
  applyAppearance();
  void load();
});

refresh.addEventListener("click", () => void load());
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) void load();
});
setInterval(() => {
  if (!document.hidden && isConnected() && !loading) void load();
}, 5000);

setNotice("正在連接工作臺…");
