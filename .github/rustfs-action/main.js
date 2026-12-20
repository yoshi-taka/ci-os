// Mount one RustFS workspace on a GitHub-hosted Linux runner.
// Plain Node, no action toolkit dependency.
const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const startedNs = process.hrtime.bigint();
const actionPath = process.env.GITHUB_ACTION_PATH || path.resolve(__dirname, "../..");
const runnerTemp = process.env.RUNNER_TEMP || os.tmpdir();
const stateFile = path.join(runnerTemp, "rustfs-action-state.json");
const trustedRoot = path.join(actionPath, ".github/rustfs-action/trusted_root.jsonl");

// Step timings in milliseconds, recorded in the log and the `timings` output.
// `total_ms` runs from the first line of this action to the mounted workspace.
const timings = {};

function since(t0) {
  return Math.round((Number(process.hrtime.bigint() - t0) / 1e6) * 10) / 10;
}
function timing(name, t0) {
  timings[name] = since(t0);
  console.log(`rustfs-action: ${name}_ms=${timings[name]}`);
}
function timingsText() {
  const order = ["download", "verify", "build", "insmod", "mount", "total"];
  timings.total = since(startedNs);
  return order
    .filter((k) => timings[k] !== undefined)
    .map((k) => `${k}_ms=${timings[k]}`)
    .join(";");
}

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
function capture(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, { encoding: "utf8", ...opts });
  return {
    ok: r.status === 0,
    out: (r.stdout || "").trim(),
    err: (r.stderr || "").trim(),
  };
}
function unsupported(msg, fallback) {
  if (fallback) {
    warn(`RustFS workspace not mounted: ${msg}`);
    output("mounted", "false");
    output("fallback", "true");
    output("module-source", "fallback");
    output("timings", timingsText());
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
const githubToken = input("github-token");

// A prebuilt module is accepted only with an explicit hash pin. The automatic
// path below additionally verifies a GitHub artifact attestation, so a sha256
// fetched from the same release is consistency checking, not the trust anchor.
function verify_module(p, pin) {
  if (!fs.existsSync(p)) return "missing";
  if (!pin) return "missing sha256 pin";
  const tHash = process.hrtime.bigint();
  const actual = capture("sha256sum", [p]).out.split(/\s+/)[0].toLowerCase();
  console.log(`rustfs-action: hash_ms=${since(tHash)}`);
  if (actual !== pin.toLowerCase()) return `hash ${actual} != ${pin}`;
  const tMod = process.hrtime.bigint();
  const mi = capture("modinfo", [p]);
  console.log(`rustfs-action: modinfo_ms=${since(tMod)}`);
  if (!mi.ok) return "modinfo failed";
  const fields = {};
  for (const line of mi.out.split("\n")) {
    const i = line.indexOf(":");
    if (i > 0) fields[line.slice(0, i).trim()] = line.slice(i + 1).trim();
  }
  const vm = fields.vermagic || "";
  if (!vm.split(/\s+/).includes(release)) {
    return `vermagic "${vm}" is not ${release}`;
  }
  if (fields.name !== "rustfs_probe") {
    return "not rustfs_probe";
  }
  if (fields.rustfs_fs_rev !== fsRev) {
    return `fs revision "${fields.rustfs_fs_rev}" is not ${fsRev}`;
  }
  return null;
}

function verify_attestation(p, bundlePath) {
  if (!fs.existsSync(trustedRoot)) return "trusted root is missing";
  const t = process.hrtime.bigint();
  const ghOk = capture("gh", ["--version"]).ok;
  console.log(`rustfs-action: gh_version_ms=${since(t)}`);
  if (!ghOk) return "gh CLI is unavailable";
  const env = { ...process.env };
  if (githubToken) env.GH_TOKEN = githubToken;
  env.GH_NO_UPDATE_NOTIFIER = "1";
  env.GH_PROMPT_DISABLED = "1";
  const args = [
    "attestation",
    "verify",
    p,
    "--repo",
    expectedRepo,
    "--signer-workflow",
    `${expectedRepo}/.github/workflows/module-release.yml`,
    "--deny-self-hosted-runners",
    "--bundle",
    bundlePath,
    "--custom-trusted-root",
    trustedRoot,
  ];
  const t2 = process.hrtime.bigint();
  const r = spawnSync("gh", args, {
    encoding: "utf8",
    env,
    maxBuffer: 16 * 1024 * 1024,
  });
  console.log(`rustfs-action: gh_verify_ms=${since(t2)}`);
  if (r.status !== 0) {
    const detail = `${r.stderr || ""}${r.stdout || ""}`.trim().split("\n").slice(-2).join(" | ");
    return detail || "attestation verification failed";
  }
  return null;
}

async function fetchBuffer(url) {
  const res = await fetch(url, {
    headers: { "User-Agent": "rustfs-action" },
    signal: AbortSignal.timeout(15000),
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

async function fetch_release_module() {
  // Only auto-fetch when the action itself comes from the trusted repository,
  // so a fork cannot redirect the module source.
  if (process.env.GITHUB_ACTION_REPOSITORY !== expectedRepo) return null;
  const dir = path.join(runnerTemp, "rustfs-module");
  fs.mkdirSync(dir, { recursive: true });
  const name = `rustfs_probe-${release}-${arch}-r${fsRev}.ko`;
  const base = `https://github.com/${expectedRepo}/releases/download/modules`;
  const p = path.join(dir, name);
  const shaPath = `${p}.sha256`;
  const bundlePath = `${p}.attestation.jsonl`;
  const td = process.hrtime.bigint();
  let blobs;
  try {
    // Module, digest text and signed attestation bundle are fetched together.
    blobs = await Promise.all([
      fetchBuffer(`${base}/${name}`),
      fetchBuffer(`${base}/${name}.sha256`),
      fetchBuffer(`${base}/${name}.attestation.jsonl`),
    ]);
  } catch (e) {
    timing("download", td);
    console.log(`rustfs-action: no release module for ${release} (${arch}, r${fsRev}): ${e.message}`);
    return null;
  }
  fs.writeFileSync(p, blobs[0]);
  fs.writeFileSync(shaPath, blobs[1]);
  fs.writeFileSync(bundlePath, blobs[2]);
  timing("download", td);

  const tv = process.hrtime.bigint();
  const pin = blobs[1].toString("utf8").trim().split(/\s+/)[0];
  let why = verify_module(p, pin);
  if (!why) why = verify_attestation(p, bundlePath);
  timing("verify", tv);
  if (why) {
    warn(`release module rejected: ${why}`);
    return null;
  }
  console.log(`Using release module ${name} (${pin})`);
  return p;
}

function ensure_build_environment() {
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
}

async function main() {
  let moduleSource;
  if (prebuilt) {
    // A prebuilt module is accepted only when it is pinned by hash, reports the
    // running kernel's vermagic and FS revision, and is the expected module.
    // Nothing is loaded from an unpinned or shared-cache path. Building headers
    // or invoking rustc is intentionally not required on this path.
    const pin = input("prebuilt-sha256");
    if (!pin) unsupported("prebuilt-sha256 is required with prebuilt-module", fallback);
    const tv = process.hrtime.bigint();
    const why = verify_module(prebuilt, pin);
    timing("verify", tv);
    if (why) unsupported(`prebuilt module rejected: ${why}`, fallback);
    ko = prebuilt;
    moduleSource = "prebuilt";
    console.log(`Using prebuilt ${prebuilt}`);
  } else {
    const fromRelease = await fetch_release_module();
    if (fromRelease) {
      ko = fromRelease;
      moduleSource = "prebuilt";
    } else {
      // Only the source-build path needs kernel headers and rustc.
      ensure_build_environment();
      const tb = process.hrtime.bigint();
      if (!run("make", makeArgs)) {
        timing("build", tb);
        unsupported("module build failed", fallback);
      }
      timing("build", tb);
      moduleSource = "build";
    }
  }

  const ti = process.hrtime.bigint();
  const modArgs = ["insmod", ko, `rustfs_mem_blocks=${memBlocks}`];
  if (checkpoint) modArgs.push(`rustfs_checkpoint=${checkpoint}`);
  const insmodOk = run("sudo", modArgs);
  timing("insmod", ti);
  if (!insmodOk) {
    unsupported("module load failed (kernel mismatch or lockdown)", fallback);
  }
  state({ module: true, mounted: false });

  const tm = process.hrtime.bigint();
  const mountArgs = ["mount", "-t", "rustfs", source, mountPoint];
  const mountOk = run("sudo", mountArgs);
  timing("mount", tm);
  if (!mountOk) {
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
  output("module-source", moduleSource);
  output("timings", timingsText());
  console.log(`RustFS workspace mounted at ${mountPoint} (module-source=${moduleSource}, ${timingsText()})`);
}

main().catch((e) => fail(`unexpected action error: ${e && e.message ? e.message : e}`));
