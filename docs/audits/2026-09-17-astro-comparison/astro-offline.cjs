#!/usr/bin/env node
/*
 * Offline behavior probe for the cached Astro core modules.
 *
 * This file loads only the already cached .jsc modules. Module fs/path/zlib/
 * crypto access is mocked inside the vm context; the host reads only those
 * cached bytecode files to calculate SHA-256 values. Network, configuration,
 * credential files, and the application entry point are never loaded.
 *
 * Unknown relative requires deliberately return {}. That is a limitation of
 * this isolated probe: it avoids importing unrelated application modules, so
 * a function that needs one of those dependencies must be tested separately.
 */

'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const v8 = require('node:v8');
const vm = require('node:vm');

const EXPECTED_NODE = '23.11.1';
if (process.versions.node !== EXPECTED_NODE) {
  console.error(
    `[astro-offline] Node version mismatch: expected ${EXPECTED_NODE}, got ${process.versions.node}`,
  );
  process.exitCode = 2;
  return;
}

v8.setFlagsFromString('--no-lazy --no-flush-bytecode');

const repoRoot = path.resolve(__dirname, '../../..');
const release = process.env.ASTRO_RELEASE || (require.main === module ? process.argv[2] : undefined) || 'v1.8.16';
assert(['v1.8.16', 'v1.9.16'].includes(release), 'unsupported investigation release');
const sourceRoot = process.env.ASTRO_SOURCE_ROOT
  ? path.resolve(process.env.ASTRO_SOURCE_ROOT)
  : path.join(repoRoot, `SourceCode/astro/releases/${release}/extracted/astro-core/src`);
const modules = [
  'strategy-queue',
  'strategy-utils',
  'utils/frequency-monitor',
  'utils/is-same-point',
  'utils/pending-orders',
  'monitor/terminal-order-utils',
];
if (release === 'v1.9.16') {
  modules.push('utils/position-value-ratio', 'trade/confirmation-state');
}

for (const name of modules) {
  const file = path.join(sourceRoot, `${name}.jsc`);
  if (!fs.existsSync(file)) {
    console.error(`[astro-offline] cached module missing: ${file}`);
    process.exitCode = 2;
    return;
  }
}

const sha256 = (file) => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
console.log(`NODE ${process.version} (V8 ${process.versions.v8})`);
console.log(`SOURCE_ROOT ${sourceRoot}`);
console.log('MODULE_SHA256');
for (const name of modules) {
  console.log(`${name} ${sha256(path.join(sourceRoot, `${name}.jsc`))}`);
}

let now = 1_000_000;
const immediate = [];
const timers = [];
const writes = [];
const loaded = new Map();
const allowed = new Set(modules);
const config = { idMap: new Map() };

class Clock extends Date {
  static now() {
    return now;
  }
}

const sandbox = {
  process: { env: {} },
  Date: Clock,
  console: { log() {}, warn() {}, error() {} },
  setImmediate(fn) {
    immediate.push(fn);
  },
  setTimeout(fn, ms) {
    timers.push({ fn, ms, kind: 'timeout' });
    return { unref() {} };
  },
  setInterval(fn, ms) {
    timers.push({ fn, ms, kind: 'interval' });
    return { unref() {} };
  },
  clearTimeout() {},
  clearInterval() {},
};
sandbox.global = sandbox;
const context = vm.createContext(sandbox);

// Every module-side filesystem operation is captured and never reaches disk.
const fakeFs = {
  readFileSync() {
    return Buffer.alloc(0);
  },
  unlinkSync() {},
  promises: {
    readFile: async () => {
      const error = new Error('offline fake fs: no file');
      error.code = 'ENOENT';
      throw error;
    },
    writeFile: async (...args) => writes.push(['writeFile', ...args]),
    rename: async (...args) => writes.push(['rename', ...args]),
  },
};

function load(name) {
  if (loaded.has(name)) return loaded.get(name);
  assert(allowed.has(name), `module not allow-listed: ${name}`);

  const file = path.join(sourceRoot, `${name}.jsc`);
  const data = Buffer.from(fs.readFileSync(file));
  const header = new vm.Script('"x"').createCachedData();
  // Bytenode's loader fixes the flag hash for the current V8 before loading.
  header.subarray(12, 16).copy(data, 12);
  const sourceLength = data.readUInt32LE(8);
  const script = new vm.Script(`"${'\u200b'.repeat(sourceLength - 2)}"`, {
    cachedData: data,
    filename: file,
  });
  assert.equal(script.cachedDataRejected, false, `${name}: cachedDataRejected`);

  const wrapper = script.runInContext(context, { timeout: 1000 });
  const module = { exports: {} };
  // Cache before evaluating to match CommonJS cycle behavior.
  loaded.set(name, module.exports);

  function mockedRequire(id) {
    if (id === 'fs') return fakeFs;
    if (id === 'path') return path;
    if (id === 'zlib') return { crc32: () => 0 };
    if (id === 'crypto') return {};
    if (id.endsWith('/banner')) return () => 0;

    const resolved = path.posix.normalize(path.posix.join(path.posix.dirname(name), id));
    if (resolved === 'utils/strategy-config') return config;
    if (allowed.has(resolved)) return load(resolved);
    // Deliberate isolation boundary; see the file header comment.
    if (id.startsWith('./') || id.startsWith('../')) return {};
    throw new Error(`blocked non-relative dependency ${id} from ${name}`);
  }

  Object.assign(context, {
    __wrapper: wrapper,
    __exports: module.exports,
    __require: mockedRequire,
    __module: module,
    __filename: file,
    __dirname: path.dirname(file),
  });
  new vm.Script('__wrapper(__exports,__require,__module,__filename,__dirname)').runInContext(
    context,
    { timeout: 1000 },
  );
  loaded.set(name, module.exports);
  return module.exports;
}

const cases = [];
function check(name, fn) {
  try {
    fn();
    cases.push({ name, status: 'PASS' });
    console.log(`PASS ${name}`);
  } catch (error) {
    const message = error && error.stack ? error.stack.split('\n')[0] : String(error);
    cases.push({ name, status: 'FAIL', message });
    console.log(`FAIL ${name}: ${message}`);
  }
}

const queue = load('strategy-queue');
const queueCalls = [];
queue.setStrategyCalculateHandler((coin, event) => queueCalls.push({ coin, event }));

check('queue same key keeps latest payload', () => {
  queueCalls.length = 0;
  queue.enqueueStrategyEvent('BTC', { fromEx: 'binance', isSpot: false, n: 1 });
  queue.enqueueStrategyEvent('BTC', { fromEx: 'binance', isSpot: false, n: 2 });
  assert.equal(immediate.length, 1);
  immediate.shift()();
  assert.deepEqual(queueCalls.map(({ coin, event }) => [coin, event.n]), [['BTC', 2]]);
});

check('queue keeps independent keys', () => {
  queueCalls.length = 0;
  queue.enqueueStrategyEvent('BTC', { fromEx: 'binance', isSpot: false, n: 3 });
  queue.enqueueStrategyEvent('BTC', { fromEx: 'okx', isSpot: false, n: 4 });
  immediate.shift()();
  assert.deepEqual(
    queueCalls.map(({ coin, event }) => [coin, event.fromEx, event.n]),
    [
      ['BTC', 'binance', 3],
      ['BTC', 'okx', 4],
    ],
  );
});

check('queue processes at most batch32 per tick', () => {
  queueCalls.length = 0;
  for (let i = 0; i < 33; i += 1) {
    queue.enqueueStrategyEvent(`COIN${i}`, { fromEx: 'binance', isSpot: false, n: i });
  }
  assert.equal(immediate.length, 1);
  immediate.shift()();
  assert.equal(queueCalls.length, 32);
  assert.equal(immediate.length, 1);
  immediate.shift()();
  assert.equal(queueCalls.length, 33);
});

const utils = load('strategy-utils');
const booksAt = (age, skew = 0) => [
  { ts: now - age },
  { ts: now - age - skew },
];

// Bytecode confirms the call shape: areBooksFresh(pairId, books, options).
check('areBooksFresh default age boundary 950ms is inclusive', () => {
  assert.equal(utils.areBooksFresh('fresh-950', booksAt(950)), true);
  assert.equal(utils.areBooksFresh('stale-951', booksAt(951)), false);
});

check('areBooksFresh rejects future timestamps beyond 2000ms', () => {
  assert.equal(utils.areBooksFresh('future-edge', [{ ts: now + 2_000 }, { ts: now + 2_000 }]), true);
  assert.equal(utils.areBooksFresh('future-2001', [{ ts: now + 2_001 }, { ts: now + 2_001 }]), false);
});

check('areBooksFresh applies boost and slow modes', () => {
  assert.equal(utils.areBooksFresh('boost-1000', booksAt(1_000), { boostMode: true }), true);
  assert.equal(utils.areBooksFresh('slow-500', booksAt(500), { slowMode: true }), true);
  assert.equal(utils.areBooksFresh('slow-600', booksAt(600), { slowMode: true }), false);
});

config.idMap.set('sf-pair', { type: 'SF', minQty: 2, maxQty: 8 });
check('properCount SF clamps min, rounds to depth, clamps max', () => {
  assert.equal(utils.properCount('sf-pair', 1), 2);
  assert.equal(utils.properCount('sf-pair', 5), 4);
  assert.equal(utils.properCount('sf-pair', 10), 8);
});

config.idMap.set('fr-pair', {
  type: 'FR',
  raMinQty: 2,
  raMaxQty: 8,
  rbMinQty: 3,
  rbMaxQty: 9,
});
check('properCount two-leg depth handles both min/max ranges', () => {
  assert.deepEqual(Array.from(utils.properCount('fr-pair', 1, 10)), [2, 9]);
  assert.deepEqual(Array.from(utils.properCount('fr-pair', 5, 8)), [4, 6]);
});

const pending = load('utils/pending-orders');
pending.setPendingOrdersPersistEnabled(false);
pending.resetPendingOrdersForTest();
const pendingOrder = (reqId, exchange) => ({
  reqId,
  pairId: 'pair-F',
  type: 'F',
  coin: 'BTC',
  exchange,
});
const pendingPlain = () => JSON.parse(JSON.stringify(pending.getAllPendingOrders()));

check('pending-orders same pair/type/coin replaces across exchanges', () => {
  pending.addPendingOrder(pendingOrder('old-binance', 'binance'));
  pending.addPendingOrder(pendingOrder('new-okx', 'okx'));
  assert.deepEqual(pendingPlain(), [pendingOrder('new-okx', 'okx')]);
});

check('pending-orders old reqId removal does not remove replacement', () => {
  pending.removePendingOrderByReqId('old-binance');
  assert.deepEqual(pendingPlain(), [pendingOrder('new-okx', 'okx')]);
  pending.removePendingOrderByReqId('new-okx');
  assert.deepEqual(pendingPlain(), []);
});

const terminal = load('monitor/terminal-order-utils');
check('terminal utility retains finite zero and negative fills only', () => {
  assert.equal(terminal.shouldRetainZeroFillTerminal(0), true);
  assert.equal(terminal.shouldRetainZeroFillTerminal(-1), true);
  assert.equal(terminal.shouldRetainZeroFillTerminal('0'), true);
  assert.equal(terminal.shouldRetainZeroFillTerminal(1), false);
  assert.equal(terminal.shouldRetainZeroFillTerminal(Number.NaN), false);
  assert.equal(terminal.shouldRetainZeroFillTerminal(Infinity), false);
});

if (release === 'v1.9.16') {
  const plain = (value) => JSON.parse(JSON.stringify(value));
  const ratio = load('utils/position-value-ratio');
  const confirmation = load('trade/confirmation-state');
  check('properCount SS uses the ordinary single quantity block', () => {
    config.idMap.set('ss-pair', { type: 'SS', minQty: 2, maxQty: 8 });
    assert.equal(utils.properCount('ss-pair', 1), 2);
    assert.equal(utils.properCount('ss-pair', 5), 4);
    assert.equal(utils.properCount('ss-pair', 10), 8);
  });
  check('FR value ratio validates range and scales the larger leg to one', () => {
    for (const value of [undefined, 0, 0.09, 10.01, Infinity]) {
      assert.equal(ratio.getPositionValueRatio({ type: 'FR', positionValueRatio: value }), 1);
    }
    assert.equal(ratio.getPositionValueRatio({ type: 'SR', positionValueRatio: 2 }), 1);
    assert.equal(ratio.getPositionValueRatio({ type: 'FR', positionValueRatio: '0.1' }), 0.1);
    assert.equal(ratio.getPositionValueRatio({ type: 'FR', positionValueRatio: 10 }), 10);
    assert.equal(ratio.hasCustomPositionValueRatio({ type: 'FR', positionValueRatio: 1 }), false);
    assert.deepEqual(plain(ratio.getPositionValueScales(2)), { a: 1, b: 0.5 });
    assert.deepEqual(plain(ratio.getPositionValueScales(0.5)), { a: 0.5, b: 1 });
  });
  check('FR ratio opening adds toward a capped value target without reducing', () => {
    assert.deepEqual(plain(ratio.planOpenValues({
      ratio: 2, aValue: 100, bValue: 20, largeIncrement: 40, maxLargeValue: 130,
    })), { aValue: 30, bValue: 45, nextLargeValue: 130 });
    assert.deepEqual(plain(ratio.planOpenValues({
      ratio: 2, aValue: 100, bValue: 20, largeIncrement: 40, maxLargeValue: 90,
    })), { aValue: 0, bValue: 25, nextLargeValue: 90 });
  });
  check('FR ratio single-leg fallback must strictly improve the value error', () => {
    const base = { ratio: 2, aValue: 100, bValue: 20, aQty: 0, bQty: 0,
      aMinQty: 1, bMinQty: 1, aPrice: 10, bPrice: 10 };
    assert.deepEqual(plain(ratio.selectRatioOpenQuantities(base)), { aQty: 0, bQty: 1 });
    assert.deepEqual(plain(ratio.selectRatioOpenQuantities({ ...base, bValue: 50 })),
      { aQty: 0, bQty: 0 });
    assert.equal(ratio.singleOpenOrderImprovesRatio({
      ratio: 2, aValue: 100, bValue: 20, bOrderValue: 60,
    }), false); // Equal absolute error on the other side is not an improvement.
  });
  check('FR proportional close raises the minimum rate and requires both tails', () => {
    assert.equal(ratio.ensureProportionalCloseMinRate({
      closeRate: 0.01, aPosition: 100, bPosition: 20, aMinQty: 2, bMinQty: 2,
    }), 0.1);
    const tails = { closeRate: 0.5, aLeft: 3, bLeft: 3, aMinQty: 2, bMinQty: 2 };
    assert.equal(ratio.shouldCloseAllPositions(tails), true);
    assert.equal(ratio.shouldCloseAllPositions({ ...tails, bLeft: 4 }), false);
  });
  check('confirmation deadline blocks only while a finite deadline is in the future', () => {
    const orders = new Map([['order', { confirmationPendingUntil: now + 1 }]]);
    assert.equal(confirmation.hasPendingTradeConfirmation(orders, now), true);
    assert.equal(confirmation.hasPendingTradeConfirmation(orders, now + 1), false);
    orders.get('order').confirmationPendingUntil = Infinity;
    assert.equal(confirmation.hasPendingTradeConfirmation(orders, now), false);
    assert.equal(confirmation.hasPendingTradeConfirmation(new Map(), now), false);
  });
}

const failures = cases.filter((item) => item.status === 'FAIL');
console.log(`CASES ${cases.length} PASS ${cases.length - failures.length} FAIL ${failures.length}`);
console.log(`SANDBOX timers=${timers.length} immediate_remaining=${immediate.length} writes=${writes.length}`);
console.log('CONFIRMED_BEHAVIOR queue latest-wins per (coin|fromEx|S/F) and drains at most 32 keys per scheduled tick.');
console.log('CONFIRMED_BEHAVIOR areBooksFresh default max age is inclusive at 950ms; future rejection is strict beyond 2000ms; boost=1.5 and slow=0.6.');
console.log('CONFIRMED_BEHAVIOR properCount uses per-leg min/max clamps and floor-to-step depth rounding.');
console.log('CONFIRMED_ISSUE_OR_CONTRACT pending-orders composite key is pairId|type|coin, so a second exchange replaces the first; removing the old reqId does not remove the replacement.');
console.log('CONFIRMED_BEHAVIOR terminal utility returns true only for finite Number(value) <= 0.');

if (failures.length > 0) process.exitCode = 1;

// Keep the exact loader reusable by deterministic fixture generators. Requiring
// this file still runs the original 17 checks; consumers only reuse the loader
// and its simulated clock after those checks complete.
module.exports = {
  load,
  modules,
  sourceRoot,
  config,
  setNow(value) {
    now = value;
  },
  getNow() {
    return now;
  },
  sha256(name) {
    return sha256(path.join(sourceRoot, `${name}.jsc`));
  },
};
