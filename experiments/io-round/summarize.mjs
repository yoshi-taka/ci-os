// node summarize.mjs <unpacked io-ubuntu-* artifact> [...]
import {readFileSync, existsSync, readdirSync} from 'node:fs';
import assert from 'node:assert/strict';
const median = vals => {
  const v = vals.map(Number).sort((a,b) => a - b);
  assert(v.length && v.every(Number.isFinite));
  return (v[Math.floor((v.length-1)/2)] + v[Math.floor(v.length/2)]) / 2;
};
for (const dir of process.argv.slice(2)) {
  console.log(dir);
  const files = readdirSync(dir);
  const read = name => readFileSync(`${dir}/${name}`, 'utf8').trim();
  const csv = name => {
    const [header,...rows] = read(name).split('\n');
    return rows.map(row => {
      const values = row.split(',');
      return Object.fromEntries(header.split(',').map((h,i) => [h,values[i]]));
    });
  };
  if (files.includes('create-1.csv')) {
    for (const mode of ['base','create']) {
      const rows = [1,2,3].flatMap(rep => csv(`${mode}-${rep}.csv`));
      assert(rows.length && rows.every(r => r.errors === '0'));
      for (const dirs of ['same','diff']) {
        const throughput = [1,4,16].map(t => Math.round(median(rows.filter(
          r=>r.op==='create' && r.dirs===dirs && +r.threads===t).map(r=>r.ops_per_s))));
        const stats = read(`${mode}-locks`).split(`create ${dirs} 4\n`)[1].split('\n');
        console.log(mode,dirs,throughput,stats[0].split(' ')[0],stats[1]);
      }
    }
    continue;
  }
  for (const d of files.filter(x => existsSync(`${dir}/${x}/steps.csv`))) {
    const phases = new Map();
    for (const row of csv(`${d}/steps.csv`)) {
      assert.equal(row.rc,'0');
      const prev = phases.get(row.phase) || 0;
      phases.set(row.phase, prev + Number(row.mmap_wp_bytes_delta)/1048576);
    }
    console.log(d,'writeback MiB',Object.fromEntries(phases));
  }
  for (const mode of ['base','read','adjacent','batch','rc3','ext4','tmpfs']) {
    const result = {};
    const subset = prefix => files.filter(f => f.startsWith(prefix)).map(read);
    const hot = subset(`hot-${mode}-`);
    for (const key of ['wall','read','backing_bytes']) {
      if (hot.length) result[key] = median(hot.map(s => s.match(new RegExp(`${key}=([.0-9]+)`))[1]));
    }
    const compile = subset(`compile-${mode}-`);
    if (compile.length) result.build_s = median(compile.map(x => x.split(' ')[0]));
    for (const job of ['randwrite','write']) {
      const samples = files.filter(f => f.startsWith(`${mode}-${job}-`) && f.endsWith('.json'));
      if (!samples.length) continue;
      const iops = samples.map(f => {
        const j = JSON.parse(read(f)).jobs[0];
        assert.equal(j.error,0);
        assert.equal(j.write.io_bytes,512*1024*1024);
        return j.write.iops;
      });
      result[job] = [Math.round(median(iops)), iops.length];
      const trace = `${mode}-${job}-1.issues`;
      if (files.includes(trace)) {
        const [n,bytes] = read(trace).split(' ').map(Number);
        result[job+'_issues_KiB'] = n ? [n,Math.round(bytes/n/1024)] : 'unavailable';
      }
    }
    if (files.includes(`ns-${mode}.csv`)) {
      const ns = csv(`ns-${mode}.csv`);
      assert(ns.length && ns.every(r => r.errors==='0'));
      for (const op of ['stat','lookup','create','rename']) {
        for (const dirs of ['same','diff']) {
          result[`${op}_${dirs}_kops`] = [1,2,4,8,16].map(t =>
            Math.round(median(ns.filter(r=>r.op===op && r.dirs===dirs && +r.threads===t)
              .map(r=>r.ops_per_s))/1000));
        }
      }
    }
    console.log(mode, JSON.stringify(result));
  }
}
