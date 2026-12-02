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

async function fixture(action) {
  const directory = await mkdtemp(join(tmpdir(), "arb-supervisor-test-"));
  const server = join(directory, "server.mjs");
  const portFinder = createServer().listen(0, "127.0.0.1");
  await once(portFinder, "listening");
  const port = String(portFinder.address().port);
  await new Promise((resolve) => portFinder.close(resolve));

  await writeFile(server, `
    import { createServer } from "node:http";
    let healthy = true;
    createServer((req, res) => {
      if (req.url === "/fail") {
        if (${JSON.stringify(action)} === "crash") process.exit(2);
        healthy = false;
      }
      res.writeHead(healthy ? 200 : 503);
      res.end(String(process.pid));
    }).listen(Number(process.env.PORT), "127.0.0.1");
  `);
  const controller = new AbortController();
  const run = supervise({ server, port, stop: controller.signal });
  const origin = `http://127.0.0.1:${port}`;
  async function newPid(previous) {
    for (let i = 0; i < 100; i++) {
      const response = await fetch(origin + "/healthz", { signal: AbortSignal.timeout(250) }).catch(() => null);
      const pid = response?.ok && await response.text();
      if (pid && pid !== previous) return pid;
      await delay(35);
    }
    assert.fail("child did not reach a healthy state");
  }
  try {
    const original = await newPid();
    await fetch(origin + "/fail").catch(() => null);
    assert.notEqual(await newPid(original), original);
  } finally {
    controller.abort("SIGTERM");
    await run;
    await rm(directory, { recursive: true, force: true });
  }
  await assert.rejects(fetch(origin + "/healthz"));
}

test("restarts a crashed child and forwards shutdown", () => fixture("crash"));
test("restarts a child that fails the loopback health probe", () => fixture("unhealthy"));
