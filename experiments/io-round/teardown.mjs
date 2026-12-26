// Disposable runner only. No perf counters in timed runs; rep 0 profiles locks/writeback.
import fs from 'node:fs';
import {execFileSync} from 'node:child_process';
import {randomInt} from 'node:crypto';
import assert from 'node:assert/strict';
const dir=fs.mkdtempSync(`${process.argv[2]}/teardown-`), m=`${dir}/m`, img=`${dir}/backing`;
const params='/sys/module/tmpdskfs/parameters/';
const profiling=process.env.PROFILE_EVICT==='1';
const call=(cmd,...args)=>execFileSync(cmd,args,{encoding:'utf8',timeout:60000}).trim();
const read=name=>fs.readFileSync(params+'tmpdskfs_'+name,'utf8').trim();
const stat=()=>fs.statSync(img).blocks*512;
function counters(){
  const locks=Number(read('data_stats').match(/locks=(\d+)/)[1]);
  const [,,folios,bytes]=read('mmap_stats').split(',').map(Number);
  return {locks,folios,bytes};
}
function shuffle(list){
  for(let i=list.length-1;i;i--){
    const j=randomInt(i+1);
    [list[i],list[j]]=[list[j],list[i]];
  }
  return list;
}
fs.mkdirSync(m);
assert(!fs.existsSync(params));
const files=call('tar','tf',`${process.argv[2]}/data.tar`).split('\n').length;
for(let rep=0;rep<=5;rep++){
  const cases=[];
  for(const variant of profiling?['profile']:['bundled','base','discard','evict','combined']){
    for(const state of profiling?['dirty','synced','empty','cold','clean']:['dirty','synced','empty','idle']){
      if((variant==='discard'||variant==='combined') && state!=='dirty')continue;
      if(variant==='evict' && state==='idle')continue;
      cases.push({variant,state});
    }
  }
  for(const {variant,state} of shuffle(cases)){
    const row={variant,state,rep,files};
    const timing=(key,fn)=>{
      const t=performance.now();
      fn();
      row[key]=+(performance.now()-t).toFixed(3);
    };
    const capture=key=>{
      row[key+'Alloc']=stat();
      if(!rep) row[key]=counters();
      if(profiling) row[key+'Profile']=fs.readFileSync(params+'evict_profile','utf8').trim().split(',').map(Number);
    };
    const args=[];
    if(variant==='discard'||variant==='combined') args.push('discard_final=1');
    if(!rep) args.push('tmpdskfs_stats_enable=1');
    call('truncate','-s','4G',img);
    call('insmod',`./${variant}.ko`,...args);
    call('mount','-t','tmpdskfs',img,m);
    assert.equal(call('findmnt','-no','FSTYPE','-T',m),'tmpdskfs');
    if(state!=='idle'){
      const tar=`${process.argv[2]}/${state==='empty'?'empty':'data'}.tar`;
      for(const phase of ['remove','keep']){
        timing(phase+'Extract',()=>call('tar','xf',tar,'-C',m));
        if(['synced','cold','clean'].includes(state))timing(phase+'Sync',()=>call('sync','-f',m));
        if(state==='cold'||state==='clean')call('./drop',m,state);
        capture(phase);
        if(phase==='remove'){
          timing('rm',()=>call('rm','-rf',`${m}/node_modules`));
          capture('removed');
          assert(!fs.existsSync(`${m}/node_modules`));
        }
      }
    }
    capture('before');
    timing('umount',()=>call('umount',m));
    capture('after');
    row.putSuper=Number(read('clear_last_ns'))/1e6;
    timing('rmmod',()=>call('rmmod','tmpdskfs'));
    assert(!fs.existsSync(params));
    row.endAlloc=stat();
    fs.unlinkSync(img);
    fs.appendFileSync('measures/samples.jsonl',JSON.stringify(row)+'\n');
    if(rep===0)console.log(row);
  }
  console.log('complete',rep);
}
const errors=call('dmesg').split('\n').filter(s=>/BUG:|WARNING: CPU|Oops:|general protection fault/.test(s));
fs.writeFileSync('measures/errors.txt',errors.join('\n'));
assert.deepEqual(errors,[]);
