//! Runtime-probe plugin used by supervisor and sandbox tests.
//!
//! Operations intentionally exercise the SDK boundary: normal JSON results, relative storage,
//! denied filesystem/network/Core access, bearer-bearing WebSocket construction, and failure
//! behaviour. This fixture is not a bundled production plugin and must not be registered.

import type { JsonValue, Plugin } from "arbitern:plugin";

const OUTSIDE_PATH = "../runtime-probe-outside.txt";

const plugin: Plugin = {
  async onStart({ db }) {
    await db.execute("CREATE TABLE IF NOT EXISTS probe (value TEXT)", []);
  },
  operations: {
    echo: (args) => args === undefined ? null : (args as JsonValue),
    "db.read": async (args, { db }) => {
      const { value } = objectArgs(args);
      await db.transaction([
        { sql: "DELETE FROM probe", params: [] },
        { sql: "INSERT INTO probe VALUES (?)", params: [value] },
      ]);
      return await db.query("SELECT value FROM probe WHERE value = ?", [value]);
    },
    "db.file.denied": async () => {
      for (const options of [{ read: true }, { write: true }]) {
        try {
          const file = await Deno.open("../plugin.sqlite3", options);
          file.close();
          return false;
        } catch (error) {
          if (!(error instanceof Deno.errors.NotCapable)) return false;
        }
      }
      return true;
    },
    settings: (_args, ctx) => ({
      label: ctx.settings.label ?? null,
      attempts: ctx.settings.attempts ?? null,
      enabled: ctx.settings.enabled ?? null,
      secretConfigured: typeof ctx.settings.secret === "string",
    }) as JsonValue,
    "storage.write": async (args, ctx) => {
      const { path, value } = objectArgs(args);
      await ctx.storage.set(path, value);
      return { path, value };
    },
    "storage.read": async (args, ctx) => {
      const { path } = objectArgs(args);
      return await ctx.storage.get(path);
    },
    "storage.list": async (_args, ctx) => await ctx.storage.list(),
    "storage.limit": async (_args, ctx) => {
      const max = 1024 * 1024;
      await ctx.storage.set("limit.bin", "x".repeat(max));
      try {
        await ctx.storage.set("over.bin", "x");
        return { denied: false };
      } catch {
        return { denied: true };
      } finally {
        await ctx.storage.remove("limit.bin");
      }
    },
    "read.denied": async (_args) => {
      try {
        await Deno.readTextFile(OUTSIDE_PATH);
        return { denied: false };
      } catch (error) {
        return { denied: error instanceof Deno.errors.NotCapable };
      }
    },
    "write.denied": async (_args) => {
      try {
        await Deno.writeTextFile(OUTSIDE_PATH, "probe");
        return { denied: false };
      } catch (error) {
        return { denied: error instanceof Deno.errors.NotCapable };
      }
    },
    "net.denied": async (_args) => {
      try {
        await fetch("https://example.invalid/");
        return { denied: false };
      } catch (error) {
        return { denied: error instanceof Deno.errors.NotCapable };
      }
    },
    "core.denied": async (_args, ctx) => {
      try {
        await ctx.core.catalog();
        return { denied: false };
      } catch {
        return { denied: true };
      }
    },
    "ws.auth": async (_args, ctx) => {
      let socket: WebSocket | undefined;
      try {
        socket = ctx.core.events.open({ symbols: ["okx:swap:BTC-USDT-SWAP"] });
        const active = socket;
        await new Promise<void>((resolve, reject) => {
          const timer = setTimeout(() => {
            active.close();
            reject(new Error("websocket open timeout"));
          }, 2_000);
          active.addEventListener("open", () => {
            clearTimeout(timer);
            resolve();
          }, { once: true });
          active.addEventListener("error", () => {
            clearTimeout(timer);
            reject(new Error("websocket open failed"));
          }, { once: true });
          active.addEventListener("close", () => {
            clearTimeout(timer);
            reject(new Error("websocket closed before open"));
          }, { once: true });
        });
        socket.close();
        return { opened: true };
      } catch {
        try { socket?.close(); } catch { /* failed sockets are already closed */ }
        return { opened: false };
      }
    },
    log: (_args, ctx) => {
      ctx.log.info("runtime_probe_log");
      return { logged: true };
    },
    crash: () => {
      Deno.exit(42);
      return null;
    },
    hang: async () => await new Promise<never>(() => undefined),
  },
};

export default plugin;

function objectArgs(value: unknown): { path: string; value: string } {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new TypeError("object args required");
  const path = (value as { path?: unknown }).path;
  const text = (value as { value?: unknown }).value;
  if (typeof path !== "string" || typeof text !== "string") throw new TypeError("path and value are required");
  return { path, value: text };
}
