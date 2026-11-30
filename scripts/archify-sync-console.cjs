'use strict';

// Archify's artifact checker can emit a receipt larger than Node's asynchronous
// stdout write buffer. The checker exits immediately after console.log, which
// may truncate a piped receipt and make Archify's parent process reject an
// otherwise valid artifact. Keep the exact output format while making the
// write synchronous for the bounded architecture commands in this repository.
const fs = require('node:fs');
const util = require('node:util');
const writeBackoff = new Int32Array(new SharedArrayBuffer(4));

console.log = (...args) => {
  const output = Buffer.from(`${util.format(...args)}\n`);
  let offset = 0;
  while (offset < output.length) {
    try {
      offset += fs.writeSync(process.stdout.fd, output, offset, output.length - offset);
    } catch (error) {
      if (error?.code !== 'EAGAIN') throw error;
      Atomics.wait(writeBackoff, 0, 0, 10);
    }
  }
};
