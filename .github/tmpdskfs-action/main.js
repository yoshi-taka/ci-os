// Mount one tmpdskfs workspace on a GitHub-hosted Linux runner.
// Plain Node, no action toolkit dependency.
const { spawnSync } = require("child_process");
const crypto = require("crypto");
const fs = require("fs");
const os = require("os");
const path = require("path");
const zlib = require("zlib");

const startedNs = process.hrtime.bigint();
const actionPath = process.env.GITHUB_ACTION_PATH || path.resolve(__dirname, "../..");
const runnerTemp = process.env.RUNNER_TEMP || os.tmpdir();
const stateFile = path.join(runnerTemp, "tmpdskfs-action-state.json");
const trustedRoot = path.join(actionPath, ".github/tmpdskfs-action/trusted_root.jsonl");

// Step timings in milliseconds, recorded in the log and the `timings` output.
// `total_ms` runs from the first line of this action to the mounted workspace.
const timings = {};
let moduleOrigin = "none";

function since(t0) {
  return Math.round((Number(process.hrtime.bigint() - t0) / 1e6) * 10) / 10;
}
function timing(name, t0) {
  timings[name] = since(t0);
  console.log(`tmpdskfs-action: ${name}_ms=${timings[name]}`);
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
    warn(`tmpdskfs workspace not mounted: ${msg}`);
    output("mounted", "false");
    output("fallback", "true");
    output("module-source", "fallback");
    output("module-origin", "none");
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
const reuseBacking = input("reuse-backing", "false") === "true";
const checkpoint = input("checkpoint");
const source =
  input("source") || path.join(runnerTemp, "tmpdskfs", "backing.img");

if (!mountPoint) unsupported("mount-point is required", fallback);
if (process.platform !== "linux") unsupported(`unsupported platform ${process.platform}`, fallback);
if (process.arch !== "x64" && process.arch !== "arm64") {
  unsupported(`unsupported architecture ${process.arch}`, fallback);
}
const release = os.release();
const arch = process.arch === "arm64" ? "arm64" : "x86_64";
const rustTarget = arch === "arm64" ? "aarch64-unknown-none-softfloat" : "x86_64-unknown-none";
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
let disposable = false;
fs.mkdirSync(path.dirname(source), { recursive: true });
if (!fs.existsSync(source)) {
  disposable = !input("source") && !checkpoint && !reuseBacking;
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
if (arch === "arm64") makeArgs.push("ARCH=arm64", `RUST_TARGET=${rustTarget}`);
let ko = path.join(actionPath, "experiments/rust-freestanding/vfs_probe/tmpdskfs.ko");
const prebuilt = input("prebuilt-module");
const expectedRepo = "yoshi-taka/tmpdskfs";
const fsRev = "1";

// A prebuilt module is accepted only with an explicit hash pin. The automatic
// path below additionally verifies a GitHub artifact attestation, so a sha256
// fetched from the same release is consistency checking, not the trust anchor.
function verify_module(p, pin) {
  if (!fs.existsSync(p)) return "missing";
  if (!pin) return "missing sha256 pin";
  const tHash = process.hrtime.bigint();
  const actual = capture("sha256sum", [p]).out.split(/\s+/)[0].toLowerCase();
  console.log(`tmpdskfs-action: hash_ms=${since(tHash)}`);
  if (actual !== pin.toLowerCase()) return `hash ${actual} != ${pin}`;
  const tMod = process.hrtime.bigint();
  const mi = capture("modinfo", [p]);
  console.log(`tmpdskfs-action: modinfo_ms=${since(tMod)}`);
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
  if (fields.name !== "tmpdskfs") {
    return "not tmpdskfs";
  }
  if (fields.tmpdskfs_fs_rev !== fsRev) {
    return `fs revision "${fields.tmpdskfs_fs_rev}" is not ${fsRev}`;
  }
  return null;
}

function verify_attestation(p, bundlePath) {
  // Verify the SLSA provenance attestation offline with Node crypto:
  // DSSE signature, Fulcio certificate chain, workflow SAN, Rekor signed
  // entry timestamp, and the subject digest bound to this exact file.
  if (!fs.existsSync(trustedRoot)) return "trusted root is missing";
  if (!fs.existsSync(bundlePath)) return "attestation bundle is missing";
  const moduleName = path.basename(p);
  let moduleSha;
  try {
    moduleSha = crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex");
  } catch (e) {
    return `cannot hash module: ${e.message}`;
  }
  const t0 = process.hrtime.bigint();
  let trLines;
  try {
    trLines = fs
      .readFileSync(trustedRoot, "utf8")
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean)
      .map((l) => JSON.parse(l));
  } catch (e) {
    return `cannot read trusted root: ${e.message}`;
  }
  const bundleLines = fs
    .readFileSync(bundlePath, "utf8")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  if (!bundleLines.length) return "empty attestation bundle";

  const expectedWorkflow = ".github/workflows/module-release.yml";
  const expectedPrefix = `URI:https://github.com/${expectedRepo}/${expectedWorkflow}@refs/heads/`;
  const expectedTag = `URI:https://github.com/${expectedRepo}/${expectedWorkflow}@refs/tags/`;
  const within = (cert, timeMs) => {
    const from = Date.parse(cert.validFrom);
    const to = Date.parse(cert.validTo);
    return Number.isFinite(from) && Number.isFinite(to) && timeMs >= from && timeMs <= to;
  };
  const chainValid = (leaf, timeMs, caList) => {
    for (const ca of caList) {
      const certs = ((ca.certChain && ca.certChain.certificates) || []).map(
        (c) => new crypto.X509Certificate(Buffer.from(c.rawBytes, "base64")),
      );
      if (!certs.length) continue;
      if (ca.validFor) {
        const s = Date.parse(ca.validFor.start);
        const e = ca.validFor.end ? Date.parse(ca.validFor.end) : Infinity;
        if (Number.isFinite(s) && timeMs < s) continue;
        if (Number.isFinite(e) && timeMs > e) continue;
      }
      for (let i = 0; i < certs.length; i++) {
        let issued = false;
        try {
          issued = leaf.checkIssued(certs[i]) && leaf.verify(certs[i].publicKey);
        } catch {
          issued = false;
        }
        if (!issued || !within(leaf, timeMs)) continue;
        let chainOk = true;
        for (let j = i; j < certs.length - 1 && chainOk; j++) {
          try {
            chainOk = certs[j].checkIssued(certs[j + 1]) && certs[j].verify(certs[j + 1].publicKey);
          } catch {
            chainOk = false;
          }
        }
        if (chainOk) return true;
      }
    }
    return false;
  };

  let lastReason = "no attestation matched";
  for (const line of bundleLines) {
    let bundle;
    try {
      bundle = JSON.parse(line);
    } catch {
      continue;
    }
    const vm = bundle.verificationMaterial;
    if (!vm || !vm.certificate || !vm.certificate.rawBytes) continue;
    let leaf;
    try {
      leaf = new crypto.X509Certificate(Buffer.from(vm.certificate.rawBytes, "base64"));
    } catch {
      continue;
    }
    const sans = (leaf.subjectAltName || "").split(/,\s*/).filter(Boolean);
    if (sans.length !== 1 || !(sans[0].startsWith(expectedPrefix) || sans[0].startsWith(expectedTag))) {
      lastReason = `certificate SAN "${leaf.subjectAltName || ""}" is not ${expectedRepo}/${expectedWorkflow}`;
      continue;
    }
    const ref = sans[0].split("@").pop();
    if (!ref.startsWith("refs/heads/") && !ref.startsWith("refs/tags/")) {
      lastReason = `certificate ref "${ref}" is not a branch or tag`;
      continue;
    }

    const envelope = bundle.dsseEnvelope;
    if (!envelope || !envelope.payload || !Array.isArray(envelope.signatures) || !envelope.signatures.length) {
      lastReason = "missing DSSE envelope";
      continue;
    }
    const payload = Buffer.from(envelope.payload, "base64");
    const payloadType = envelope.payloadType || "";
    const sig = Buffer.from(envelope.signatures[0].sig, "base64");
    const pae = Buffer.concat([
      Buffer.from(`DSSEv1 ${Buffer.byteLength(payloadType)} ${payloadType} ${payload.length} `),
      payload,
    ]);
    let dsseOk = false;
    try {
      dsseOk = crypto.verify("sha256", pae, { key: leaf.publicKey, dsaEncoding: "der" }, sig);
    } catch {
      dsseOk = false;
    }
    if (!dsseOk) {
      lastReason = "DSSE signature does not verify";
      continue;
    }

    let stmt;
    try {
      stmt = JSON.parse(payload.toString("utf8"));
    } catch {
      lastReason = "attestation payload is not JSON";
      continue;
    }
    if (stmt.predicateType !== "https://slsa.dev/provenance/v1") {
      lastReason = `unexpected predicate ${stmt.predicateType}`;
      continue;
    }
    const subjects = Array.isArray(stmt.subject) ? stmt.subject : [];
    if (
      !subjects.some(
        (s) =>
          s &&
          s.name === moduleName &&
          s.digest &&
          String(s.digest.sha256 || "").toLowerCase() === moduleSha,
      )
    ) {
      lastReason = "subject digest does not match the module";
      continue;
    }
    const bd = stmt.predicate && stmt.predicate.buildDefinition;
    const wf = bd && bd.externalParameters && bd.externalParameters.workflow;
    const gh = bd && bd.internalParameters && bd.internalParameters.github;
    if (
      !wf ||
      wf.repository !== `https://github.com/${expectedRepo}` ||
      wf.path !== expectedWorkflow ||
      !gh ||
      gh.runner_environment !== "github-hosted"
    ) {
      lastReason = "provenance workflow or runner environment is not allowed";
      continue;
    }

    const te = (vm.tlogEntries || [])[0];
    if (!te || !te.inclusionPromise || !te.inclusionPromise.signedEntryTimestamp || !te.canonicalizedBody) {
      lastReason = "missing Rekor signed entry timestamp";
      continue;
    }
    const integratedTime = Number(te.integratedTime);
    const logIndex = Number(te.logIndex);
    const logIdB64 = te.logId && te.logId.keyId;
    if (!Number.isFinite(integratedTime) || !Number.isFinite(logIndex) || !logIdB64) {
      lastReason = "invalid Rekor log entry";
      continue;
    }
    const logIdHex = Buffer.from(logIdB64, "base64").toString("hex");
    let setOk = false;
    for (const tr of trLines) {
      const tlog = (tr.tlogs || []).find((t) => t.logId && t.logId.keyId === logIdB64);
      if (!tlog || !tlog.publicKey || !tlog.publicKey.rawBytes) continue;
      if (tlog.validFor) {
        const s = Date.parse(tlog.validFor.start);
        const e = tlog.validFor.end ? Date.parse(tlog.validFor.end) : Infinity;
        if (Number.isFinite(s) && integratedTime * 1000 < s) continue;
        if (Number.isFinite(e) && integratedTime * 1000 > e) continue;
      }
      const signed = Buffer.from(
        JSON.stringify({
          body: te.canonicalizedBody,
          integratedTime,
          logID: logIdHex,
          logIndex,
        }),
      );
      try {
        const key = crypto.createPublicKey({
          key: Buffer.from(tlog.publicKey.rawBytes, "base64"),
          format: "der",
          type: "spki",
        });
        if (
          crypto.verify(
            "sha256",
            signed,
            { key, dsaEncoding: "der" },
            Buffer.from(te.inclusionPromise.signedEntryTimestamp, "base64"),
          )
        ) {
          setOk = true;
          break;
        }
      } catch {
        // try the next trusted log
      }
    }
    if (!setOk) {
      lastReason = "Rekor signed entry timestamp does not verify";
      continue;
    }

    try {
      const body = JSON.parse(Buffer.from(te.canonicalizedBody, "base64").toString("utf8"));
      const spec = body.spec || {};
      const ph = spec.payloadHash || {};
      const sigs = Array.isArray(spec.signatures) ? spec.signatures : [];
      const payloadHash = crypto.createHash("sha256").update(payload).digest("hex");
      if (
        String(ph.algorithm || "").toLowerCase() !== "sha256" ||
        String(ph.value || "").toLowerCase() !== payloadHash
      ) {
        lastReason = "Rekor entry payload hash does not match";
        continue;
      }
      const matched = sigs.find((s) => s.signature === envelope.signatures[0].sig && s.verifier);
      if (!matched) {
        lastReason = "Rekor entry signature does not match the DSSE envelope";
        continue;
      }
      const verifierCert = new crypto.X509Certificate(Buffer.from(matched.verifier, "base64"));
      if (!verifierCert.raw.equals(leaf.raw)) {
        lastReason = "Rekor entry certificate does not match";
        continue;
      }
    } catch {
      lastReason = "Rekor entry body is invalid";
      continue;
    }

    const caLists = trLines.flatMap((tr) => tr.certificateAuthorities || []);
    if (!chainValid(leaf, integratedTime * 1000, caLists)) {
      lastReason = "certificate chain is not trusted";
      continue;
    }
    console.log(`tmpdskfs-action: sigstore_verify_ms=${since(t0)}`);
    return null;
  }
  return lastReason;
}

async function fetchBuffer(url) {
  const res = await fetch(url, {
    headers: { "User-Agent": "tmpdskfs-action" },
    signal: AbortSignal.timeout(15000),
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

// A single *.bundle contains the module bytes, its sha256 and the signed
// attestation JSONL. Decoding does not skip verification: the caller still
// checks the module hash, modinfo compatibility and the Sigstore attestation
// bound to the extracted module bytes.
function decode_module_bundle(raw, expectedName) {
  let doc;
  try {
    doc = JSON.parse(zlib.gunzipSync(raw).toString("utf8"));
  } catch (e) {
    return { error: `cannot decode module bundle: ${e.message}` };
  }
  if (!doc || doc.format !== "tmpdskfs-module-bundle/1") {
    return { error: "unexpected module bundle format" };
  }
  if (doc.name !== expectedName) {
    return { error: `bundle module name "${doc.name}" is not ${expectedName}` };
  }
  if (typeof doc.sha256 !== "string" || !/^[0-9a-fA-F]{64}$/.test(doc.sha256)) {
    return { error: "invalid bundle sha256" };
  }
  if (
    typeof doc.module_b64 !== "string" ||
    typeof doc.attestation_jsonl !== "string" ||
    !doc.attestation_jsonl.trim()
  ) {
    return { error: "module bundle is missing module or attestation data" };
  }
  let moduleBytes;
  try {
    moduleBytes = Buffer.from(doc.module_b64, "base64");
  } catch (e) {
    return { error: `cannot decode bundled module: ${e.message}` };
  }
  if (!moduleBytes.length) return { error: "bundled module is empty" };
  const digest = crypto.createHash("sha256").update(moduleBytes).digest("hex");
  if (digest !== doc.sha256.toLowerCase()) {
    return { error: `bundle module sha256 mismatch (${digest} != ${doc.sha256})` };
  }
  return {
    moduleBytes,
    sha256: digest,
    attestation: doc.attestation_jsonl,
  };
}

function materialize_module_bundle(raw, expectedName) {
  const decoded = decode_module_bundle(raw, expectedName);
  if (decoded.error) {
    warn(decoded.error);
    return null;
  }
  const dir = path.join(runnerTemp, "tmpdskfs-module");
  fs.mkdirSync(dir, { recursive: true });
  const p = path.join(dir, expectedName);
  const attestationPath = `${p}.attestation.jsonl`;
  fs.writeFileSync(p, decoded.moduleBytes);
  fs.writeFileSync(attestationPath, decoded.attestation);
  return { p, attestationPath, sha256: decoded.sha256 };
}

function verify_materialized_module(m, label) {
  let why = verify_module(m.p, m.sha256);
  if (!why) why = verify_attestation(m.p, m.attestationPath);
  if (why) {
    warn(`${label} rejected: ${why}`);
    return null;
  }
  return m.p;
}

function load_bundled_module() {
  const name = `tmpdskfs-${release}-${arch}-r${fsRev}.ko`;
  const bundlePath = path.join(
    actionPath,
    ".github/tmpdskfs-action/modules",
    name.replace(/\.ko$/, ".bundle"),
  );
  if (!fs.existsSync(bundlePath)) return null;
  const tv = process.hrtime.bigint();
  let raw;
  try {
    raw = fs.readFileSync(bundlePath);
  } catch (e) {
    warn(`bundled module unreadable: ${e.message}`);
    return null;
  }
  const m = materialize_module_bundle(raw, name);
  const p = m ? verify_materialized_module(m, `bundled module ${name}`) : null;
  timing("verify", tv);
  if (!p) return null;
  console.log(`Using bundled module ${name} (${m.sha256})`);
  return p;
}

async function fetch_release_module() {
  // Only auto-fetch when the action itself comes from the trusted repository,
  // so a fork cannot redirect the module source.
  if (process.env.GITHUB_ACTION_REPOSITORY !== expectedRepo) return null;
  const name = `tmpdskfs-${release}-${arch}-r${fsRev}.ko`;
  const bundleName = name.replace(/\.ko$/, ".bundle");
  const dir = path.join(runnerTemp, "tmpdskfs-module");
  fs.mkdirSync(dir, { recursive: true });
  const base = `https://github.com/${expectedRepo}/releases/download/modules`;
  const td = process.hrtime.bigint();

  // Prefer the single distribution bundle (one request, contains module,
  // sha256 and signed attestation). Older releases without a bundle fall back
  // to the legacy three assets.
  let rawBundle = null;
  try {
    rawBundle = await fetchBuffer(`${base}/${bundleName}`);
  } catch (e) {
    console.log(
      `tmpdskfs-action: no release module bundle for ${release} (${arch}, r${fsRev}): ${e.message}; trying legacy assets`,
    );
  }
  if (rawBundle) {
    timing("download", td);
    const tv = process.hrtime.bigint();
    const m = materialize_module_bundle(rawBundle, name);
    const p = m ? verify_materialized_module(m, `release module ${name}`) : null;
    timing("verify", tv);
    if (!p) return null;
    console.log(`Using release module bundle ${bundleName} (${m.sha256})`);
    return p;
  }

  const p = path.join(dir, name);
  const shaPath = `${p}.sha256`;
  const bundlePath = `${p}.attestation.jsonl`;
  let blobs;
  try {
    // Legacy layout: module, digest text and signed attestation fetched together.
    blobs = await Promise.all([
      fetchBuffer(`${base}/${name}`),
      fetchBuffer(`${base}/${name}.sha256`),
      fetchBuffer(`${base}/${name}.attestation.jsonl`),
    ]);
  } catch (e) {
    timing("download", td);
    console.log(`tmpdskfs-action: no release module for ${release} (${arch}, r${fsRev}): ${e.message}`);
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
    moduleOrigin = "explicit";
    console.log(`Using prebuilt ${prebuilt}`);
  } else {
    const bundled = load_bundled_module();
    if (bundled) {
      ko = bundled;
      moduleSource = "prebuilt";
      moduleOrigin = "bundled";
    } else {
      const fromRelease = await fetch_release_module();
      if (fromRelease) {
        ko = fromRelease;
        moduleSource = "prebuilt";
        moduleOrigin = "release";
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
        moduleOrigin = "build";
      }
    }
  }

  const ti = process.hrtime.bigint();
  const modArgs = ["insmod", ko, ];
  if (checkpoint) modArgs.push(`tmpdskfs_checkpoint=${checkpoint}`);
  const insmodOk = run("sudo", modArgs);
  timing("insmod", ti);
  if (!insmodOk) {
    unsupported("module load failed (kernel mismatch or lockdown)", fallback);
  }
  state({ module: true, mounted: false });

  const tm = process.hrtime.bigint();
  const mountArgs = ["mount", "-t", "tmpdskfs", source, mountPoint];
  if (disposable) mountArgs.splice(1, 0, "-o", "disposable");
  const mountOk = run("sudo", mountArgs);
  timing("mount", tm);
  if (!mountOk) {
    run("sudo", ["rmmod", "tmpdskfs"]);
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
  output("module-origin", moduleOrigin);
  output("timings", timingsText());
  console.log(`tmpdskfs workspace mounted at ${mountPoint} (module-source=${moduleSource}, module-origin=${moduleOrigin}, ${timingsText()})`);
}

main().catch((e) => fail(`unexpected action error: ${e && e.message ? e.message : e}`));
