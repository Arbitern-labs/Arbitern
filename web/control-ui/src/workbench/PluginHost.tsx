import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { arbiternMarketId } from "../ArbiternPanels";
import { getMinuteCandles, getOpportunityFeed } from "../api/control-api";
import type { AccountMarketType, Venue } from "../api/contracts";
import { currentLanguage, t } from "../i18n";
import { ConfirmDialog, type ConfirmRequest } from "./Chrome";

import { MONITOR_GROUPS_KEY, MONITOR_SELECTED_KEY } from "./monitorWatch";

const OPS = ["opportunities.read", "storage.get", "storage.set", "watch.add", "watch.status", "watch.open", "xsec.import", "xsec.candles"] as const;
type Operation = typeof OPS[number];
export interface PluginManifest {
  id: string;
  version: string;
  entry: string;
  title: string;
  capabilities: Operation[];
}

const record = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const operation = (value: unknown): value is Operation => OPS.some((op) => op === value);

function manifest(value: unknown): PluginManifest | null {
  if (!record(value) || Object.keys(value).length !== 5) return null;
  const { id, version, entry, title, capabilities } = value;
  if (typeof id !== "string" || !/^[a-z0-9-]{1,48}$/.test(id)
      || typeof version !== "string" || !/^\d+\.\d+\.\d+(?:-[a-z0-9.-]+)?$/i.test(version)
      || typeof title !== "string" || !title.trim() || title.length > 80
      || typeof entry !== "string" || !Array.isArray(capabilities) || !capabilities.every(operation)) return null;
  try {
    const url = new URL(entry);
    if (!(url.protocol === "https:" || url.protocol === "http:") || url.hostname === location.hostname
        || url.username || url.password || url.hash) return null;
    return { id, version, entry: url.href, title, capabilities };
  } catch { return null; }
}

export function usePluginRegistry(): PluginManifest[] {
  const [plugins, setPlugins] = useState<PluginManifest[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const response = await fetch("/plugins/registry.json", { cache: "no-store", signal: controller.signal });
        if (!response.ok) return;
        const entries: unknown = await response.json();
        if (!Array.isArray(entries) || controller.signal.aborted) return;
        const configured = new Map<string, PluginManifest>();
        for (const entry of entries) {
          const plugin = manifest(entry);
          if (plugin && !configured.has(plugin.id)) configured.set(plugin.id, plugin);
        }
        setPlugins([...configured.values()]);
      } catch { /* Missing or invalid registry leaves the workbench available. */ }
    })();
    return () => controller.abort();
  }, []);
  return plugins;
}

const STORAGE_BYTES = 16 * 1024;
function storage(id: string, op: "storage.get" | "storage.set", args: unknown): string | null {
  if (!record(args) || typeof args.key !== "string" || !/^[a-zA-Z0-9_.-]{1,64}$/.test(args.key)) throw new Error();
  const namespace = `arbitern.plugin.${id}`;
  const values = new Map<string, string>(JSON.parse(localStorage.getItem(namespace) ?? "[]"));
  if (op === "storage.get") return values.get(args.key) ?? null;
  if (typeof args.value !== "string" || args.value.length > STORAGE_BYTES) throw new Error();
  values.set(args.key, args.value);
  const encoded = JSON.stringify([...values]);
  if (new TextEncoder().encode(encoded).byteLength > STORAGE_BYTES) throw new Error();
  localStorage.setItem(namespace, encoded);
  return null;
}

export type PreparePluginWatch = (args: unknown, signal: AbortSignal, pluginId: string) => Promise<{
  body: string;
  commit: () => Promise<string>;
}>;

function importMonitorGroups(id: string) {
  if (id !== "xsec") throw new Error("Invalid plugin");
  const marker = "arbitern.plugin.xsec.legacy-imported";
  if (localStorage.getItem(marker)) return null;
  const groups: unknown = JSON.parse(localStorage.getItem(MONITOR_GROUPS_KEY) ?? "null");
  const selected: unknown = JSON.parse(localStorage.getItem(MONITOR_SELECTED_KEY) ?? "null");
  const legacy = Array.isArray(groups) ? { groups, selected } : null;
  if (legacy && !storage(id, "storage.get", { key: "groups" })) {
    storage(id, "storage.set", { key: "groups", value: JSON.stringify(legacy) });
  }
  localStorage.setItem(marker, "1");
  return legacy;
}

// Allow the next view to start its four reads while the previous view drains.
const XSEC_CANDLE_READS = 8;
const XSEC_CANDLE_WINDOW_MS = 7 * 86_400_000;

async function xsecCandles(args: unknown, signal: AbortSignal) {
  if (!record(args) || Object.keys(args).length !== 3) throw new Error("Invalid candle request");
  const { symbol, from, to } = args;
  if (typeof symbol !== "string" || symbol.length > 256 || typeof from !== "number" || typeof to !== "number"
      || !Number.isSafeInteger(from) || !Number.isSafeInteger(to)
      || from < 0 || to <= from || to - from > XSEC_CANDLE_WINDOW_MS) throw new Error("Invalid candle request");
  const [venue, product, ...instrument] = symbol.split(":");
  const pair = instrument.join(":");
  const market = arbiternMarketId(venue as Venue, product as AccountMarketType);
  if (!market || !pair) throw new Error("Invalid candle symbol");
  return getMinuteCandles(market, pair, from, to, AbortSignal.any([signal, AbortSignal.timeout(20_000)]), "5m");
}

export function PluginHost({ plugin, theme, prepareWatch, lookupWatch, openWatch }: {
  plugin: PluginManifest;
  theme: "dark" | "light";
  prepareWatch: PreparePluginWatch;
  lookupWatch: (args: unknown) => { id: string | null; baseline: number | null };
  openWatch: (id: string) => void;
}) {
  const [status, setStatus] = useState<"loading" | "ready" | "unavailable">("loading");
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const callbacks = useRef({ prepareWatch, lookupWatch, openWatch });
  callbacks.current = { prepareWatch, lookupWatch, openWatch };
  const lang = currentLanguage() === "en" ? "en" : "zh-Hans";
  const appearance = useRef({ theme, lang });
  appearance.current = { theme, lang };
  const publish = useRef<(data: object) => void>(() => undefined);
  useEffect(() => { publish.current({ type: "appearance", theme, lang }); }, [theme, lang]);
  const [nonce] = useState(() => Array.from(crypto.getRandomValues(new Uint32Array(4))).join("-"));
  const onLoad = useRef<() => void>(() => undefined);

  useLayoutEffect(() => {
    let connection: AbortController;
    let timeout: ReturnType<typeof setTimeout>;
    let port: MessagePort | undefined;
    let awaitingHello = false;
    let busy = false;
    const close = () => {
      clearTimeout(timeout);
      connection?.abort();
      port?.close();
      port = undefined;
      publish.current = () => undefined;
      awaitingHello = false;
      busy = false;
    };
    const fail = () => {
      close();
      setConfirm(null);
      setStatus("unavailable");
    };
    const start = () => {
      close();
      connection = new AbortController();
      setConfirm(null);
      setStatus("loading");
      timeout = setTimeout(fail, 5000);
    };
    onLoad.current = () => {
      start();
      awaitingHello = true;
      // The sandbox gives the frame an opaque origin. The probe carries no
      // nonce or authority, and only the configured frame knows its fragment.
      frame.current?.contentWindow?.postMessage({ type: "arbitern:probe", protocol: 1 }, "*");
    };
    const hello = (event: MessageEvent) => {
      const target = frame.current?.contentWindow;
      if (!awaitingHello || !target || event.source !== target || event.origin !== "null"
          || event.data?.type !== "arbitern:hello" || event.data.nonce !== nonce) return;

      awaitingHello = false;
      const { port1, port2 } = new MessageChannel();
      port = port1;
      const signal = connection.signal;
      let ready = false;
      let candleReads = 0;
      const disconnected = () => { if (!signal.aborted) fail(); };
      port1.onmessageerror = disconnected;
      port1.addEventListener("close", disconnected);
      port1.onmessage = async ({ data }) => {
        if (signal.aborted || !record(data)) return;
        if (data.type === "bye") { fail(); return; }
        if (!ready && data.type === "ack" && data.protocol === 1) {
          ready = true;
          publish.current = (data) => port1.postMessage(data);
          publish.current({ type: "appearance", ...appearance.current });
          clearTimeout(timeout);
          setStatus("ready");
          return;
        }
        const { id, op, args } = data;
        if (!ready || data.type !== "request" || typeof id !== "string" || id.length > 64) return;
        const send = (result: object) => {
          if (!signal.aborted) port1.postMessage({ id, ...result });
        };
        if (!operation(op) || !plugin.capabilities.includes(op)) {
          send({ ok: false, error: "operation_not_allowed" });
        } else if (op === "xsec.candles") {
          if (plugin.id !== "xsec") { send({ ok: false, error: "operation_not_allowed" }); return; }
          if (candleReads >= XSEC_CANDLE_READS) { send({ ok: false, error: "busy" }); return; }
          candleReads++;
          try {
            send({ ok: true, result: await xsecCandles(args, signal) });
          } catch {
            send({ ok: false, error: "request_failed" });
          } finally {
            candleReads--;
          }
        } else if (busy) {
          send({ ok: false, error: "busy" });
        } else {
          busy = true;
          try {
            let result: unknown;
            if (op === "opportunities.read") result = await getOpportunityFeed(signal);
            else if (op === "watch.add") {
              const watch = await callbacks.current.prepareWatch(args, signal, plugin.id);
              if (signal.aborted) return;
              const accepted = await new Promise<boolean>((resolve) => {
                const cancel = () => resolve(false);
                signal.addEventListener("abort", cancel, { once: true });
                const finish = (yes: boolean) => {
                  signal.removeEventListener("abort", cancel);
                  resolve(yes);
                };
                setConfirm({
                  title: t("加入自选"),
                  body: watch.body,
                  ok: t("确认加入自选"),
                  onOk: () => finish(true),
                  onCancel: () => finish(false),
                });
              });
              if (!accepted || signal.aborted) { send({ ok: false, error: "cancelled" }); return; }
              result = { opportunity_id: await watch.commit() };
            } else if (op === "watch.status") {
              if (!record(args) || Object.keys(args).length !== 1 || !Array.isArray(args.pairs)
                  || args.pairs.length < 1 || args.pairs.length > 56) throw new Error("Invalid pair batch");
              result = args.pairs.map((pair) => {
                const { id, baseline } = callbacks.current.lookupWatch(pair);
                return { watched: id !== null, baseline };
              });
            } else if (op === "watch.open") {
              const { id } = callbacks.current.lookupWatch(args);
              if (id === null) throw new Error("Watch unavailable");
              send({ ok: true, result: null });
              callbacks.current.openWatch(id);
              return;
            } else if (op === "xsec.import") {
              if (!record(args) || Object.keys(args).length !== 0) throw new Error("Invalid import request");
              result = importMonitorGroups(plugin.id);
            } else result = storage(plugin.id, op, args);
            send({ ok: true, result });
          } catch {
            send({ ok: false, error: "request_failed" });
          } finally {
            if (!signal.aborted) busy = false;
          }
        }
      };
      target.postMessage({ type: "arbitern:connect", protocol: 1, id: plugin.id, version: plugin.version, ...appearance.current }, "*", [port2]);
    };
    window.addEventListener("message", hello);
    window.addEventListener("pagehide", close);
    const resume = (event: PageTransitionEvent) => { if (event.persisted) onLoad.current(); };
    window.addEventListener("pageshow", resume);
    start();
    return () => {
      onLoad.current = () => undefined;
      window.removeEventListener("message", hello);
      window.removeEventListener("pagehide", close);
      window.removeEventListener("pageshow", resume);
      close();
    };
  }, [plugin, nonce]);

  return (
    <main className="wb-monitor">
      {status !== "ready" && <p role="status">{status === "loading" ? t("正在加载插件…") : t("插件暂不可用")}</p>}
      <iframe ref={frame} title={plugin.title} sandbox="allow-scripts"
        src={`${plugin.entry}#arbitern=${nonce}`} referrerPolicy="no-referrer" onLoad={() => onLoad.current()}
        style={status === "ready" ? undefined : { visibility: "hidden" }} />
      {confirm && <ConfirmDialog theme={theme} request={confirm} onClose={() => setConfirm(null)} />}
    </main>
  );
}
