// node experiments/io-round/disk-summary.mjs results/investigation/disk-pack-26/first/*
import fs from 'node:fs';
import assert from 'node:assert/strict';
const groups=new Map(), locks=new Set();
const modes=['base','bundled','pack','ext4','tmpfs'];
if(fs.readFileSync(process.argv[2]+'/measures/host','utf8').includes('tail.ko'))modes.push('tail');
if(fs.readFileSync(process.argv[2]+'/measures/host','utf8').includes('combined.ko'))modes.push('first4k','combined');
const names=['npm','mixed','tiny'];
const median=arr=>{
  assert(arr.every(Number.isFinite));
  const sorted=[...arr].sort((a,b)=>a-b);
  return (sorted[Math.floor(arr.length/2)]+sorted[Math.floor((arr.length-1)/2)])/2;
};
const round=x=>+x.toFixed(2);
for(const dir of process.argv.slice(2)){
  const host=fs.readFileSync(dir+'/measures/host','utf8');
  locks.add(host.match(/([a-f0-9]{64})  package-lock.json/)[1]);
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const rows=fs.readFileSync(dir+'/measures/disk.jsonl','utf8').trim().split('\n').map(s=>JSON.parse(s));
  assert.equal(rows.length,5*modes.length*names.length);
  for(const name of names){
    const key=arch+' '+name;
    const pairs=groups.get(key)??[];
    for(let rep=1;rep<=5;rep++){
      const pair=Object.fromEntries(rows.filter(r=>r.rep===rep&&r.name===name).map(r=>[r.mode,r]));
      for(const m of modes){
        assert(pair[m]?.bytes>0 && pair[m].bytes===pair.base.bytes);
        assert(pair[m].alloc>=pair[m].bytes && pair[m].total>0);
      }
      pairs.push(pair);
    }
    groups.set(key,pairs);
  }
}
assert.equal(locks.size,1);
assert.equal(groups.size,6);
console.log('lock',...locks);
console.log('mode,allocMiB,deviceMiB,extractMs,flushMs,totalMs,compareMs,alloc%,device%,total%,wins,runner1%,runner2%');
for(const [key,pairs] of groups){
  assert.equal(pairs.length,10);
  console.log(key,pairs[0].base.bytes);
  if(pairs[0].base.scan){
    for(const p of pairs) assert.equal(p.base.sum,p.pack.sum);
    console.log('mmap ms base/pack, paired %',...['base','pack'].map(m=>round(median(pairs.map(p=>p[m].scan)))),
      round(median(pairs.map(p=>100*(p.pack.scan/p.base.scan-1)))));
  }
  for(const m of modes){
    const vals=['alloc','deviceBytes','write','flush','total','compare'].map((k,i)=>{
      if(pairs.some(p=>p[m][k]===null))return '-';
      return round(median(pairs.map(p=>p[m][k]))/(i<2?1048576:1));
    });
    const diff=k=>pairs.map(p=>100*(p[m][k]/p.base[k]-1));
    const t=diff('total');
    const disk=pairs.every(p=>p.base.deviceBytes>0 && p[m].deviceBytes!==null);
    console.log([m,...vals,round(median(diff('alloc'))),disk?round(median(diff('deviceBytes'))):'-',
      round(median(t)),t.filter(x=>x<0).length,round(median(t.slice(0,5))),round(median(t.slice(5)))].join(','));
  }
}
