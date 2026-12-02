import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { restartBackoff, supervise } from "./arb-supervisor.mjs";

test("restart delay doubles up to five seconds", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 100].map(restartBackoff), [250, 500, 1000, 2000, 4000, 5000, 5000]);
});

async function fixture(action, checkRecovery = false) {
  const directory = await mkdtemp(join(tmpdir(), "arb-supervisor-test-"));
  const server = join(directory, "server.mjs");
  const portFinder = createServer().listen(0, "127.0.0.1");
  await once(portFinder, "listening");
  const port = String(portFinder.address().port);
  await new Promise((resolve) => portFinder.close(resolve));

  await writeFile(server, `
    import { createServer } from "node:http";
    let healthy = true;
    let probes = 0;
    createServer((req, res) => {
      if (req.url === "/fail") {
        if (${JSON.stringify(action)} === "crash") process.exit(2);
        healthy = false;
      }
      if (req.url === "/healthz") probes++;
      res.writeHead(healthy ? 200 : 503);
      res.end(String(req.url === "/probes" ? probes : process.pid));
    }).listen(Number(process.env.PORT), "127.0.0.1");
  `);
  const controller = new AbortController();
  const run = supervise({ server, port, stop: controller.signal });
  const origin = `http://127.0.0.1:${port}`;
  async function newPid(previous, deadline = performance.now() + 4000) {
    while (performance.now() < deadline) {
      const response = await fetch(origin + "/ready", { signal: AbortSignal.timeout(250) }).catch(() => null);
      const pid = response?.ok && await response.text();
      if (pid && pid !== previous) return pid;
      await delay(35);
    }
    assert.fail("child did not reach a healthy state");
  }
  try {
    const original = await newPid();
    await fetch(origin + "/fail").catch(() => null);
    let pid = await newPid(original);
    if (checkRecovery) {
      // Crash twice more before the supervisor can observe a healthy probe.
      for (let i = 0; i < 2; i++) {
        await fetch(origin + "/fail").catch(() => null);
        pid = await newPid(pid);
      }
      for (;;) {
        const response = await fetch(origin + "/probes");
        if (Number(await response.text()) > 0) break;
        await delay(50);
      }
      // Recovery should restart at 250ms instead of the accumulated 2000ms delay.
      await fetch(origin + "/fail").catch(() => null);
      await newPid(pid, performance.now() + 1000);
    }
  } finally {
    if (action === "crash") controller.abort("SIGTERM");
    else controller.abort();
    await run;
    await rm(directory, { recursive: true, force: true });
  }
  await assert.rejects(fetch(origin + "/healthz"));
}

test("restarts a crashed child and forwards shutdown", () => fixture("crash"));
test("restarts a child that fails the loopback health probe", () => fixture("unhealthy"));

test("successful health probe resets the accumulated restart delay", { timeout: 10000 }, () => fixture("crash", true));
