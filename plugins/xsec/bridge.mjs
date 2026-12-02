// Supplies the shared monitor with sandbox RPC, plugin data and local group editing.
import { connectHost } from "./host.mjs";

const host = connectHost("xsec", "0.1.0");
const preset = [{
  id: "preset-memory", name: "存储芯片",
  members: ["MU", "SNDK", "SKHY", "WDC"].map((base_asset) => ({
    venue: "binance", market_type: "usdm_futures", kind: "contract",
    instrument: base_asset + "USDT", base_asset, quote_asset: "USDT",
  })),
}];

const symbol = (m) => `${m.venue}:${m.market_type}:${m.instrument}`;
const memberOf = ({ venue, market_type, kind, instrument, base_asset, quote_asset }) =>
  ({ venue, market_type, kind, instrument, base_asset, quote_asset });
const memberValid = (m) => m && ["venue", "market_type", "kind", "instrument"].every((key) => typeof m[key] === "string");
const groupValid = (g) => g && typeof g.id === "string" && typeof g.name === "string"
  && Array.isArray(g.members) && g.members.length >= 2 && g.members.length <= 8 && g.members.every(memberValid);

let queue = Promise.resolve();
function request(op, args) {
  const result = queue.then(() => host.hostRequest(op, args));
  queue = result.catch(() => undefined);
  return result;
}

function pluginData(path, query, signal) {
  const url = new URL("/api/" + path, location.href);
  url.search = query;
  return fetch(url, { credentials: "omit", cache: "no-store", signal });
}

function stored(raw, fallback) {
  try { return JSON.parse(raw) ?? fallback; } catch { return fallback; }
}

export async function startPlugin() {
  await new Promise((resolve) => host.connected.addEventListener("ready", resolve, { once: true }));
  await request("xsec.import", {}).catch(() => null);
  const previous = stored(await request("storage.get", { key: "groups" }).catch(() => null), {});
  const prefs = stored(await request("storage.get", { key: "prefs" }).catch(() => null), {});
  let groups = Array.isArray(previous.groups) ? previous.groups.filter(groupValid) : preset;
  let selected = previous.selected;
  let watched = {}, bases = {}, receive, watchSequence = 0;
  let active = false, watchPending = false, adding = false;
  const english = () => host.appearance?.lang === "en";
  const label = (zh, en) => english() ? en : zh;
  const venueLabel = (venue) => ({
    okx: "OKX", bitget: "Bitget", bybit: "Bybit", hyperliquid: "Hyperliquid", gate_cross_ex: "Gate CrossEx",
  })[venue] ?? (venue[0]?.toUpperCase() ?? "") + venue.slice(1);
  const state = () => ({
    type: "xsec:state", ...host.appearance, selected, watched, bases,
    groups: groups.map((g) => ({ ...g, name: g === preset[0] ? label(g.name, "Memory chips") : g.name,
      members: g.members.map((m) => ({ id: symbol(m), marketType: m.market_type, instrument: m.instrument,
        venue: m.venue, base: m.base_asset || m.instrument, venueLabel: venueLabel(m.venue),
        product: m.kind === "spot" ? label("现货", "Spot") : /[-_](\d{6}|\d{2}[A-Z]{3}\d{2})$/.test(m.instrument)
          ? label("交割", "Delivery") : label("永续", "Perpetual"),
      })),
    })),
  });
  const publish = () => receive?.(state());
  const set = (key, value) => request("storage.set", { key, value: JSON.stringify(value) });
  const saveGroups = () => set("groups", { groups, selected });

  async function syncWatches() {
    const sequence = ++watchSequence;
    const group = groups.find((g) => g.id === selected) ?? groups[0];
    if (!active || !group) return;
    const symbols = group.members.map(symbol);
    const pairs = symbols.flatMap((long) => symbols.filter((short) => short !== long).map((short) => ({ long, short })));
    const result = await request("watch.status", { pairs }).catch(() => null);
    if (sequence !== watchSequence || !result) return;
    const next = {}, baseline = {};
    result.forEach((row, i) => {
      if (!row.watched) return;
      const key = pairs[i].long + "|" + pairs[i].short;
      next[key] = key;
      if (row.baseline != null) baseline[key] = row.baseline;
    });
    if (JSON.stringify([next, baseline]) === JSON.stringify([watched, bases])) return;
    watched = next;
    bases = baseline;
    publish();
  }

  function editGroup(original) {
    const g = original ? { ...original, members: [...original.members] }
      : { id: "g-" + Array.from(crypto.getRandomValues(new Uint32Array(2)), (part) => part.toString(36)).join("-"), name: "", members: [] };
    const dialog = document.createElement("dialog");
    dialog.className = "plugin-group-editor";
    dialog.innerHTML = `<div class="plugin-editor-body">
      <h2></h2><label id="plugin-name-label" for="plugin-name"></label><input id="plugin-name" maxlength="80" required>
      <div id="plugin-members"></div><label id="plugin-search-label" for="plugin-search"></label>
      <input id="plugin-search" autocomplete="off"><div id="plugin-results"></div><p role="status"></p>
      <footer><button type="button" id="plugin-delete"></button><button type="button" id="plugin-cancel"></button>
      <button type="button" id="plugin-save"></button></footer>
    </div>`;
    const get = (id) => dialog.querySelector(id);
    const name = get("#plugin-name"), search = get("#plugin-search"), status = get("[role=status]");
    const save = get("#plugin-save"), remove = get("#plugin-delete");
    get("h2").textContent = original ? label("编辑监控组", "Edit group") : label("新建监控组", "New group");
    get("#plugin-name-label").textContent = label("组名", "Group name");
    get("#plugin-search-label").textContent = label("搜索品种", "Search markets");
    get("#plugin-cancel").textContent = label("取消", "Cancel");
    get("#plugin-cancel").onclick = () => dialog.close();
    remove.textContent = label("删除这个组", "Delete group");
    remove.hidden = !original;
    save.textContent = label("保存", "Save");
    name.value = g.name;
    let results = [], timer, searchRequest;
    const marketText = (m) => `${m.base_asset || m.instrument} · ${venueLabel(m.venue)} · ${m.market_type} · ${m.instrument}`;
    function draw() {
      const memberButton = (m, picked, toggle) => {
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = `${picked ? "−" : "+"} ${marketText(m)}`;
        button.disabled = !picked && g.members.length >= 8;
        button.onclick = () => { toggle(); draw(); };
        return button;
      };
      get("#plugin-members").replaceChildren(...g.members.map((m) => memberButton(m, true, () => {
        g.members = g.members.filter((item) => symbol(item) !== symbol(m));
      })));
      get("#plugin-results").replaceChildren(...results.filter((m) => !g.members.some((item) => symbol(item) === symbol(m)))
        .map((m) => memberButton(m, false, () => g.members.push(memberOf(m)))));
      save.disabled = g.members.length < 2 || !name.value.trim();
    }
    name.oninput = draw;
    search.oninput = () => {
      clearTimeout(timer);
      searchRequest?.abort();
      const q = search.value.trim();
      results = [];
      status.textContent = "";
      draw();
      if (!q) return;
      const controller = new AbortController();
      searchRequest = controller;
      timer = setTimeout(async () => {
        try {
          const response = await pluginData("catalog", new URLSearchParams({ q }), controller.signal);
          if (!response.ok) throw new Error();
          const rows = await response.json();
          if (controller.signal.aborted) return;
          results = rows;
          if (!rows.length) status.textContent = label("没有找到品种", "No markets found");
        } catch {
          if (controller.signal.aborted) return;
          status.textContent = label("品种目录暂不可用", "Market catalog unavailable");
        }
        draw();
      }, 200);
    };
    async function commit(next, id) {
      save.disabled = true;
      remove.disabled = true;
      try {
        await set("groups", { groups: next, selected: id });
        groups = next;
        selected = id;
        dialog.close();
        publish();
        void syncWatches();
      } catch {
        status.textContent = label("无法保存监控组", "Could not save groups");
        remove.disabled = false;
        draw();
      }
    }
    remove.onclick = () => void commit(groups.filter((item) => item.id !== g.id), null);
    save.onclick = () => {
      if (save.disabled) return;
      g.name = name.value.trim();
      void commit(original ? groups.map((item) => item.id === g.id ? g : item) : [...groups, g], g.id);
    };
    dialog.addEventListener("close", () => { clearTimeout(timer); searchRequest?.abort(); dialog.remove(); });
    document.body.append(dialog);
    draw();
    dialog.showModal();
  }

  host.connected.addEventListener("appearance", publish);
  host.connected.addEventListener("ready", () => { publish(); void syncWatches(); });
  setInterval(async () => {
    if (document.hidden || watchPending || adding) return;
    watchPending = true;
    try { await syncWatches(); } finally { watchPending = false; }
  }, 3000);

  return {
    data: pluginData,
    candles: (symbol, from, to) => host.hostRequest("xsec.candles", { symbol, from, to }),
    store: {
      get: (key) => prefs[key] ?? null,
      set(key, value) {
        if (prefs[key] === value) return;
        prefs[key] = value;
        void set("prefs", prefs).catch(() => {});
      },
    },
    onMessage(handler) { receive = handler; },
    setActive(value) {
      if (active === value) return;
      active = value;
      void syncWatches();
    },
    async send({ type, id, cheap, rich, anchorRatio }) {
      if (type === "xsec:ready") { publish(); void syncWatches(); }
      else if (type === "xsec:select") {
        selected = id;
        publish();
        void saveGroups().catch(() => {});
        void syncWatches();
      } else if (type === "xsec:edit") editGroup(groups.find((g) => g.id === id));
      else if (type === "xsec:new") editGroup();
      else if (type === "xsec:open") {
        await request("watch.open", { long: cheap, short: rich }).catch(() => null);
      } else if (type === "xsec:add-watch") {
        adding = true;
        try {
          await request("watch.add", { long: cheap, short: rich, anchorRatio });
          receive({ type: "xsec:watch-result", ok: true, message: label("已加入自选", "Added to watchlist") });
          void syncWatches();
        } catch (error) {
          const cancelled = error.message === "cancelled";
          receive({ type: "xsec:watch-result", ok: cancelled, message: cancelled
            ? label("已取消", "Cancelled") : label("加入自选失败", "Could not add to watchlist") });
        } finally { adding = false; }
      }
    },
  };
}
