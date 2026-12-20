// Store or resolve a raw blob through the GitHub Actions cache service.
// Runs as a JavaScript action because ACTIONS_CACHE_URL and
// ACTIONS_RUNTIME_TOKEN are only exposed to actions, not shell steps.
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

(async () => {
  if (command === "put") {
    const data = fs.readFileSync(blob);
    const c = await call("CreateCacheEntry", { key, version });
    if (!c.ok || !c.signed_upload_url) {
      throw new Error(`create failed: ${JSON.stringify(c)}`);
    }
    const put = await fetch(c.signed_upload_url, {
      method: "PUT",
      headers: {
        "x-ms-blob-type": "BlockBlob",
        "content-length": String(data.length),
      },
      body: data,
    });
    if (!put.ok) {
      throw new Error(`upload failed: ${put.status} ${await put.text()}`);
    }
    const fin = await call("FinalizeCacheEntryUpload", {
      key,
      version,
      size_bytes: String(data.length),
    });
    if (!fin.ok) {
      throw new Error(`finalize failed: ${JSON.stringify(fin)}`);
    }
    console.log(`uploaded ${data.length} bytes, entry ${fin.entry_id}`);
  } else if (command === "url") {
    const r = await call("GetCacheEntryDownloadURL", { key, version });
    if (!r.ok || !r.signed_download_url) {
      throw new Error(`no entry: ${JSON.stringify(r)}`);
    }
    fs.writeFileSync(out, r.signed_download_url, { mode: 0o600 });
    const u = new URL(r.signed_download_url);
    console.log(`signed url host=${u.host} expiry=${u.searchParams.get("se")}`);
  } else {
    throw new Error(`unknown command ${command}`);
  }
})().catch((e) => {
  console.error(e.message || e);
  process.exit(1);
});
