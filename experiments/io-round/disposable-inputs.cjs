// Run with the path to the candidate's .github/tmpdskfs-action/main.js.
// Only check argument selection. The Linux runner verifies real mounts.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const vm = require('node:vm');
const source = fs.readFileSync(process.argv[2], 'utf8');
for (const [label, inputs, existing] of [
  ['automatic', {}],
  ['existing empty file', {}, true],
  ['caller path', { INPUT_SOURCE: '/custom' }],
  ['checkpoint', { INPUT_CHECKPOINT: '/image' }],
  ['reuse', { 'INPUT_REUSE-BACKING': 'true' }],
]) {
  let mount;
  const env = {
    RUNNER_TEMP: '/runner',
    'INPUT_MOUNT-POINT': '/ws',
    'INPUT_PREBUILT-MODULE': '/module',
    'INPUT_PREBUILT-SHA256': 'abc',
    ...inputs,
  };
  const files = {
    mkdirSync() {}, writeFileSync() {}, readdirSync: () => [],
    existsSync: p => p === '/module' || p === '/image' || !!existing,
    statSync: () => ({ size: 0 }),
  };
  const commands = {
    spawnSync(cmd, args) {
      if (cmd === 'sudo' && args[0] === 'mount') mount = args;
      const info = `name: tmpdskfs\nvermagic: ${os.release()}\ntmpdskfs_fs_rev: 1`;
      return { status: 0, stdout: cmd === 'sha256sum' ? 'abc' : info };
    },
  };
  vm.runInNewContext(source, {
    __dirname: process.cwd(),
    require: name => name === 'fs' ? files : name === 'child_process' ? commands : require(name),
    process: { ...process, platform: 'linux', env, exit: () => assert.fail(label) },
    console: { log() {} },
  });
  assert(mount, label);
  assert.equal(mount.includes('disposable'), label === 'automatic', label);
}
