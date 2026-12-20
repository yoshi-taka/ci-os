// Cleanup for the RustFS workspace action: unmount what main mounted and
// unload the module. Backing files and checkpoints are left untouched.
const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const stateFile = path.join(process.env.RUNNER_TEMP || os.tmpdir(), "rustfs-action-state.json");
if (!fs.existsSync(stateFile)) {
  process.exit(0);
}
let s = {};
try {
  s = JSON.parse(fs.readFileSync(stateFile, "utf8"));
} catch {
  process.exit(0);
}
function run(cmd, args) {
  return spawnSync(cmd, args, { stdio: "inherit" }).status === 0;
}
if (s.mounted && s.mountPoint) {
  run("sudo", ["umount", s.mountPoint]);
}
if (s.module) {
  run("sudo", ["rmmod", "rustfs_probe"]);
}
fs.rmSync(stateFile, { force: true });
