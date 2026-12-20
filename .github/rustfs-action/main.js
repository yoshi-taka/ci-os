// Mount one RustFS workspace on a GitHub-hosted Linux runner.
// Plain Node, no action toolkit dependency.
const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const actionPath = process.env.GITHUB_ACTION_PATH || path.resolve(__dirname, "../..");
const runnerTemp = process.env.RUNNER_TEMP || os.tmpdir();
const stateFile = path.join(runnerTemp, "rustfs-action-state.json");

function input(name, def = "") {
  const key = `INPUT_${name.replace(/ /g, "_").toUpperCase()}`;
  const v = process.env[key];
  return v === undefined || v === "" ? def : v.trim();
}
function output(name, value) {
  if (process.env.GITHUB_OUTPUT) {
    fs.appendFileSync(process.env.GITHUB_OUTPUT, `${name}=${value}\n`);
  }
}
function warn(msg) {
  console.log(`::warning::${msg}`);
}
function fail(msg) {
  console.log(`::error::${msg}`);
  process.exit(1);
}
function run(cmd, args, opts = {}) {
  return spawnSync(cmd, args, { stdio: "inherit", ...opts }).status === 0;
}
function capture(cmd, args) {
  const r = spawnSync(cmd, args, { encoding: "utf8" });
  return { ok: r.status === 0, out: (r.stdout || "").trim(), err: (r.stderr || "").trim() };
}
function unsupported(msg, fallback) {
  if (fallback) {
    warn(`RustFS workspace not mounted: ${msg}`);
    output("mounted", "false");
    output("fallback", "true");
    process.exit(0);
  }
  fail(msg);
}
function state(s) {
  fs.writeFileSync(stateFile, JSON.stringify(s));
}

const mountPoint = input("mount-point");
const fallback = input("fallback", "true") === "true";
const memBlocks = input("mem-blocks", "0");
const reuseBacking = input("reuse-backing", "false") === "true";
const checkpoint = input("checkpoint");
const source =
  input("source") || path.join(runnerTemp, "rustfs", "backing.img");

if (!mountPoint) unsupported("mount-point is required", fallback);
if (process.platform !== "linux") unsupported(`unsupported platform ${process.platform}`, fallback);
if (process.arch !== "x64" && process.arch !== "arm64") {
  unsupported(`unsupported architecture ${process.arch}`, fallback);
}
const release = os.release();
const arch = process.arch === "arm64" ? "arm64" : "x86_64";
const rustTarget = arch === "arm64" ? "aarch64-unknown-none" : "x86_64-unknown-none";
const hdr = `/lib/modules/${release}/build`;
if (!fs.existsSync(hdr)) {
  console.log(`Installing headers for ${release}`);
  run("sudo", ["apt-get", "update", "-qq"]);
  run("sudo", [
    "apt-get",
    "install",
    "-y",
    "-qq",
    `linux-headers-${release}`,
    "build-essential",
  ]);
  if (!fs.existsSync(hdr)) {
    unsupported(`kernel headers for ${release} are not available`, fallback);
  }
}
if (!capture("rustc", ["--version"]).ok) {
  unsupported("rustc is not installed", fallback);
}
capture("rustup", ["target", "add", rustTarget]);

// The mount point must be empty: mounting over an existing workspace would
// hide its data. The action never deletes anything below it.
fs.mkdirSync(mountPoint, { recursive: true });
if (fs.readdirSync(mountPoint).length !== 0) {
  unsupported(`${mountPoint} is not empty; refusing to hide it`, fallback);
}
if (checkpoint && !fs.existsSync(checkpoint)) {
  unsupported(`checkpoint ${checkpoint} does not exist`, fallback);
}
fs.mkdirSync(path.dirname(source), { recursive: true });
if (!fs.existsSync(source)) {
  run("truncate", ["-s", "4G", source]);
} else if (
  fs.statSync(source).size > 0 &&
  !checkpoint &&
  !reuseBacking
) {
  // Writing into an existing backing without a checkpoint would overwrite
  // whatever is there. Only an explicit reuse-backing (or an explicit
  // checkpoint that describes it) may do that.
  unsupported(
    `${source} is non-empty; pass reuse-backing: true to append to it`,
    fallback,
  );
}

console.log(`Building rustfs for ${release} (${arch})`);
const makeArgs = ["-j" + os.cpus().length, "-C", path.join(actionPath, "experiments/rust-freestanding/vfs_probe")];
if (arch === "arm64") makeArgs.push("ARCH=arm64");

let ko = path.join(actionPath, "experiments/rust-freestanding/vfs_probe/rustfs_probe.ko");
const prebuilt = input("prebuilt-module");
if (prebuilt) {
  // A prebuilt module is accepted only when it is pinned by hash, reports the
  // running kernel's vermagic and is the expected module. Nothing is loaded
  // from an unpinned or shared-cache path.
  const pin = input("prebuilt-sha256").toLowerCase();
  if (!pin) unsupported("prebuilt-sha256 is required with prebuilt-module", fallback);
  if (!fs.existsSync(prebuilt)) unsupported(`${prebuilt} does not exist`, fallback);
  const actual = capture("sha256sum", [prebuilt]).out.split(/\s+/)[0].toLowerCase();
  if (actual !== pin) unsupported(`prebuilt module hash ${actual} != ${pin}`, fallback);
  const vermagic = capture("modinfo", ["-F", "vermagic", prebuilt]);
  if (!vermagic.ok || !vermagic.out.includes(release)) {
    unsupported(`prebuilt module vermagic "${vermagic.out}" is not ${release}`, fallback);
  }
  if (capture("modinfo", ["-F", "name", prebuilt]).out !== "rustfs_probe") {
    unsupported("prebuilt module is not rustfs_probe", fallback);
  }
  ko = prebuilt;
  console.log(`Using prebuilt ${prebuilt} (${actual})`);
} else if (!run("make", makeArgs)) {
  unsupported("module build failed", fallback);
}

const modArgs = ["insmod", ko, `rustfs_mem_blocks=${memBlocks}`];
if (checkpoint) modArgs.push(`rustfs_checkpoint=${checkpoint}`);
if (!run("sudo", modArgs)) {
  unsupported("module load failed (kernel mismatch or lockdown)", fallback);
}
state({ module: true, mounted: false });

const mountArgs = ["mount", "-t", "rustfs", source, mountPoint];
if (!run("sudo", mountArgs)) {
  run("sudo", ["rmmod", "rustfs_probe"]);
  state({ module: false, mounted: false });
  unsupported("mount failed", fallback);
}
state({ module: true, mounted: true, mountPoint });
// The mount runs as root; hand the workspace root to the job user so later
// steps can write to it.
run("sudo", ["chown", `${process.getuid()}:${process.getgid()}`, mountPoint]);
output("mounted", "true");
output("fallback", "false");
console.log(`RustFS workspace mounted at ${mountPoint}`);
