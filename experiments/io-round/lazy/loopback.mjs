// Cold FUSE reads against a local HTTP Range server with fixed request delay.
import { createServer } from 'node:http';
import { execFileSync, spawn } from 'node:child_process';
import { randomBytes, createHash } from 'node:crypto';
import { mkdtempSync, mkdirSync, writeFileSync, existsSync, rmSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import assert from 'node:assert/strict';
import { tmpdir } from 'node:os';

const root = mkdtempSync(`${tmpdir()}/lazy-round-`);
const mnt = root + '/mnt';
mkdirSync(mnt);
const chunk = Number(process.argv[2] || 16384), count = 32;
const data = randomBytes(chunk * count - 123);
const frames = [];
let index = `size ${data.length}\nchunk ${chunk}\ncount ${count}\n`, offset = 0;
for (let i = 0; i < count; ++i) {
  const part = data.subarray(i * chunk, (i + 1) * chunk);
  const frame = execFileSync('zstd', ['-qc'], {input: part, maxBuffer: 2*chunk});
  index += `${part.length} ${offset} ${frame.length} ${createHash('sha256').update(part).digest('hex')}\n`;
  frames.push(frame);
  offset += frame.length;
}
writeFileSync(root + '/index', index);
const body = Buffer.concat(frames);
let requests, transferred;
const server = createServer(async (req, res) => {
  const [,a,b] = /^bytes=(\d+)-(\d+)$/.exec(req.headers.range);
  const out = body.subarray(+a, +b + 1);
  requests++;
  transferred += out.length;
  await delay(15);
  res.writeHead(206, {'Content-Range': `bytes ${a}-${b}/${body.length}`, 'Content-Length': out.length});
  res.end(out);
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
try {
  for (let rep = 0; rep < 4; rep++) {
    for (const variant of rep % 2 ? ['new','old'] : ['old','new']) {
      requests = transferred = 0;
      const stem = `${root}/${variant}-${rep}`;
      const child = spawn(`./lazy-${variant}`, [mnt, `http://127.0.0.1:${server.address().port}/data`,
        root + '/index', stem, stem + '.log'], {stdio:'inherit',
        env:{...process.env, LAZY_MERGE:'4', LAZY_CONCURRENCY:'4', LAZY_PREFETCH:'0'}});
      try {
        for (let i=0; i<100 && !existsSync(mnt+'/backing'); i++) await delay(25);
        const start = performance.now();
        const restored = await readFile(mnt+'/backing');
        const ms = performance.now() - start;
        assert.deepEqual(restored, data);
        assert.equal(transferred, body.length);
        console.log(JSON.stringify({chunk, variant, rep, ms, requests, transferred}));
      } finally {
        execFileSync('umount', [mnt]);
        child.kill();
      }
    }
  }
} finally {
  server.close();
  if (!existsSync(mnt+'/backing')) rmSync(root, {recursive:true});
}
