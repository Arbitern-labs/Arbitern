//! Converts Core notification lines to channel requests. Only the delivery worker sees URLs.

export type Channel = {
  id: string;
  name: string;
  kind: "lark" | "bark" | "telegram";
  cards: string[];
  symbols: string[];
  /** Opt in to the process-wide self-check completion stream. */
  selfChecks?: boolean;
  url: string;
  chatId?: string;
  host: string;
};

export function channelsFrom(value: unknown): Channel[] {
  if (value === undefined) return [];
  if (typeof value !== "string") throw new Error("invalid channel settings");
  const rows: unknown = JSON.parse(value);
  if (!Array.isArray(rows) || rows.length > 16) throw new Error("invalid channel settings");
  const ids = new Set<string>();
  return rows.map((row: Channel) => {
    if (!row || typeof row.id !== "string" || !/^[a-z0-9_-]{1,48}$/.test(row.id) || ids.has(row.id) ||
      typeof row.name !== "string" || !row.name.trim() || row.name.length > 80 ||
      !["lark", "bark", "telegram"].includes(row.kind) || !validSubjects(row.cards) ||
      !validSubjects(row.symbols) || (row.selfChecks !== undefined && typeof row.selfChecks !== "boolean") ||
      (row.kind === "telegram" &&
        (typeof row.chatId !== "string" || !row.chatId.trim()))) {
      throw new Error("invalid channel settings");
    }
    const url = new URL(row.url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.hash) {
      throw new Error("invalid channel endpoint");
    }
    ids.add(row.id);
    return {
      ...row,
      selfChecks: row.selfChecks === true,
      host: `${url.hostname}:${url.port || (url.protocol === "https:" ? 443 : 80)}`,
    };
  });
}

function validSubjects(values: unknown): values is string[] {
  return Array.isArray(values) && values.every((value) => typeof value === "string" && value.length > 0);
}

export async function deliver(channel: Channel, lines: string[], signal: AbortSignal, attempts: number) {
  const text = lines.join("\n");
  const body = JSON.stringify(channel.kind === "lark" ? { msg_type: "text", content: { text } }
    : channel.kind === "bark" ? { title: lines[0], body: lines.slice(1).join("\n") }
    : { chat_id: channel.chatId, text });
  for (let attempt = 0; attempt < attempts && !signal.aborted; attempt++) {
    try {
      const response = await fetch(channel.url, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body,
        redirect: "error",
        signal: AbortSignal.any([signal, AbortSignal.timeout(attempts === 1 ? 1200 : 4000)]),
      });
      if (response.ok) {
        const result = await response.json();
        return (channel.kind === "lark" ? result?.code === 0
          : channel.kind === "bark" ? result?.code === 200
          : result?.ok === true) ? "delivered" : "rejected";
      }
      await response.body?.cancel();
      if (response.status !== 429 && response.status < 500) return "rejected";
    } catch {
      // Endpoint URLs, response bodies and exception text may contain credentials.
    }
    if (attempt + 1 < attempts && !signal.aborted) await delay(250 * (attempt + 1), signal);
  }
  return "failed";
}

export function delay(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener("abort", finish, { once: true });
  });
}
