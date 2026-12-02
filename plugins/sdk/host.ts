//! Trusted launcher runtime for one sandboxed plugin process.
//!
//! The generated launcher imports this module and a plugin's `main.ts`, then calls `run(plugin)`.
//! This module owns the newline-delimited stdin/stdout protocol, process lifecycle, bounded
//! relative storage, database requests, and construction of the SDK context. Core executes SQL
//! and serves market history; this module only handles the plugin side of those interfaces.

import {
  CoreClient,
  isJsonValue,
  type JsonValue,
  type Plugin,
  type PluginContext,
  type PluginDatabase,
  type PluginLogger,
  type PluginOperation,
  type PluginSettings,
  type PluginStorage,
} from "./plugin.ts";

export const MAX_FRAME_BYTES = 65_536;
export const MAX_STORAGE_BYTES = 1024 * 1024;
const MAX_LOG_EVENT_CHARS = 256;
const MAX_PATH_CHARS = 240;
const MAX_PENDING_CONSOLE_LOGS = 32;
const MAX_QUEUED_LOGS = 32;
const MAX_QUEUED_EVENTS = 32;
const EVENT_DEADLINE_MS = 5000;

type JsonObject = { [key: string]: JsonValue };
type InputFrame = { [key: string]: unknown };
type OutputFrame = JsonObject;

interface StartFrame extends InputFrame {
  type: "start";
  baseUrl: string;
  bearer: string;
  settings?: JsonObject;
  approval?: JsonObject;
}

const pendingConsoleLogs: Array<{ level: LogLevel; event: string }> = [];
let consoleCaptureInstalled = false;

type LogLevel = "debug" | "info" | "warn" | "error";

/**
 * Importing the trusted host before importing an untrusted plugin keeps console output from
 * corrupting the supervisor protocol during plugin module evaluation. Direct writes to
 * `Deno.stdout` remain outside the SDK contract and are rejected by package review.
 */
function installConsoleCapture(): void {
  if (consoleCaptureInstalled) return;
  consoleCaptureInstalled = true;
  for (const level of ["debug", "info", "log", "warn", "error"] as const) {
    const mapped: LogLevel = level === "log" ? "info" : level;
    console[level] = (...args: unknown[]) => {
      if (pendingConsoleLogs.length < MAX_PENDING_CONSOLE_LOGS) {
        pendingConsoleLogs.push({ level: mapped, event: sanitizeLogEvent(args.map(stringifyLogArg).join(" ")) });
      }
    };
  }
}

installConsoleCapture();

/**
 * Run one plugin until the supervisor sends `stop` or stdin closes.
 *
 * The first frame must be `start`. Successful boot emits exactly one `ready` frame. After that,
 * health probes and panel operations are handled sequentially, so a plugin operation cannot race
 * another operation or reorder protocol replies.
 */
export async function run(plugin: Plugin): Promise<void> {
  const output = new OutputWriter();
  const frames = readFrames();
  const first = await frames.next();
  if (first.done || !isStartFrame(first.value)) {
    await output.log("error", "invalid_start_frame");
    Deno.exitCode = 1;
    return;
  }

  const start = first.value;
  const settings = freezeSettings(start.settings ?? {});
  const storage = new BoundedStorage(Deno.cwd());
  const database = new DatabasePipe(output);
  let readingCommands = true;
  const commands = new ReadableStream<unknown>({
    start(controller) {
      void (async () => {
        try {
          for await (const frame of frames) {
            if (database.receive(frame)) continue;
            if ((controller.desiredSize ?? 0) < -1) throw new Error("too many supervisor commands");
            if (readingCommands) controller.enqueue(frame);
          }
          if (readingCommands) controller.close();
        } catch (error) {
          if (readingCommands) controller.error(error);
        } finally {
          database.close();
        }
      })();
    },
    cancel() { readingCommands = false; },
  });
  const logger = new RuntimeLogger(output);
  const context: PluginContext = Object.freeze({
    core: new CoreClient(start.baseUrl, start.bearer),
    settings,
    approval: freezeSettings(start.approval ?? {}),
    storage,
    db: database.client,
    log: logger,
  });

  await flushPendingConsoleLogs(output);
  try {
    await plugin.onStart?.(context);
  } catch {
    await output.log("error", "plugin_start_failed");
    await output.flush();
    Deno.stdin.close();
    Deno.exitCode = 1;
    return;
  }
  await output.frame({ type: "ready" });
  const eventStream = plugin.onEvent && plugin.events
    ? consumeEvents(plugin, context, output)
    : undefined;

  for await (const frame of commands) {
    if (!isObject(frame) || typeof frame.type !== "string") {
      await output.log("warn", "invalid_frame");
      continue;
    }
    if (frame.type === "ping") {
      await output.frame({ type: "pong" });
      continue;
    }
    if (frame.type === "panel") {
      await handlePanel(plugin, context, frame, output);
      continue;
    }
    if (frame.type === "stop") {
      await eventStream?.stop();
      try {
        await plugin.onStop?.(context);
      } catch {
        await output.log("warn", "plugin_stop_failed");
      }
      await output.flush();
      Deno.stdin.close();
      return;
    }
    await output.log("warn", "unknown_frame");
  }

  try {
    await eventStream?.stop();
    await plugin.onStop?.(context);
  } catch {
    await output.log("warn", "plugin_stop_failed");
  }
  await output.flush();
}

function consumeEvents(
  plugin: Plugin,
  context: PluginContext,
  output: OutputWriter,
): { stop(): Promise<void> } {
  const socket = context.core.events.open(plugin.events ?? {});
  let sequence = Promise.resolve();
  let queued = 0;
  let closing = false;
  const finish = () => { closing = true; };
  addWebSocketListener(socket, "close", finish);
  addWebSocketListener(socket, "error", finish);
  addWebSocketListener(socket, "message", (event) => {
    if (closing) return;
    if (queued >= MAX_QUEUED_EVENTS) Deno.exit(1);
    queued += 1;
    sequence = sequence.then(async () => {
      if (closing) return;
      const deadline = setTimeout(() => Deno.exit(1), EVENT_DEADLINE_MS);
      try {
        const frame = JSON.parse(await websocketMessageText(event.data));
        if (!isJsonValue(frame) || !isObject(frame)) return;
        if (frame.type === "resync_required") {
          await output.log("warn", "core_events_resync_required");
          return;
        }
        if (frame.type !== "checkpoint") await plugin.onEvent?.(frame, context);
      } catch {
        await output.log("warn", "plugin_event_failed");
      } finally {
        clearTimeout(deadline);
      }
    }).finally(() => { queued -= 1; });
  });
  return {
    async stop() {
      finish();
      socket.close();
      await sequence;
    },
  };
}

async function handlePanel(
  plugin: Plugin,
  context: PluginContext,
  frame: InputFrame,
  output: OutputWriter,
): Promise<void> {
  const op = typeof frame.op === "string" ? frame.op : "";
  const operations = plugin.operations ?? plugin.panel ?? plugin.routes ?? {};
  const operation = operations[op] as PluginOperation | undefined;
  if (!operation) {
    await output.frame({ type: "result", ok: false, result: { code: "operation_not_found" } });
    return;
  }
  try {
    const result = await operation(frame.args, context);
    if (!isJsonValue(result)) {
      await output.frame({ type: "result", ok: false, result: { code: "invalid_result" } });
      return;
    }
    const response = { type: "result", ok: true, result } satisfies OutputFrame;
    if (!output.fits(response)) {
      await output.frame({ type: "result", ok: false, result: { code: "result_too_large" } });
      return;
    }
    await output.frame(response);
  } catch {
    await output.frame({ type: "result", ok: false, result: { code: "operation_failed" } });
  }
}

function isStartFrame(value: unknown): value is StartFrame {
  return isObject(value)
    && value.type === "start"
    && typeof value.baseUrl === "string"
    && typeof value.bearer === "string"
    && (value.settings === undefined || isJsonObject(value.settings))
    && (value.approval === undefined || isJsonObject(value.approval));
}

function isObject(value: unknown): value is InputFrame {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isJsonObject(value: unknown): value is JsonObject {
  return isObject(value) && Object.values(value).every(isJsonValue);
}

function freezeSettings(settings: JsonObject): PluginSettings {
  const copy = structuredClone(settings) as Record<string, JsonValue>;
  return Object.freeze(copy);
}

class RuntimeLogger implements PluginLogger {
  readonly #output: OutputWriter;

  constructor(output: OutputWriter) {
    this.#output = output;
  }

  debug(event: string): void { void this.#output.log("debug", event); }
  info(event: string): void { void this.#output.log("info", event); }
  warn(event: string): void { void this.#output.log("warn", event); }
  error(event: string): void { void this.#output.log("error", event); }
}

class DatabasePipe {
  #output: OutputWriter;
  #nextId = 0;
  #closed = false;
  #pending = new Map<number, { resolve(value: JsonValue): void; reject(error: Error): void }>();

  constructor(output: OutputWriter) { this.#output = output; }

  readonly client: PluginDatabase = {
    query: (sql, params) => this.request({ method: "query", statement: { sql, params: [...params] } }),
    execute: (sql, params) => this.request({ method: "execute", statement: { sql, params: [...params] } }),
    transaction: (statements) => this.request({
      method: "transaction",
      statements: statements.map(({ sql, params }) => ({ sql, params: [...params] })),
    }),
  };

  private async request<T>(request: JsonObject): Promise<T> {
    if (this.#closed || this.#pending.size >= 8) throw new Error("plugin database pipe unavailable");
    if (!isJsonValue(request)) throw new TypeError("invalid database request");
    const id = ++this.#nextId;
    const frame = { type: "db", id, request };
    if (!this.#output.fits(frame)) throw new Error("plugin database request too large");
    const result = await new Promise<JsonValue>((resolve, reject) => {
      this.#pending.set(id, { resolve, reject });
      void this.#output.frame(frame).catch((error) => {
        this.#pending.delete(id);
        reject(error);
      });
    });
    return result as T;
  }

  receive(frame: unknown): boolean {
    if (!isObject(frame) || frame.type !== "db_result") return false;
    if (typeof frame.id === "number") {
      const pending = this.#pending.get(frame.id);
      this.#pending.delete(frame.id);
      if (typeof frame.error === "string") pending?.reject(new Error(frame.error));
      else if (isJsonValue(frame.result)) pending?.resolve(frame.result);
      else pending?.reject(new Error("invalid plugin database response"));
    }
    return true;
  }

  close(): void {
    this.#closed = true;
    for (const pending of this.#pending.values()) pending.reject(new Error("plugin database pipe closed"));
    this.#pending.clear();
  }
}

class OutputWriter {
  #tail = Promise.resolve();
  #queuedLogs = 0;

  fits(frame: OutputFrame): boolean {
    return frameBytes(frame).byteLength <= MAX_FRAME_BYTES;
  }

  frame(frame: OutputFrame): Promise<void> {
    const bytes = frameBytes(frame);
    if (bytes.byteLength > MAX_FRAME_BYTES) {
      return this.log("error", "frame_too_large");
    }
    this.#tail = this.#tail.then(() => writeAll(Deno.stdout, bytes));
    return this.#tail;
  }

  log(level: LogLevel, event: string): Promise<void> {
    if (this.#queuedLogs >= MAX_QUEUED_LOGS) return Promise.resolve();
    this.#queuedLogs += 1;
    return this.frame({ type: "log", level, event: sanitizeLogEvent(event) })
      .finally(() => { this.#queuedLogs -= 1; });
  }

  flush(): Promise<void> { return this.#tail; }
}

async function flushPendingConsoleLogs(output: OutputWriter): Promise<void> {
  for (const entry of pendingConsoleLogs.splice(0)) await output.log(entry.level, entry.event);
}

function frameBytes(frame: OutputFrame): Uint8Array {
  let encoded: string;
  try {
    encoded = JSON.stringify(frame);
  } catch {
    encoded = JSON.stringify({ type: "log", level: "error", event: "frame_encoding_failed" });
  }
  return new TextEncoder().encode(`${encoded}\n`);
}

async function writeAll(writer: { write(data: Uint8Array): Promise<number> }, bytes: Uint8Array): Promise<void> {
  let offset = 0;
  while (offset < bytes.byteLength) {
    const written = await writer.write(bytes.subarray(offset));
    if (!written) throw new Error("stdout closed");
    offset += written;
  }
}

async function* readFrames(): AsyncGenerator<unknown> {
  const input = Deno.stdin;
  const chunk = new Uint8Array(8_192);
  let buffer: Uint8Array<ArrayBufferLike> = new Uint8Array(0);
  while (true) {
    const read = await input.read(chunk);
    if (read === null) break;
    if (read === 0) continue;
    buffer = concatBytes(buffer, chunk.subarray(0, read));
    let newline = indexOfByte(buffer, 0x0a);
    while (newline >= 0) {
      const line = buffer.subarray(0, newline);
      if (line.byteLength > MAX_FRAME_BYTES - 1) throw new Error("input frame too large");
      buffer = buffer.slice(newline + 1);
      yield parseFrame(line);
      newline = indexOfByte(buffer, 0x0a);
    }
    if (buffer.byteLength >= MAX_FRAME_BYTES) throw new Error("input frame too large");
  }
  if (buffer.byteLength) {
    if (buffer.byteLength >= MAX_FRAME_BYTES) throw new Error("input frame too large");
    yield parseFrame(buffer);
  }
}

function parseFrame(bytes: Uint8Array): unknown {
  const text = new TextDecoder().decode(bytes).replace(/\r$/, "");
  return JSON.parse(text);
}

function concatBytes(left: Uint8Array, right: Uint8Array): Uint8Array {
  const result = new Uint8Array(left.byteLength + right.byteLength);
  result.set(left);
  result.set(right, left.byteLength);
  return result;
}

function indexOfByte(bytes: Uint8Array, value: number): number {
  for (let index = 0; index < bytes.byteLength; index += 1) if (bytes[index] === value) return index;
  return -1;
}

function stringifyLogArg(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean" || value === null) return String(value);
  return "[object]";
}

function addWebSocketListener<T extends keyof WebSocketEventMap>(
  socket: WebSocket,
  type: T,
  listener: (event: WebSocketEventMap[T]) => void,
): void {
  socket.addEventListener(type, listener as EventListener);
}

async function websocketMessageText(data: string | Blob): Promise<string> {
  return typeof data === "string" ? data : await data.text();
}

function sanitizeLogEvent(value: unknown): string {
  const text = typeof value === "string" ? value : "event";
  return text
    .replace(/[\u0000-\u001f\u007f\u2028\u2029]/g, " ")
    .replace(/(bearer|token|secret|password|api[_-]?key)\s*[:=]\s*[^\s,;]+/gi, "$1:[redacted]")
    .replace(/https?:\/\/[^\s]+/gi, "[url]")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, MAX_LOG_EVENT_CHARS) || "event";
}

class BoundedStorage implements PluginStorage {
  readonly #root: string;
  #mutations = Promise.resolve();

  constructor(root: string) {
    this.#root = root;
  }

  async read(path: string): Promise<Uint8Array> {
    const target = this.resolve(path);
    if (await fileSize(target) > MAX_STORAGE_BYTES) throw new StorageLimitError();
    return await Deno.readFile(target);
  }

  async write(path: string, data: Uint8Array | string): Promise<void> {
    const relative = validateRelativePath(path);
    const bytes = typeof data === "string" ? new TextEncoder().encode(data) : new Uint8Array(data);
    if (bytes.byteLength > MAX_STORAGE_BYTES) throw new StorageLimitError();
    const target = this.resolve(relative);
    await this.mutate(async () => {
      await Deno.mkdir(dirname(target), { recursive: true });
      const previous = await fileSize(target);
      const total = await directorySize(this.#root);
      if (total - previous + bytes.byteLength > MAX_STORAGE_BYTES) throw new StorageLimitError();
      await Deno.writeFile(target, bytes, { create: true });
    });
  }

  async get(path: string): Promise<string | null> {
    try {
      return new TextDecoder().decode(await this.read(path));
    } catch (error) {
      if (error instanceof Deno.errors.NotFound) return null;
      throw error;
    }
  }

  async set(path: string, value: string): Promise<void> {
    await this.write(path, value);
  }

  async remove(path: string): Promise<void> {
    const target = this.resolve(path);
    await this.mutate(async () => {
      try {
        await Deno.remove(target);
      } catch (error) {
        if (!(error instanceof Deno.errors.NotFound)) throw error;
      }
    });
  }

  async list(path = ""): Promise<string[]> {
    const relative = path ? validateRelativePath(path) : "";
    const root = relative ? this.resolve(relative) : this.#root;
    const result: string[] = [];
    await listFiles(root, relative, result);
    return result;
  }

  private mutate(operation: () => Promise<void>): Promise<void> {
    const pending = this.#mutations.then(operation);
    this.#mutations = pending.catch(() => undefined);
    return pending;
  }

  private resolve(path: string): string {
    const relative = validateRelativePath(path);
    return `${this.#root}/${relative}`;
  }
}

class StorageLimitError extends Error {
  constructor() {
    super("plugin storage limit exceeded");
    this.name = "StorageLimitError";
  }
}

function validateRelativePath(path: string): string {
  if (typeof path !== "string" || path.length === 0 || path.length > MAX_PATH_CHARS || path.includes("\0")) {
    throw new TypeError("storage path must be a non-empty relative path");
  }
  const normalized = path.replaceAll("\\", "/");
  if (normalized.startsWith("/") || normalized.split("/").some((part) => part === ".." || part === "" || part === ".")) {
    throw new TypeError("storage path must stay below the plugin data directory");
  }
  return normalized;
}

function dirname(path: string): string {
  const index = path.lastIndexOf("/");
  return index < 0 ? "." : path.slice(0, index);
}

async function fileSize(path: string): Promise<number> {
  try {
    const info = await Deno.stat(path);
    return info.isFile ? info.size : 0;
  } catch (error) {
    if (error instanceof Deno.errors.NotFound) return 0;
    throw error;
  }
}

async function directorySize(path: string): Promise<number> {
  let total = 0;
  try {
    for await (const entry of Deno.readDir(path)) {
      const child = `${path}/${entry.name}`;
      if (entry.isFile) total += (await Deno.stat(child)).size;
      else if (entry.isDirectory) total += await directorySize(child);
    }
  } catch (error) {
    if (!(error instanceof Deno.errors.NotFound)) throw error;
  }
  return total;
}

async function listFiles(root: string, prefix: string, output: string[]): Promise<void> {
  try {
    for await (const entry of Deno.readDir(root)) {
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      const child = `${root}/${entry.name}`;
      if (entry.isFile) output.push(relative);
      else if (entry.isDirectory) await listFiles(child, relative, output);
    }
  } catch (error) {
    if (!(error instanceof Deno.errors.NotFound)) throw error;
  }
}
