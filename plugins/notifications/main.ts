//! Routes approved Core v1 notification events and persists stream progress via the plugin database.

import { type EventEnvelope, type Plugin, type PluginContext } from "arbitern:plugin";
import { type Channel, channelsFrom, delay, deliver } from "./delivery.ts";

const TYPES = new Set([
  "card.threshold.triggered", "card.price_alert.triggered", "instrument.halted", "instrument.resumed", "market.data_anomaly",
  "selfcheck.completed",
]);
const SCHEMA = [
  "CREATE TABLE IF NOT EXISTS stream_progress (partition TEXT PRIMARY KEY, cursor TEXT NOT NULL)",
  "CREATE TABLE IF NOT EXISTS channel_status (key INTEGER PRIMARY KEY, channel TEXT NOT NULL UNIQUE, status TEXT)",
  `CREATE TABLE IF NOT EXISTS deliveries (
    channel_key INTEGER NOT NULL REFERENCES channel_status(key) ON DELETE CASCADE,
    event_id TEXT NOT NULL, PRIMARY KEY(channel_key, event_id)
  )`,
  "CREATE INDEX IF NOT EXISTS deliveries_by_channel ON deliveries(channel_key)",
  "CREATE TABLE IF NOT EXISTS stream_gaps (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, cursor TEXT)",
];
type Filter = { cards: string[]; symbols: string[]; selfCheck: boolean };
type Frame = EventEnvelope | { type: "checkpoint"; cursor: string } | { type: "resync_required" };
type Worker = { filter: Filter; channels: Channel[]; status: string };

function filters(channels: Channel[], ctx: PluginContext): Worker[] {
  const core = ctx.approval.core as { scopes?: string[]; grants?: { cardIds?: string[]; symbolKeys?: string[] } } | undefined;
  const scopes = core?.scopes ?? [];
  if (!scopes.includes("read:events")) return [];
  const cardIds = new Set(scopes.includes("read:cards") ? core?.grants?.cardIds : []);
  const symbolKeys = new Set(core?.grants?.symbolKeys);
  const cards = [...new Set(channels.flatMap((channel) => channel.cards))].filter((id) => cardIds.has(id)).sort();
  const symbols = [...new Set(channels.flatMap((channel) => channel.symbols))].filter((key) => symbolKeys.has(key)).sort();
  const selfCheck = scopes.includes("read:selfcheck") && channels.some((channel) => channel.selfChecks);
  const workers: Worker[] = [];
  for (let start = 0; start < cards.length + symbols.length; start += 64) {
    const filter = {
      cards: cards.slice(start, start + 64),
      symbols: symbols.slice(Math.max(0, start - cards.length), Math.max(0, start + 64 - cards.length)),
      selfCheck: false,
    };
    workers.push({
      filter,
      channels: channels.filter((channel) => channel.cards.some((id) => filter.cards.includes(id)) ||
        channel.symbols.some((key) => filter.symbols.includes(key))),
      status: "connecting",
    });
  }
  if (selfCheck) {
    const selfCheckChannels = channels.filter((channel) => channel.selfChecks);
    // Use a spare slot when possible. Channel configuration counts self-check
    // as a subject within the two-connection budget.
    const target = workers.findLast((worker) => worker.filter.cards.length + worker.filter.symbols.length < 64);
    if (target) {
      target.filter.selfCheck = true;
      for (const channel of selfCheckChannels) {
        if (!target.channels.some((entry) => entry.id === channel.id)) target.channels.push(channel);
      }
    } else {
      workers.push({
        filter: { cards: [], symbols: [], selfCheck: true },
        channels: selfCheckChannels,
        status: "connecting",
      });
    }
  }
  return workers;
}

function partitionFor(filter: Filter): string {
  // Keep the historical cursor key unchanged for card/symbol-only streams. The
  // self-check bit is part of the key only when it is actually selected.
  return filter.selfCheck
    ? JSON.stringify(filter)
    : JSON.stringify({ cards: filter.cards, symbols: filter.symbols });
}

const online = (host: string, ctx: PluginContext) =>
  Array.isArray(ctx.approval.net) && ctx.approval.net.includes(host);

let channels: Channel[] = [];
let workers: Worker[] = [];
let tasks: Promise<void>[] = [];
let stop = new AbortController();
let configurationInvalid = false;

const plugin: Plugin = {
  async onStart(ctx) {
    for (const sql of SCHEMA) await ctx.db.execute(sql, []);
    stop = new AbortController();
    configurationInvalid = false;
    try {
      channels = channelsFrom(ctx.settings.channels);
    } catch {
      channels = [];
      configurationInvalid = true;
    }
    if (!configurationInvalid) {
      const ids = channels.map((channel) => channel.id);
      await ctx.db.execute(
        `DELETE FROM channel_status WHERE channel NOT IN (${ids.map(() => "?").join(",")})`,
        ids,
      );
      for (const id of ids) {
        await ctx.db.execute("INSERT OR IGNORE INTO channel_status(channel) VALUES (?)", [id]);
      }
    }
    workers = filters(channels.filter((channel) => online(channel.host, ctx)), ctx);
    tasks = workers.map((worker) => consume(worker, ctx, stop.signal));
  },
  async onStop() {
    stop.abort();
    await Promise.allSettled(tasks);
  },
  operations: {
    async channels(_args, ctx) {
      const statuses = new Map((await ctx.db.query("SELECT channel, status FROM channel_status", []))
        .map(([id, status]) => [String(id), status as string | null]));
      const gaps = await ctx.db.query("SELECT at, cursor FROM stream_gaps ORDER BY id DESC LIMIT 30", []);
      return {
        configurationInvalid,
        channels: channels.map(({ id, name, kind, cards, symbols, selfChecks, host }) => {
          const streams = workers.filter((worker) => worker.channels.some((channel) => channel.id === id));
          const status = !online(host, ctx) ? "host_not_approved"
            : !(cards.length || symbols.length || selfChecks) ? "no_subjects"
            : !streams.length ? "subjects_not_approved"
            : streams.some((worker) => worker.status !== "listening") ? "reconnecting"
            : statuses.get(id) ?? "listening";
          return { id, name, kind, cards, symbols, selfChecks, status };
        }),
        gaps: gaps.map(([at, cursor]) => ({ at, cursor })),
      };
    },
    async "channel.test"(args, ctx) {
      const id = (args as { id?: unknown } | null)?.id;
      const channel = channels.find((entry) => entry.id === id);
      const status = !channel ? "unknown_channel" : !online(channel.host, ctx) ? "host_not_approved"
        : await deliver(channel, ["通知渠道測試", "Arbitern"], stop.signal, 1);
      return { ok: status === "delivered", status };
    },
  },
};
export default plugin;

async function consume(worker: Worker, ctx: PluginContext, signal: AbortSignal) {
  // Cursor keys are exact selectors, independent of channel ordering or membership.
  const partition = partitionFor(worker.filter);
  while (!signal.aborted) {
    try {
      await session(worker, partition, ctx, signal);
    } catch {
      if (!signal.aborted) ctx.log.warn("notifications_stream_interrupted");
    }
    worker.status = "connecting";
    await delay(500, signal);
  }
}

async function session(worker: Worker, partition: string, ctx: PluginContext, signal: AbortSignal) {
  const [[saved] = []] = await ctx.db.query("SELECT cursor FROM stream_progress WHERE partition = ?", [partition]);
  if (signal.aborted) return;
  let cursor = typeof saved === "string" ? saved : undefined;
  const socket = ctx.core.events.open({ ...worker.filter, cursor });
  for await (const frame of frames(socket, signal)) {
    if (signal.aborted) return;
    if (frame.type === "resync_required") {
      await ctx.db.transaction([
        { sql: "INSERT INTO stream_gaps(at, cursor) VALUES (?, ?)", params: [Date.now(), cursor ?? null] },
        { sql: "DELETE FROM stream_gaps WHERE id <= (SELECT id FROM stream_gaps ORDER BY id DESC LIMIT 1 OFFSET 100)", params: [] },
        { sql: "DELETE FROM stream_progress WHERE partition = ?", params: [partition] },
      ]);
      return;
    }
    if (!("cursor" in frame) || typeof frame.cursor !== "string") continue;
    worker.status = "listening";
    if ("subject" in frame && TYPES.has(frame.type)) {
      await processEvent(frame, worker, ctx, signal);
    }
    if (signal.aborted) return;
    await ctx.db.execute(
      "INSERT INTO stream_progress VALUES (?, ?) ON CONFLICT(partition) DO UPDATE SET cursor = excluded.cursor",
      [partition, frame.cursor],
    );
    cursor = frame.cursor;
  }
}

async function processEvent(event: EventEnvelope, worker: Worker, ctx: PluginContext, signal: AbortSignal) {
  const lines = event.notification_lines ?? selfCheckLines(event);
  if (!Array.isArray(lines) || !lines.length || !lines.every((line) => typeof line === "string" && line.length)) return;
  const { card_id, symbol, self_check } = event.subject;
  const targets = worker.channels.filter((channel) =>
    (event.type.startsWith("card.") && card_id && worker.filter.cards.includes(card_id) && channel.cards.includes(card_id)) ||
    ((event.type.startsWith("instrument.") || event.type === "market.data_anomaly") && symbol && worker.filter.symbols.includes(symbol) && channel.symbols.includes(symbol)) ||
    (event.type === "selfcheck.completed" && self_check === true && worker.filter.selfCheck && channel.selfChecks === true)
  );
  for (const channel of targets) {
    if (signal.aborted) return;
    const [[key, seen]] = await ctx.db.query(
      `SELECT key, EXISTS(SELECT 1 FROM deliveries WHERE channel_key = key AND event_id = ?)
       FROM channel_status WHERE channel = ?`,
      [event.id, channel.id],
    );
    if (seen || signal.aborted) continue;
    const status = await deliver(channel, lines, signal, 3);
    if (signal.aborted) return;
    await ctx.db.transaction([
      { sql: "INSERT INTO deliveries VALUES (?, ?)", params: [key, event.id] },
      { sql: `DELETE FROM deliveries WHERE channel_key = ? AND rowid <=
        (SELECT rowid FROM deliveries WHERE channel_key = ? ORDER BY rowid DESC LIMIT 1 OFFSET 4096)`,
        params: [key, key] },
      { sql: "UPDATE channel_status SET status = ? WHERE key = ?", params: [status, key] },
    ]);
  }
}

function selfCheckLines(event: EventEnvelope): string[] | undefined {
  if (event.type !== "selfcheck.completed" || event.subject.self_check !== true) return undefined;
  const runId = typeof event.data.run_id === "string" ? event.data.run_id : "unknown";
  const status = event.data.status === "pass" || event.data.status === "fail" ? event.data.status : "unknown";
  const failed = typeof event.data.failed_checks === "number" ? event.data.failed_checks : "unknown";
  const venues = Array.isArray(event.data.venues_failed)
    ? event.data.venues_failed.filter((venue): venue is string => typeof venue === "string").join(", ")
    : "";
  return [
    `自檢完成：${runId}`,
    `結果：${status}，失敗檢查：${failed}`,
    ...(venues ? [`失敗交易所：${venues}`] : []),
  ];
}

async function* frames(socket: WebSocket, signal: AbortSignal): AsyncGenerator<Frame> {
  const lifetime = new AbortController();
  let ended = false;
  const input = new ReadableStream<string>({
    start(controller) {
      const finish = (discard: boolean) => {
        if (ended) return;
        ended = true;
        if (discard) controller.error(new Error("event stream closed"));
        else controller.close();
      };
      socket.onmessage = ({ data }) => {
        if (ended) return;
        if (typeof data !== "string" || (controller.desiredSize ?? 0) <= 0) {
          finish(true);
          socket.close();
        } else controller.enqueue(data);
      };
      socket.onclose = () => finish(false);
      socket.onerror = () => finish(false);
      signal.addEventListener("abort", () => finish(true), { once: true, signal: lifetime.signal });
    },
    cancel() { ended = true; },
  }, { highWaterMark: 4098 });
  try {
    for await (const message of input) yield JSON.parse(message) as Frame;
  } finally {
    lifetime.abort();
    if (socket.readyState < WebSocket.CLOSING) socket.close();
  }
}
