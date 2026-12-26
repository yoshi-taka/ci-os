import fs from 'node:fs';
import assert from 'node:assert/strict';
const groups=new Map();
const modes=process.env.FINAL_AB==='1'?['integrated','default','final','custom','ext4','tmpfs']:['integrated','default','small','medium','discard','combined','ext4','tmpfs'];
const med=values=>{
  assert(values.every(Number.isFinite));
  const sorted=[...values].sort((a,b)=>a-b);
  const n=sorted.length;
  return +((sorted[Math.floor((n-1)/2)]+sorted[Math.floor(n/2)])/2).toFixed(2);
};
for(const dir of process.argv.slice(2)){
  const host=fs.readFileSync(dir+'/measures/host','utf8');
  assert(host.includes('c3808df031270eafe7ac8af45b0c39b4c8eecdeb8dadea231c6484b104666d2b'));
  const arch=host.includes('aarch64')?'arm64':'x86_64';
  const pairs=groups.get(arch)??[];
  const rows=fs.readFileSync(dir+'/measurements/results.jsonl','utf8').trim().split('\n').map(s=>JSON.parse(s));
  assert.equal(rows.length,modes.length*5);
  for(let rep=1;rep<=5;rep++){
    const pair=Object.fromEntries(rows.filter(r=>r.rep===rep).map(r=>[r.mode,r]));
    for(const m of modes){
      const r=pair[m];
      assert.equal(r.entries,6470);
      assert.equal(r.digest,'ok 487096 06f544bd4a52e595 lib-alpha,lib-beta');
      if(!['ext4','tmpfs'].includes(m)){
        assert.equal(r.origin,m==='default'?'bundled':'explicit');
        r.alloc=r.postAlloc/1048576;
        r.pre=r.beforeHot/1048576;
      }
    }
    pairs.push(pair);
  }
  groups.set(arch,pairs);
}
assert.equal(groups.size,2);
for(const [arch,pairs] of groups){
  assert.equal(pairs.length,10);
  const fields=['fixture','npm','remove','restore','post','ci','pre','alloc'];
  console.log(arch,fields.join(','),'ci % vs integrated (wins,runner1,runner2),default,ext4');
  for(const m of modes){
    const delta=ref=>pairs.map(p=>100*(p[m].ci/p[ref].ci-1));
    const a=delta('integrated');
    if(m==='final'){
      const post=pairs.map(p=>100*(p.final.post/p.integrated.post-1));
      console.log('post vs integrated',med(post),post.filter(v=>v<0).length);
    }
    console.log(m,fields.map(f=>pairs[0][m][f]==null?'-':med(pairs.map(p=>p[m][f]))).join(','),
      med(a),`(${a.filter(v=>v<0).length},${med(a.slice(0,5))},${med(a.slice(5))})`,med(delta('default')),med(delta('ext4')));
  }
}
