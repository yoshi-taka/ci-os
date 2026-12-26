// node action-summary.mjs <unpacked artifact directories...>
import fs from 'node:fs';
import assert from 'node:assert/strict';
const median=values=>{
  const v=values.sort((a,b)=>a-b);
  assert(v.length && v.every(Number.isFinite));
  return (v[Math.floor(v.length/2)]+v[Math.floor((v.length-1)/2)])/2;
};
const modes=['ext4','tmpfs','default','old','integrated'];
const metrics=['setup','post','fixture','npm','remove','restore','ci','hot'];
const group={};
let verified;
for(const dir of process.argv.slice(2)){
  const host=fs.readFileSync(`${dir}/host`,'utf8').split('\n')[0];
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const rows=fs.readFileSync(`${dir}/results.jsonl`,'utf8').trim().split('\n').map(line=>JSON.parse(line));
  assert.equal(rows.length,25);
  for(const r of rows){
    verified??=r.digest;
    assert.equal(r.digest,verified);
    assert.equal(r.entries,rows[0].entries);
    r.work=r.ci-r.setup-r.post;
    if(r.timings) r.internal=Number(r.timings.match(/total_ms=([0-9.]+)/)[1]);
    if(r.hot && r.afterHot!=null)r.hotMiB=(r.afterHot-r.beforeHot)/1048576;
  }
  console.log(dir,arch,rows[0].entries,rows[0].digest,[...new Set(rows.filter(r=>r.mode==='default').map(r=>r.origin))]);
  for(let rep=1;rep<=5;rep++){
    const pair=Object.fromEntries(rows.filter(r=>r.rep===rep).map(r=>[r.mode,r]));
    assert(modes.every(m=>pair[m]));
    (group[arch]??=[]).push(pair);
  }
  console.log('runner CI medians',Object.fromEntries(modes.map(m=>[m,Math.round(median(rows.filter(r=>r.mode===m).map(r=>r.ci)))])));
}
for(const [arch,pairs] of Object.entries(group)){
  console.log(arch,pairs.length,'pairs');
  for(const m of modes) {
    const data={};
    for(const k of [...metrics,'work','internal','hotMiB','fixtureBacking']){
      if(pairs[0][m][k]!=null) data[k]=+median(pairs.map(p=>p[m][k])).toFixed(2);
    }
    console.log(m,JSON.stringify(data));
  }
  for(const [candidate,ref] of [['integrated','default'],['integrated','old'],['integrated','ext4'],['default','ext4']]){
    const changes={};
    for(const k of [...metrics,'work']){
      if((ref==='ext4' && (k==='setup' || k==='post')) || pairs.some(p=>!p[ref][k])) continue;
      const ratios=pairs.map(p=>p[candidate][k]/p[ref][k]);
      changes[k]=[+(100*(median(ratios)-1)).toFixed(1),ratios.filter(r=>r<1).length];
    }
    console.log(`${candidate} vs ${ref}: [% time change, wins]`,JSON.stringify(changes));
  }
}
