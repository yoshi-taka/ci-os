// Run on a disposable hosted runner after the workflow's preparation step.
import fs from 'node:fs';
import {execFileSync} from 'node:child_process';
import {createHash, randomInt} from 'node:crypto';
import assert from 'node:assert/strict';
const tmp = process.env.RUNNER_TEMP, root = process.cwd();
const action = `${root}/.github/tmpdskfs-action`;
const cli = (cmd,args,opts={}) => execFileSync(cmd,args,{encoding:'utf8',timeout:90000,...opts}).trim();
const hash = path => createHash('sha256').update(fs.readFileSync(path)).digest('hex');
const teardown = process.env.TEARDOWN_AB==='1';
const fast=process.env.FAST_AB==='1';
const finalTest=process.env.FINAL_AB==='1';
const options={small:'small_write',medium:'small_write',discard:'disposable',combined:'disposable,small_write'};
const pinnedModes=finalTest?['integrated','final','custom']:fast?['integrated',...Object.keys(options)]:teardown?['integrated','discard','combined','evict']:['old','integrated'];
const pins=Object.fromEntries(pinnedModes.map(m=>[m,hash(`${m}.ko`)]));
const count = dir => fs.readdirSync(dir,{recursive:true}).length;
const expected = count(`${tmp}/project/node_modules`);
const sample = Buffer.alloc(1024*1024,0x5a), buf = Buffer.alloc(sample.length);
let digest;
for(let rep=1;rep<=5;rep++) {
  const order=fast||finalTest?['default',...pinnedModes,'ext4','tmpfs']:teardown?['default','integrated','evict','discard','combined','ext4']:['default','old','integrated','ext4','tmpfs'];
  for(let i=order.length-1;i;i--) {
    const j=randomInt(i+1);
    [order[i],order[j]]=[order[j],order[i]];
  }
  for(const mode of order) {
    const automatic=finalTest && mode!=='custom';
    const dir=fs.mkdtempSync(`${tmp}/paired-`), ws=`${dir}/ws`, img=automatic?`${dir}/tmpdskfs/backing.img`:`${dir}/backing`;
    const env={...process.env, RUNNER_TEMP:dir,GITHUB_OUTPUT:`${dir}/out`, GITHUB_ACTION_PATH:root,
      'INPUT_MOUNT-POINT':ws, INPUT_SOURCE:automatic?'':img, INPUT_FALLBACK:'false'};
    if(pins[mode]) Object.assign(env,{'INPUT_PREBUILT-MODULE':`${root}/${mode}.ko`,'INPUT_PREBUILT-SHA256':pins[mode]});
    const row={rep,mode,index:order.indexOf(mode)};
    if(fast)env.TEST_MOUNT=options[mode]||'';
    const measure=(key,fn)=>{
      const t=performance.now(), v=fn();
      row[key]=+(performance.now()-t).toFixed(2);
      return v;
    };
    const isAction=mode!=='ext4' && mode!=='tmpfs';
    const backing=()=>isAction ? fs.statSync(img).blocks*512 : null;
    const invoke=script=>cli(process.execPath,[`${action}/${script}.js`],{env});
    console.log('starting',rep,mode);
    measure('setup',()=>{
      fs.mkdirSync(ws);
      if(isAction) invoke('main');
      if(mode==='tmpfs') cli('sudo',['mount','-t','tmpfs','-o',`size=2G,uid=${process.getuid()}`,'tmpfs',ws]);
    });
    assert.equal(cli('findmnt',['-n','-o','FSTYPE','-T',ws]),isAction?'tmpdskfs':mode);
    if(isAction) {
      const out=fs.readFileSync(env.GITHUB_OUTPUT,'utf8');
      assert.match(out,/^mounted=true$/m);
      row.origin=out.match(/^module-origin=(.*)$/m)[1];
      if(pins[mode]) assert.equal(row.origin,'explicit');
      row.timings=out.match(/^timings=(.*)$/m)[1];
      if(teardown && (mode==='discard'||mode==='combined')){
        assert.equal(cli('sudo',['cat','/sys/module/tmpdskfs/parameters/discard_final']),'Y');
      }
    }
    const fixture=`${ws}/app`;
    const npm=(cwd,...args)=>cli('npm',args,{cwd,env:{...process.env,npm_config_cache:`${tmp}/packages`}});
    const install=cwd=>npm(cwd,'ci','--offline','--ignore-scripts','--no-audit','--no-fund');
    measure('copy',()=>cli('cp',['-R','experiments/bench/action_fixture',fixture]));
    measure('fixtureInstall',()=>install(fixture));
    measure('build',()=>npm(fixture,'run','build'));
    const test=measure('test',()=>npm(fixture,'test'));
    const result=test.match(/^ok .+$/m)?.[0];
    assert(result);
    digest??=result;
    assert.equal(result,digest);
    row.digest=result;
    row.fixtureBacking=backing();
    for(const name of ['package.json','package-lock.json']) fs.copyFileSync(`${tmp}/project/${name}`,`${ws}/${name}`);
    measure('npm',()=>install(ws));
    assert.equal(count(`${ws}/node_modules`),expected);
    row.entries=expected;
    measure('remove',()=>cli('rm',['-rf',`${ws}/node_modules`]));
    measure('restore',()=>cli('tar',['xf',`${tmp}/cache.tar`,'-C',ws]));
    assert.equal(count(`${ws}/node_modules`),expected);
    row.beforeHot=backing();
    if(process.env.INCLUDE_HOT==='1') measure('hot',()=>{
      for(let i=0;i<400;i++) {
        const fd=fs.openSync(`${ws}/object`,'wx+');
        sample.writeUInt32LE(i);
        assert.equal(fs.writeSync(fd,sample),sample.length);
        assert.equal(fs.readSync(fd,buf,0,buf.length,0),buf.length);
        assert(buf.equals(sample));
        fs.closeSync(fd);
        fs.unlinkSync(`${ws}/object`);
      }
    });
    row.afterHot=backing();
    measure('post',()=>{
      if(isAction) invoke('post');
      if(mode==='tmpfs') cli('sudo',['umount',ws]);
    });
    row.postAlloc=backing();
    assert(!fs.existsSync('/sys/module/tmpdskfs'));
    assert.equal(cli('findmnt',['-n','-o','FSTYPE','-T',ws]),'ext4');
    row.fixture=row.copy+row.fixtureInstall+row.build+row.test;
    row.ci=row.setup+row.fixture+row.npm+row.remove+row.restore+row.post;
    fs.appendFileSync('measurements/results.jsonl',JSON.stringify(row)+'\n');
    console.log(JSON.stringify(row));
    fs.rmSync(dir,{recursive:true});
  }
}
