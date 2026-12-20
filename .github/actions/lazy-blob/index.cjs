// Store or resolve a raw blob through the GitHub Actions cache service.
// Runs as a JavaScript action because ACTIONS_CACHE_URL and
// ACTIONS_RUNTIME_TOKEN are only exposed to actions, not shell steps.
// Uses the v1 `_apis/artifactcache` protocol, whose upload/download
// locations are Azure Blob signed URLs.
const fs = require("fs");
const { createHash } = require("crypto");

const command = process.env.INPUT_COMMAND;
const key = process.env.INPUT_KEY;
const blob = process.env.INPUT_BLOB;
const out = process.env.INPUT_OUT;
const base = process.env.ACTIONS_CACHE_URL;
const token = process.env.ACTIONS_RUNTIME_TOKEN;
if (!command || !key || !base || !token) {
  console.error("missing command/key/ACTIONS_CACHE_URL/ACTIONS_RUNTIME_TOKEN");
  process.exit(2);
}
const version = createHash("sha256").update("lazy-restore|1.0").digest("hex");
const _u = new URL(base);
console.log(`cache host=${_u.host} path=${_u.pathname} v2=${process.env.ACTIONS_CACHE_SERVICE_V2 || ""}`);
const auth = { authorization: `Bearer ${token}` };
const accept = { accept: "application/json;api-version=6.0-preview.1" };

function api(resource) {
  return base.replace(/\/?$/, "/") + "_apis/artifactcache/" + resource;
}

async function json(res, what) {
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`${what}: HTTP ${res.status} ${text.slice(0, 200)}`);
  }
  return text ? JSON.parse(text) : {};
}

(async () => {
  if (command === "put") {
    const data = fs.readFileSync(blob);
    const reserved = await json(
      await fetch(api("caches"), {
        method: "POST",
        headers: {
          ...auth,
          ...accept,
          "content-type": "application/json",
        },
        body: JSON.stringify({ key, version, cacheSize: data.length }),
      }),
      "reserve",
    );
    const id = reserved.cacheId;
    if (!id) {
      throw new Error(`reserve failed: ${JSON.stringify(reserved)}`);
    }
    const step = 32 * 1024 * 1024;
    for (let off = 0; off < data.length; off += step) {
      const part = data.subarray(off, Math.min(off + step, data.length));
      await json(
        await fetch(api(`caches/${id}`), {
          method: "PATCH",
          headers: {
            ...auth,
            "content-type": "application/octet-stream",
            "content-range": `bytes ${off}-${off + part.length - 1}/*`,
          },
          body: part,
        }),
        "upload",
      );
    }
    await json(
      await fetch(api(`caches/${id}`), {
        method: "POST",
        headers: {
          ...auth,
          ...accept,
          "content-type": "application/json",
        },
        body: JSON.stringify({ size: data.length }),
      }),
      "commit",
    );
    console.log(`uploaded ${data.length} bytes, cache id ${id}`);
  } else if (command === "url") {
    const q = `cache?keys=${encodeURIComponent(key)}&version=${version}`;
    const r = await json(
      await fetch(api(q), { method: "GET", headers: { ...auth, ...accept } }),
      "restore",
    );
    if (!r.archiveLocation) {
      throw new Error(`no entry: ${JSON.stringify(r).slice(0, 200)}`);
    }
    fs.writeFileSync(out, r.archiveLocation, { mode: 0o600 });
    const u = new URL(r.archiveLocation);
    console.log(`signed url host=${u.host} expiry=${u.searchParams.get("se")}`);
  } else {
    throw new Error(`unknown command ${command}`);
  }
})().catch((e) => {
  console.error(e.message || e);
  process.exit(1);
});
