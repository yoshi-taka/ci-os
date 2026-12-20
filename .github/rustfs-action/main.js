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

const makeArgs = ["-j" + os.cpus().length, "-C", path.join(actionPath, "experiments/rust-freestanding/vfs_probe")];
if (arch === "arm64") makeArgs.push("ARCH=arm64");
let ko = path.join(actionPath, "experiments/rust-freestanding/vfs_probe/rustfs_probe.ko");
const prebuilt = input("prebuilt-module");
const expectedRepo = "yoshi-taka/ci-os";
const fsRev = "1";

// A prebuilt module is accepted only with an explicit hash pin. The automatic
// path below uses the same checks plus an independently computed digest.
function verify_module(p, pin) {
  if (!fs.existsSync(p)) return "missing";
  const actual = capture("sha256sum", [p]).out.split(/\s+/)[0].toLowerCase();
  if (pin && actual !== pin.toLowerCase()) return `hash ${actual} != ${pin}`;
  const vm = capture("modinfo", ["-F", "vermagic", p]);
  if (!vm.ok || !vm.out.includes(release)) return `vermagic "${vm.out}" is not ${release}`;
  if (capture("modinfo", ["-F", "name", p]).out !== "rustfs_probe") return "not rustfs_probe";
  return null;
}

function fetch_release_module() {
  // Only auto-fetch when the action itself comes from the trusted repository,
  // so a fork cannot redirect the module source.
  if (process.env.GITHUB_ACTION_REPOSITORY !== expectedRepo) return null;
  const dir = path.join(runnerTemp, "rustfs-module");
  fs.mkdirSync(dir, { recursive: true });
  const name = `rustfs_probe-${release}-${arch}-r${fsRev}.ko`;
  const base = "https://github.com/yoshi-taka/ci-os/releases/download/modules";
  const p = path.join(dir, name);
  const get = (u, o) => spawnSync("curl", ["-fsSL", u, "-o", o]).status === 0;
  if (!get(`${base}/${name}`, p)) return null;
  if (!get(`${base}/${name}.sha256`, `${p}.sha256`)) return null;
  const pin = fs.readFileSync(`${p}.sha256`, "utf8").trim().split(/\s+/)[0];
  const why = verify_module(p, pin);
  if (why) {
    console.log(`::warning::release module rejected: ${why}`);
    return null;
  }
  console.log(`Using release module ${name} (${pin})`);
  return p;
}

if (prebuilt) {
  // A prebuilt module is accepted only when it is pinned by hash, reports the
  // running kernel's vermagic and is the expected module. Nothing is loaded
  // from an unpinned or shared-cache path.
  const pin = input("prebuilt-sha256");
  if (!pin) unsupported("prebuilt-sha256 is required with prebuilt-module", fallback);
  const why = verify_module(prebuilt, pin);
  if (why) unsupported(`prebuilt module rejected: ${why}`, fallback);
  ko = prebuilt;
  console.log(`Using prebuilt ${prebuilt}`);
} else {
  const fromRelease = fetch_release_module();
  if (fromRelease) {
    ko = fromRelease;
  } else if (!run("make", makeArgs)) {
    unsupported("module build failed", fallback);
  }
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
