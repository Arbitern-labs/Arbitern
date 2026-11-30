// Read-only probes of the exact Or mirror body from the local arbitern 0.0.80 bundle.
// Only the string decoder and pure mirror run; no app, network, database or orders.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const root = new URL('../../', import.meta.url);
const prefix = new URL(
  'SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80',
  root,
);
const source = readFileSync(new URL(`${prefix.href}.pretty.js`), 'utf8');
// Re-pinned after verifying that reversing the 68 brand replacements exactly restores
// the previously pinned snapshot; archive filenames retain their original names.
assert.equal(
  createHash('sha256').update(source).digest('hex'),
  '46624ea54ddd9c8cdac4347ee0cb19649b9930da8831a03c1384658fbb21fdef',
  'Reference changed: inspect and re-pin before running these probes',
);
const strings = execFileSync('node', [
  fileURLToPath(new URL('SourceCode/qqq-bot-analysis/scripts/decode-qqq-string-map.mjs', root)),
  fileURLToPath(new URL(`${prefix.href}.bundle.js`)),
  '--all',
], { encoding: 'utf8', maxBuffer: 4_000_000 }).trimEnd().split('\n').map(JSON.parse);
const decode = (index) => strings[index - 161];
const start = source.indexOf('  Or = (e) => {');
const end = source.indexOf('\n  Mr = (e) =>', start);
assert.ok(start > 0 && end > start);

// Minimal synchronous Effect adapter, solely for the pure mirror. Fetch yields
// one thunk so a probe can insert an Intent while a simulated request is pending.
const effect = (fn) => ({ *[Symbol.iterator]() { return yield fn; } });
const sandbox = {
  i: decode,
  re: decode,
  m9: () => true,
  X6: { makeUnsafe: () => ({ withPermits: () => (value) => value }) },
  h: { sync: effect, gen: (factory) => ({ [Symbol.iterator]: factory }) },
};
vm.runInNewContext(
  `var ${source.slice(start, end).trim().replace(/,$/, ';')}`,
  sandbox,
  { timeout: 1000 },
);
const key = 'synthetic-account:swap:TEST';
const make = () => {
  const mirror = sandbox.Or({ zero: () => null, isEmpty: (row) => row.quantity === 0 });
  mirror.applyFrame(key, { quantity: 1 }, 100);
  return mirror;
};
const adjust = (mirror) => {
  const guard = mirror.adjust(key, () => ({ quantity: 0 }), 1,
    (row, delta) => ({ quantity: row.quantity + delta }));
  guard.apply();
  return guard;
};
const quantity = (mirror) => mirror.get(key).quantity;
const run = (value) => {
  const iterator = value[Symbol.iterator]();
  let step = iterator.next();
  while (!step.done) step = iterator.next(step.value());
  return step.value;
};
const snapshot = (mirror) => mirror.reconcile({
  fetch: effect(() => [{ key, quantity: 1 }]),
  fullSet: true,
  keyOf: (row) => row.key,
  valueOf: (row) => ({ quantity: row.quantity }),
  versionOf: () => null,
});
const probe = (name, fn) => { fn(); console.log(`PASS ${name}`); };

probe('same-version redelivery preserves the Intent', () => {
  const mirror = make(); adjust(mirror);
  mirror.applyFrame(key, { quantity: 1 }, 100);
  assert.equal(quantity(mirror), 2);
});
probe('older version is ignored', () => {
  const mirror = make(); adjust(mirror);
  mirror.applyFrame(key, { quantity: 1 }, 99);
  assert.equal(quantity(mirror), 2);
});
probe('GAP: newer version with unchanged quantity clears an uncovered Intent', () => {
  const mirror = make(); adjust(mirror);
  mirror.applyFrame(key, { quantity: 1 }, 101);
  assert.equal(quantity(mirror), 1);
});
probe('GAP: unversioned unchanged frame clears an uncovered Intent', () => {
  const mirror = make(); adjust(mirror);
  mirror.applyFrame(key, { quantity: 1 }, null);
  assert.equal(quantity(mirror), 1);
});
probe('snapshot started before an Intent cannot overwrite it', () => {
  const mirror = make();
  const iterator = snapshot(mirror)[Symbol.iterator]();
  const pendingFetch = iterator.next();
  assert.equal(pendingFetch.done, false);
  adjust(mirror);
  assert.equal(iterator.next(pendingFetch.value()).done, true);
  assert.equal(quantity(mirror), 2);
});
probe('GAP: unversioned unchanged snapshot started after Intent clears it', () => {
  const mirror = make(); adjust(mirror);
  run(snapshot(mirror));
  assert.equal(quantity(mirror), 1);
});
probe('known coverAt requires an authority version reaching the cover', () => {
  const mirror = make(); const guard = adjust(mirror);
  run(guard.settle(1, 105));
  mirror.applyFrame(key, { quantity: 1 }, 104);
  assert.equal(quantity(mirror), 2);
  mirror.applyFrame(key, { quantity: 2 }, 105);
  assert.equal(quantity(mirror), 2);
});
