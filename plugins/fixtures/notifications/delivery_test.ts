import { DatabaseSync } from "node:sqlite";
import { CoreClient, type JsonPrimitive, type PluginContext, type PluginDatabase } from "arbitern:plugin";
import plugin from "../../notifications/main.ts";

function equal(actual: unknown, expected: unknown) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`expected ${JSON.stringify(expected)}, received ${JSON.stringify(actual)}`);
  }
}

async function until(check: () => boolean) {
  const deadline = Date.now() + 5000;
  while (!check()) {
    if (Date.now() >= deadline) throw new Error("timed out waiting for notification");
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

Deno.test("approved channels, replay and dedup, event coverage, retry and gap recovery", async () => {
  const store = new DatabaseSync(":memory:");
  const bindings = (params: readonly JsonPrimitive[]) => params.map((value) =>
    typeof value === "boolean" ? Number(value) : value);
  const db: PluginDatabase = {
    query: async (sql, params) => store.prepare(sql).all(...bindings(params)).map((row) => Object.values(row) as JsonPrimitive[]),
    execute: async (sql, params) => ({ changes: Number(store.prepare(sql).run(...bindings(params)).changes) }),
    async transaction(statements) {
      store.exec("BEGIN");
      try {
        const results = [];
        for (const { sql, params } of statements) results.push(await db.execute(sql, params));
        store.exec("COMMIT");
        return results;
      } catch (error) {
        store.exec("ROLLBACK");
        throw error;
      }
    },
  };
  const card = "test-card";
  const a = "okx:swap:BTC-USDT-SWAP";
  const b = "okx:swap:ETH-USDT-SWAP";
  const denied = "okx:swap:XRP-USDT-SWAP";
  const subjects = [{ card_id: card }, { card_id: card }, { symbol: a }, { symbol: b },
    { symbol: a }, { symbol: b }, { symbol: denied }];
  const types = ["card.threshold.triggered", "card.price_alert.triggered", "instrument.halted",
    "instrument.halted", "instrument.resumed", "instrument.resumed", "instrument.halted"];
  const events = types.map((type, i) => ({
    type, id: `id-${i + 1}`, cursor: String(i + 1), subject: subjects[i], notification_lines: [`alert ${i + 1}`, "details"],
  }));
  const connections: { socket: WebSocket; cursor: string | null }[] = [];
  const deliveries: { path: string; body: Record<string, unknown> }[] = [];
  let larkFailures = 1;
  const server = Deno.serve({ hostname: "127.0.0.1", port: 0, onListen() {} }, async (request) => {
    const url = new URL(request.url);
    if (url.pathname === "/api/core/v1/events/stream") {
      if (request.headers.get("authorization") !== "Bearer fixture" ||
        url.searchParams.getAll("card_id").join(",") !== card ||
        url.searchParams.getAll("symbol").join(",") !== [a, b].join(",")) {
        return new Response(null, { status: 403 });
      }
      const { socket, response } = Deno.upgradeWebSocket(request);
      socket.onopen = () => connections.push({ socket, cursor: url.searchParams.get("cursor") });
      return response;
    }
    const body = await request.json();
    deliveries.push({ path: url.pathname, body });
    if (url.pathname === "/lark" && larkFailures > 0) {
      larkFailures--;
      return new Response(null, { status: 503 });
    }
    return Response.json(url.pathname === "/lark" ? { code: 0 }
      : url.pathname === "/bark" ? { code: 200 } : { ok: true });
  });
  const host = `${server.addr.hostname}:${server.addr.port}`;
  const origin = `http://${host}`;
  const make = (kind: string, cards: string[], symbols: string[]) => ({
    id: kind, name: kind, kind, cards, symbols, url: `${origin}/${kind}?secret=fixture`, chatId: "fixture-chat",
  });
  const ctx = {
    db,
    core: new CoreClient(origin, "fixture"),
    settings: { channels: JSON.stringify([
      make("lark", [card], [a]), make("bark", [], [b]), make("telegram", [card], [a, b, denied]),
      { ...make("lark", [card], []), id: "blocked", url: "http://127.0.0.1:1/private" },
    ]) },
    approval: { net: [host], core: { scopes: ["read:events", "read:cards"], grants: { cardIds: [card], symbolKeys: [a, b] } } },
    log: { warn() {} },
  } as unknown as PluginContext;
  const checkpoint = (connection: number, cursor: string) =>
    connections[connection].socket.send(JSON.stringify({ type: "checkpoint", cursor }));
  const saved = () => store.prepare("SELECT cursor FROM stream_progress").get()?.cursor;
  const send = (connection: number, input: unknown) => connections[connection].socket.send(JSON.stringify(input));
  try {
    await plugin.onStart!(ctx);
    await until(() => connections.length === 1);
    checkpoint(0, "0");
    await until(() => saved() === "0");
    for (const event of events.slice(0, 4)) send(0, event);
    await until(() => saved() === "4");
    // Disconnect, then return the last frame again before replaying missed events.
    connections[0].socket.close();
    await until(() => connections.length === 2);
    equal(connections[1].cursor, "4");
    for (const event of events.slice(3)) send(1, event);
    await until(() => saved() === "7");
    equal(deliveries.filter(({ path }) => path === "/lark").map(({ body }) => body.content),
      [1, 1, 2, 3, 5].map((id) => ({ text: `alert ${id}\ndetails` })));
    equal(deliveries.filter(({ path }) => path === "/bark").map(({ body }) => body),
      [4, 6].map((id) => ({ title: `alert ${id}`, body: "details" })));
    equal(deliveries.filter(({ path }) => path === "/telegram").map(({ body }) => body),
      [1, 2, 3, 4, 5, 6].map((id) => ({ chat_id: "fixture-chat", text: `alert ${id}\ndetails` })));
    send(1, { type: "resync_required" });
    await until(() => connections.length === 3);
    equal(connections[2].cursor, null);
    checkpoint(2, "new");
    await until(() => saved() === "new");
    const panel = await plugin.operations!.channels(null, ctx) as Record<string, unknown>;
    equal((panel.gaps as { cursor: string }[]).map(({ cursor }) => cursor), ["7"]);
    equal(JSON.stringify(panel).includes("secret=fixture"), false);
    equal(await plugin.operations!["channel.test"]({ id: "blocked" }, ctx), { ok: false, status: "host_not_approved" });
    equal(await plugin.operations!["channel.test"]({ id: "lark" }, ctx), { ok: true, status: "delivered" });

    await plugin.onStop!(ctx);
    await plugin.onStart!(ctx);
    await until(() => connections.length === 4);
    equal(connections[3].cursor, "new");
    larkFailures = 10;
    send(3, { ...events[0], id: "retry-limit", cursor: "after-failure" });
    await until(() => saved() === "after-failure");
    equal(larkFailures, 7);
    const afterFailure = await plugin.operations!.channels(null, ctx) as Record<string, unknown>;
    equal((afterFailure.channels as { id: string; status: string }[]).find(({ id }) => id === "lark")?.status, "failed");
  } finally {
    await plugin.onStop!(ctx);
    for (const { socket } of connections) if (socket.readyState === WebSocket.OPEN) socket.close();
    await server.shutdown();
    store.close();
  }
});
