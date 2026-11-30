#!/usr/bin/env node

'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const release = 'v1.9.16';
const sourceRoot = path.resolve(
  process.env.ASTRO_SOURCE_ROOT || process.argv[2] || '',
);
const outputPath = path.resolve(
  process.argv[3] || path.join(__dirname, '../crates/engine/tests/fixtures/astro-books.json'),
);
const strategyUtilsPath = path.join(sourceRoot, 'strategy-utils.jsc');
assert(fs.existsSync(strategyUtilsPath), `missing Astro source: ${strategyUtilsPath}`);

process.env.ASTRO_RELEASE = release;
process.env.ASTRO_SOURCE_ROOT = sourceRoot;

// The probe owns the cached-bytecode loader and the simulated clock. Suppress
// its normal 17-case report while requiring it; the generator runs those same
// checks and reuses the resulting module instance below.
const report = console.log;
console.log = () => {};
let probe;
try {
  probe = require('../docs/audits/2026-09-17-astro-comparison/astro-offline.cjs');
  assert.ok(!process.exitCode, 'original offline checks must pass before generating fixtures');
} finally {
  console.log = report;
}

const utils = probe.load('strategy-utils');
const ages = [100, 400, 401, 800, 801, 2_000, 2_001];
const intervals = [100, 400, 401, 800, 801, 2_000, 2_001];
const modes = [
  ['standard', {}],
  ['boost', { boostMode: true }],
  ['slow', { slowMode: true }],
];
const base = 10_000_000;

function books(timestamps) {
  return timestamps.map((ts) => ({ ts }));
}

function options(query) {
  return {
    boostMode: query.mode === 'boost',
    slowMode: query.mode === 'slow',
    hasHl: query.hasHl,
    hasOkxdex: query.hasOkxdex,
  };
}

function runCase(id, observe, query) {
  for (const sample of observe) {
    probe.setNow(sample.now);
    utils.areBooksFresh(id, books(sample.timestamps), options(query));
  }
  probe.setNow(query.now);
  const expected = utils.areBooksFresh(id, books(query.timestamps), options(query));
  return {
    name: id,
    observations: [...observe.map((sample) => sample.timestamps), query.timestamps],
    timestamps_ms: query.timestamps,
    corrected_now_ms: query.now,
    mode: query.mode,
    // The consumer maps this venue flag to Astro's hasHl option.
    slow_venue: query.hasHl,
    expected,
  };
}

const cases = [];
function addAgeCase(id, observe, timestamps, now, extra = {}) {
  cases.push(runCase(id, observe, {
    timestamps,
    now,
    mode: 'standard',
    hasHl: false,
    hasOkxdex: false,
    ...extra,
  }));
}

addAgeCase(
  'default-age-950-inclusive',
  [{ now: base, timestamps: [base, base] }],
  [base, base],
  base + 950,
);
addAgeCase(
  'default-age-951-rejected',
  [{ now: base + 10_000, timestamps: [base + 10_000, base + 10_000] }],
  [base + 10_000, base + 10_000],
  base + 10_951,
);
addAgeCase(
  'future-2000-inclusive',
  [{ now: base + 20_000, timestamps: [base + 20_000, base + 20_000] }],
  [base + 22_000, base + 22_000],
  base + 20_000,
);
addAgeCase(
  'future-2001-rejected',
  [{ now: base + 30_000, timestamps: [base + 30_000, base + 30_000] }],
  [base + 32_001, base + 32_001],
  base + 30_000,
);
addAgeCase(
  'skew-300-inclusive',
  [{ now: base + 40_000, timestamps: [base + 40_000, base + 40_000] }],
  [base + 40_000, base + 39_700],
  base + 40_100,
);
addAgeCase(
  'skew-301-rejected',
  [{ now: base + 50_000, timestamps: [base + 50_000, base + 50_000] }],
  [base + 50_000, base + 49_699],
  base + 50_100,
);

for (const interval of intervals) {
  for (const [mode] of modes) {
    for (const hasHl of [false, true]) {
      for (const age of ages) {
        const start = base + interval * 10;
        const observe = [
          { now: start, timestamps: [start, start] },
          { now: start + interval, timestamps: [start + interval, start + interval] },
        ];
        cases.push(runCase(
          `interval-${interval}-${mode}-${hasHl ? 'hl' : 'ordinary'}-age-${age}`,
          observe,
          {
            timestamps: [start + interval, start + interval],
            now: start + interval + age,
            mode,
            hasHl,
            hasOkxdex: false,
          },
        ));
      }
    }
  }
}

const duplicateStart = base + 100_000;
cases.push(runCase(
  'duplicate-and-reverse-samples-ignored',
  [
    { now: duplicateStart, timestamps: [duplicateStart, duplicateStart] },
    { now: duplicateStart + 100, timestamps: [duplicateStart + 100, duplicateStart + 100] },
    { now: duplicateStart + 200, timestamps: [duplicateStart + 100, duplicateStart + 100] },
    { now: duplicateStart + 300, timestamps: [duplicateStart + 50, duplicateStart + 50] },
  ],
  {
    timestamps: [duplicateStart + 100, duplicateStart + 100],
    now: duplicateStart + 1_100,
    mode: 'standard',
    hasHl: false,
    hasOkxdex: false,
  },
));

const evictionStart = base + 200_000;
const evictionObserve = [{ now: evictionStart, timestamps: [evictionStart, evictionStart] }];
const secondTimestamp = evictionStart + 50_000;
evictionObserve.push({ now: secondTimestamp, timestamps: [secondTimestamp, secondTimestamp] });
for (let index = 1; index <= 99; index += 1) {
  const timestamp = secondTimestamp + index * 100;
  evictionObserve.push({ now: timestamp, timestamps: [timestamp, timestamp] });
}
const evictionLast = secondTimestamp + 99 * 100;
cases.push(runCase(
  'frequency-window-100-sample-eviction',
  evictionObserve,
  {
    timestamps: [evictionLast, evictionLast],
    now: evictionLast + 1_500,
    mode: 'standard',
    hasHl: false,
    hasOkxdex: false,
  },
));

const findExpected = (id) => cases.find((item) => item.name === id).expected;
assert.equal(findExpected('default-age-950-inclusive'), true);
assert.equal(findExpected('default-age-951-rejected'), false);
assert.equal(findExpected('future-2000-inclusive'), true);
assert.equal(findExpected('future-2001-rejected'), false);
assert.equal(findExpected('skew-300-inclusive'), true);
assert.equal(findExpected('skew-301-rejected'), false);
assert.equal(findExpected('frequency-window-100-sample-eviction'), false);

const fixture = {
  source_sha256: probe.sha256('strategy-utils'),
  cases,
};

fs.mkdirSync(path.dirname(outputPath), { recursive: true });
fs.writeFileSync(outputPath, `{\n  "source_sha256": ${JSON.stringify(fixture.source_sha256)},\n  "cases": [\n${cases.map((item) => `    ${JSON.stringify(item)}`).join(',\n')}\n  ]\n}\n`);
report(`WROTE ${outputPath}`);
report(`CASES ${cases.length}`);
