const t0 = process.hrtime.bigint();
const elapsed = () => Math.round(Number(process.hrtime.bigint() - t0) / 1e4) / 100;
console.log(`empty-js: start node=${process.version} exec=${process.execPath} uptime_ms=${Math.round(process.uptime() * 1000)}`);
console.log(`empty-js: end internal_ms=${elapsed()}`);
