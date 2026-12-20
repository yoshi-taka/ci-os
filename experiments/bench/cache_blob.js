// Store and resolve a raw blob through the GitHub Actions cache service.
// The service hands out Azure Blob signed URLs, so the blob format is ours
// (independent zstd frames) and HTTP Range works on restore.
//
// Usage: bun cache_blob.js <put|url> <key> [out-file]
// Needs ACTIONS_CACHE_URL and ACTIONS_RUNTIME_TOKEN.
const fs = require("fs");
const { createHash } = require("node:crypto");

const [cmd, key, out] = process.argv.slice(2);
const base = process.env.ACTIONS_CACHE_URL;
const token = process.env.ACTIONS_RUNTIME_TOKEN;
if (!cmd || !key || !base || !token) {
  console.error("usage: cache_blob.js <put|url> <key> [out]");
  process.exit(2);
}
const version = createHash("sha256").update("lazy-restore|1.0").digest("hex");
const svc = "github.actions.results.api.v1.CacheService";

async function call(method, body) {
  const r = await fetch(new URL(`/twirp/${svc}/${method}`, base), {
    method: "POST",
    headers: {
      authorization: `Bearer ${token}`,
      "content-type": "application/json",
      accept: "application/json",
    },
    body: JSON.stringify(body),
  });
  return r.json();
}

if (cmd === "put") {
  const blob = "/tmp/lazy-restore/blob.zst";
  const size = fs.statSync(blob).size;
  const c = await call("CreateCacheEntry", { key, version });
  if (!c.ok || !c.signed_upload_url) {
    console.error("create failed", JSON.stringify(c));
    process.exit(1);
  }
  const put = await fetch(c.signed_upload_url, {
    method: "PUT",
    headers: { "x-ms-blob-type": "BlockBlob" },
    body: Bun.file(blob),
  });
  if (!put.ok) {
    console.error("upload failed", put.status, await put.text());
    process.exit(1);
  }
  const fin = await call("FinalizeCacheEntryUpload", {
    key,
    version,
    size_bytes: String(size),
  });
  if (!fin.ok) {
    console.error("finalize failed", JSON.stringify(fin));
    process.exit(1);
  }
  console.log("uploaded", size, "entry", fin.entry_id);
} else if (cmd === "url") {
  const r = await call("GetCacheEntryDownloadURL", { key, version });
  if (!r.ok || !r.signed_download_url) {
    console.error("no entry", JSON.stringify(r));
    process.exit(1);
  }
  fs.writeFileSync(out || "/tmp/lazy-restore/url.txt", r.signed_download_url, {
    mode: 0o600,
  });
  const u = new URL(r.signed_download_url);
  console.log("host", u.host, "expiry", u.searchParams.get("se"));
} else {
  console.error("unknown command", cmd);
  process.exit(2);
}
