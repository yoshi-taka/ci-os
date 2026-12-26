// Aggregate equal-sized runner groups, keeping the matched order within each rep.
import fs from 'node:fs';
import assert from 'node:assert/strict';
const groups=new Map();
const reference=process.env.REF||'base';
function median(a){
  assert(a.length && a.every(Number.isFinite));
  const b=[...a].sort((x,y)=>x-y);
  return +((b[Math.floor(b.length/2)]+b[Math.floor((b.length-1)/2)])/2).toFixed(2);
}
for(const dir of process.argv.slice(2)){
  const host=fs.readFileSync(dir+'/measures/host','utf8');
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const data=fs.readFileSync(dir+'/measures/disk.jsonl','utf8').trim().split('\n').map(s=>JSON.parse(s));
  for(const name of ['npm','mixed','tiny']){
    const key=`${arch} ${name}`;
    const group=groups.get(key)??[];
    const pairs=[];
    for(let i=1;i<=5;i++){
      const rows=data.filter(r=>r.name===name&&r.rep===i);
      const pair=Object.fromEntries(rows.map(r=>[r.mode,r]));
      assert.equal(pair.base.bytes,pair.pack.bytes);
      assert.equal(pair.base.sum,pair.pack.sum);
      pairs.push(pair);
    }
    group.push(pairs);
    groups.set(key,group);
  }
}
for(const [key,runners] of groups){
  const pairs=runners.flat();
  const fields=['alloc','deviceBytes','total','compare','scan'];
  console.log(key,pairs.length,'paired Δ%, wins, faster runners');
  for(const field of fields){
    if(!pairs.every(p=>p[reference][field]>0 && p.pack[field]>0))continue;
    const delta=p=>100*(p.pack[field]/p[reference][field]-1);
    const changes=pairs.map(delta);
    console.log(field,median(changes),changes.filter(x=>x<0).length,runners.filter(a=>median(a.map(delta))<0).length);
  }
}
