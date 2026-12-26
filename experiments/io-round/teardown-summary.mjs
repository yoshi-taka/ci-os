// node teardown-summary.mjs <artifact>/measures [...]
import fs from 'node:fs';
import assert from 'node:assert/strict';
const groups={};
function med(a){
  assert(a.length && a.every(Number.isFinite));
  a.sort((a,b)=>a-b);
  return (a[Math.floor((a.length-1)/2)]+a[Math.floor(a.length/2)])/2;
}
const round=x=>+x.toFixed(2);
for(const dir of process.argv.slice(2)){
  const host=fs.readFileSync(`${dir}/host`,'utf8');
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const data=fs.readFileSync(`${dir}/samples.jsonl`,'utf8').trim().split('\n').map(x=>JSON.parse(x));
  assert.equal(data.length,78);
  const byRep=Array.from({length:6},()=>({}));
  for(const r of data){
    r.cleanup=r.umount+r.rmmod;
    r.pair=r.cleanup+(r.rm||0);
    const name=r.variant+'/'+r.state;
    assert(!byRep[r.rep][name]);
    byRep[r.rep][name]=r;
  }
  assert(byRep.every(obj=>Object.keys(obj).length===13));
  (groups[arch]??=[]).push(byRep);
}
for(const [arch,runners] of Object.entries(groups)) {
  const profile=runners.map(rows=>rows[0]);
  const timed=runners.flatMap(rows=>rows.slice(1));
  console.log(arch, runners.length,'runners',timed.length,'measurements per cell');
  console.log('variant/state,extract,rm,umount,putSuper,rmmod,cleanup,syncBeforeUmount,MiBAllocDelta,wbMiB(profile),rmLocks(profile)');
  for(const key of Object.keys(profile[0]).sort()){
    const rows=timed.map(rep=>rep[key]);
    const values=['keepExtract','rm','umount','putSuper','rmmod','cleanup','keepSync']
      .map(k=>rows[0][k]==null?'-':round(med(rows.map(x=>x[k]))));
    const alloc=round(med(rows.map(x=>(x.afterAlloc-x.beforeAlloc)/1048576)));
    const diag=profile.map(rep=>rep[key]);
    const wb=diag.map(x=>round((x.after.bytes-x.before.bytes)/1048576));
    const locks=diag.map(x=>x.removed?x.removed.locks-x.remove.locks:'-');
    console.log([key,...values,alloc,wb.join('/'),locks.join('/')].join(','));
  }
  for(const variant of ['evict','discard','combined','bundled']){
    const d=variant+'/dirty';
    const result={};
    for(const k of ['rm','umount','cleanup','pair']){
      const pct=r=>100*(r[d][k]/r['base/dirty'][k]-1);
      const a=timed.map(pct);
      result[k]=[round(med(a)),a.filter(v=>v<0).length,...runners.map(rows=>round(med(rows.slice(1).map(pct))))];
    }
    console.log(variant, '[median %, wins, per-runner %]',JSON.stringify(result));
  }
}
