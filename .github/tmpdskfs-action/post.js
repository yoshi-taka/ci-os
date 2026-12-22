// Cleanup for the tmpdskfs workspace action: unmount what main mounted and
// unload the module. Backing files and checkpoints are left untouched.
const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const stateFile = path.join(process.env.RUNNER_TEMP || os.tmpdir(), "tmpdskfs-action-state.json");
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
function unescapeMountPath(p) {
  return p.replace(/\\([0-7]{3})/g, (_, oct) => String.fromCharCode(parseInt(oct, 8)));
}
// Only unmount the exact path if it is still a tmpdskfs mount. A different
// filesystem mounted at the same path, or an already unmounted path, belongs
// to someone else and must not be touched.
function isTmpdskfsMount(mountPoint) {
  let text;
  try {
    text = fs.readFileSync("/proc/self/mountinfo", "utf8");
  } catch {
    return false;
  }
  for (const line of text.split("\n")) {
    if (!line) continue;
    const sep = line.indexOf(" - ");
    if (sep < 0) continue;
    const left = line.slice(0, sep).split(" ");
    const right = line.slice(sep + 3).split(" ");
    if (left.length < 5) continue;
    const mp = unescapeMountPath(left[4]);
    if (mp === mountPoint && right[0] === "tmpdskfs") return true;
  }
  return false;
}
if (s.mounted && s.mountPoint && isTmpdskfsMount(s.mountPoint)) {
  run("sudo", ["umount", s.mountPoint]);
}
if (s.module) {
  run("sudo", ["rmmod", "tmpdskfs"]);
}
fs.rmSync(stateFile, { force: true });
