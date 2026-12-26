// node disposal-summary.mjs results/investigation/teardown-26/{profile,action}/*
import fs from 'node:fs';
import assert from 'node:assert/strict';
const groups={};
const med=arr=>{
  assert(arr.length && arr.every(Number.isFinite));
  const v=arr.sort((a,b)=>a-b);
  return +((v[Math.floor(v.length/2)]+v[Math.floor((v.length-1)/2)])/2).toFixed(2);
};
for(const dir of process.argv.slice(2)){
  const profile=fs.existsSync(dir+'/samples.jsonl');
  const host=fs.readFileSync(dir+(profile?'/host':'/measures/host'),'utf8');
  assert(host.includes('c3808df031270eafe7ac8af45b0c39b4c8eecdeb8dadea231c6484b104666d2b'));
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const data=fs.readFileSync(dir+(profile?'/samples.jsonl':'/measurements/results.jsonl'),'utf8')
    .trim().split('\n').map(line=>JSON.parse(line)).filter(r=>r.rep>0);
  const modes=profile?['empty','dirty','synced','clean','cold']:['default','integrated','evict','discard','combined','ext4'];
  assert.equal(data.length,5*modes.length);
  const group=groups[`${arch}-${profile?'profile':'action'}`]??=[];
  for(let rep=1;rep<=5;rep++){
    const pair=Object.fromEntries(data.filter(r=>r.rep===rep).map(r=>[r.state||r.mode,r]));
    for(const m of modes){
      const row=pair[m];
      assert(row);
      if(profile){
        const delta=row.removedProfile.map((n,i)=>n-row.removeProfile[i]);
        [row.evictions,row.pages]=delta;
        [row.trunc,row.meta,row.release]=delta.slice(2).map(ns=>ns/1e6);
      }else{
        if(m!=='ext4')assert.equal(row.origin,m==='default'?'bundled':'explicit');
        assert.equal(row.entries,6470);
        assert.equal(row.digest,'ok 487096 06f544bd4a52e595 lib-alpha,lib-beta');
        if(row.postAlloc!=null) row.allocDelta=(row.postAlloc-row.afterHot)/1048576;
        row.work=row.ci-row.setup-row.post;
      }
    }
    group.push(pair);
  }
}
for(const [group,pairs] of Object.entries(groups)){
  const profile=group.endsWith('profile');
  assert.equal(pairs.length,10);
  const metrics=profile?['rm','evictions','pages','trunc','meta','release']:['setup','remove','restore','post','work','ci','allocDelta'];
  console.log(group,pairs.length,metrics.join(','));
  for(const m of Object.keys(pairs[0]).sort()){
    console.log(m,metrics.map(k=>pairs[0][m][k]==null?'-':med(pairs.map(p=>p[m][k]))).join(','));
    if(!profile){
      for(const [k,ref] of [['post','integrated'],['ci','integrated'],['ci','default'],['ci','ext4']]){
        const a=pairs.map(p=>100*(p[m][k]/p[ref][k]-1));
        console.log(k,ref,med([...a]),a.filter(v=>v<0).length,med(a.slice(0,5)),med(a.slice(5)));
      }
    }
  }
}
