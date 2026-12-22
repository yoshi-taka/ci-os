// Store or resolve a raw blob through the GitHub Actions cache service.
// Runs as a JavaScript action because the cache endpoint and runtime token
// are only exposed to actions, not shell steps.
//
// v2 (ACTIONS_CACHE_SERVICE_V2): Twirp/JSON at ACTIONS_RESULTS_URL.
// v1: `_apis/artifactcache` at ACTIONS_CACHE_URL.
// Both hand out Azure Blob signed URLs for the actual bytes.
const fs = require("fs");
const { createHash } = require("crypto");

const command = process.env.INPUT_COMMAND;
const key = process.env.INPUT_KEY;
const blob = process.env.INPUT_BLOB;
const out = process.env.INPUT_OUT;
const v2 = !!process.env.ACTIONS_CACHE_SERVICE_V2;
const base = v2
  ? process.env.ACTIONS_RESULTS_URL
  : process.env.ACTIONS_CACHE_URL || process.env.ACTIONS_RESULTS_URL;
const token = process.env.ACTIONS_RUNTIME_TOKEN;
if (!command || !key || !base || !token) {
  console.error("missing command/key/cache url/ACTIONS_RUNTIME_TOKEN");
  process.exit(2);
}
const version = createHash("sha256").update("lazy-restore|1.0").digest("hex");
const u0 = new URL(base);
console.log(`protocol=${v2 ? "v2" : "v1"} host=${u0.host} path=${u0.pathname}`);

const svc = "github.actions.results.api.v1.CacheService";
const auth = { authorization: `Bearer ${token}` };
const accept = { accept: "application/json;api-version=6.0-preview.1" };

async function twirp(method, body) {
  const url = new URL(`/twirp/${svc}/${method}`, base);
  const r = await fetch(url, {
    method: "POST",
    headers: { ...auth, "content-type": "application/json", accept: "application/json" },
    body: JSON.stringify(body),
  });
  const text = await r.text();
  if (!r.ok) {
    throw new Error(`${method}: HTTP ${r.status} ${text.slice(0, 160)}`);
  }
  return text ? JSON.parse(text) : {};
}

function api(resource) {
  return base.replace(/\/?$/, "/") + "_apis/artifactcache/" + resource;
}

async function v1json(res, what) {
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`${what}: HTTP ${res.status} ${text.slice(0, 160)}`);
  }
  return text ? JSON.parse(text) : {};
}

async function putV2(data) {
  const c = await twirp("CreateCacheEntry", { key, version });
  if (!c.ok || !c.signed_upload_url) {
    throw new Error(`create failed: ${JSON.stringify(c)}`);
  }
  const r = await fetch(c.signed_upload_url, {
    method: "PUT",
    headers: { "x-ms-blob-type": "BlockBlob", "content-length": String(data.length) },
    body: data,
  });
  if (!r.ok) {
    throw new Error(`azure upload: HTTP ${r.status} ${(await r.text()).slice(0, 160)}`);
  }
  const fin = await twirp("FinalizeCacheEntryUpload", {
    key,
    version,
    size_bytes: String(data.length),
  });
  if (!fin.ok) {
    throw new Error(`finalize failed: ${JSON.stringify(fin)}`);
  }
  console.log(`uploaded ${data.length} bytes, entry ${fin.entry_id}`);
}

async function putV1(data) {
  const reserved = await v1json(
    await fetch(api("caches"), {
      method: "POST",
      headers: { ...auth, ...accept, "content-type": "application/json" },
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
    await v1json(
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
  await v1json(
    await fetch(api(`caches/${id}`), {
      method: "POST",
      headers: { ...auth, ...accept, "content-type": "application/json" },
      body: JSON.stringify({ size: data.length }),
    }),
    "commit",
  );
  console.log(`uploaded ${data.length} bytes, cache id ${id}`);
}

async function urlV2() {
  const r = await twirp("GetCacheEntryDownloadURL", { key, version });
  if (!r.ok || !r.signed_download_url) {
    throw new Error(`no entry: ${JSON.stringify(r).slice(0, 160)}`);
  }
  return r.signed_download_url;
}

async function urlV1() {
  const q = `cache?keys=${encodeURIComponent(key)}&version=${version}`;
  const r = await v1json(
    await fetch(api(q), { method: "GET", headers: { ...auth, ...accept } }),
    "restore",
  );
  if (!r.archiveLocation) {
    throw new Error(`no entry: ${JSON.stringify(r).slice(0, 160)}`);
  }
  return r.archiveLocation;
}

(async () => {
  if (command === "put") {
    const data = fs.readFileSync(blob);
    if (v2) await putV2(data);
    else await putV1(data);
  } else if (command === "url") {
    const url = v2 ? await urlV2() : await urlV1();
    fs.writeFileSync(out, url, { mode: 0o600 });
    const u = new URL(url);
    console.log(`signed url host=${u.host} expiry=${u.searchParams.get("se")}`);
  } else {
    throw new Error(`unknown command ${command}`);
  }
})().catch((e) => {
  console.error(e.message || e);
  process.exit(1);
});
