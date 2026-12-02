// Owns the plugin child process, loopback health checks and restart backoff.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const HEALTH_INTERVAL_MS = 1000;
const HEALTH_TIMEOUT_MS = 750;
const STOP_TIMEOUT_MS = 5000;

export const restartBackoff = (attempt) => Math.min(5000, 250 * 2 ** attempt);

async function healthy(port, signal) {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/healthz`, {
      redirect: "error", signal: AbortSignal.any([signal, AbortSignal.timeout(HEALTH_TIMEOUT_MS)]),
    });
    await response.body?.cancel();
    return response.ok;
  } catch {
    return false;
  }
}

async function stopChild(child, signal) {
  if (child.exitCode !== null || child.signalCode !== null || !child.pid) return;
  const exited = once(child, "exit", { signal: AbortSignal.timeout(STOP_TIMEOUT_MS) });
  child.kill(signal);
  try {
    await exited;
  } catch {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const killed = once(child, "exit", { signal: AbortSignal.timeout(250) });
    child.kill("SIGKILL");
    await killed;
  }
}

export async function supervise({
  server = fileURLToPath(new URL("server.mjs", import.meta.url)),
  port = process.env.PORT ?? "8788",
  stop,
}) {
  let attempt = 0;
  while (!stop.aborted) {
    const child = spawn(process.execPath, [server], {
      env: { ...process.env, PORT: port },
      stdio: "inherit",
    });
    const lifetime = new AbortController();
    const exit = () => lifetime.abort();
    child.once("exit", exit);
    child.once("error", exit);
    const signal = AbortSignal.any([stop, lifetime.signal]);

    try {
      while (!signal.aborted) {
        await delay(HEALTH_INTERVAL_MS, undefined, { signal });
        if (!await healthy(port, signal)) break;
      }
    } catch (error) {
      if (!signal.aborted) throw error;
    } finally {
      await stopChild(child, stop.aborted ? stop.reason : "SIGTERM");
      child.removeListener("exit", exit);
      child.removeListener("error", exit);
    }

    if (stop.aborted) break;
    console.warn("[arb-supervisor] plugin stopped or unhealthy; restarting");
    try {
      await delay(restartBackoff(attempt++), undefined, { signal: stop });
    } catch (error) {
      if (!stop.aborted) throw error;
    }
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const controller = new AbortController();
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.on(signal, () => controller.abort(signal));
  }
  try {
    await supervise({ stop: controller.signal });
  } catch {
    console.error("[arb-supervisor] child shutdown failed");
    process.exit(1);
  }
}
