// Minimal HTTP server with Range support for the lazy-restore experiment.
// Usage: bun range_server.js <file> <port> <log>
const fs = require("fs");
const file = Bun.file(process.argv[2]);
const port = Number(process.argv[3] || 18080);
const log = process.argv[4];

Bun.serve({
  port,
  fetch(req) {
    const size = file.size;
    const h = req.headers.get("range");
    let start = 0;
    let end = size - 1;
    let status = 200;
    if (h) {
      const m = /bytes=(\d+)-(\d*)/.exec(h);
      if (!m) return new Response("bad range", { status: 416 });
      start = Number(m[1]);
      end = m[2] ? Number(m[2]) : size - 1;
      if (start > end || start >= size) return new Response("range", { status: 416 });
      if (end >= size) end = size - 1;
      status = 206;
    }
    const len = end - start + 1;
    if (log) fs.appendFileSync(log, `${start} ${len}\n`);
    return new Response(file.slice(start, end + 1), {
      status,
      headers: {
        "Content-Length": String(len),
        "Accept-Ranges": "bytes",
        "Content-Range": status === 206 ? `bytes ${start}-${end}/${size}` : `bytes 0-${size - 1}/${size}`,
      },
    });
  },
});
