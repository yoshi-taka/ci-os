import fs from "fs";
import path from "path";
import crypto from "crypto";
const root = process.cwd();
const dist = path.join(root, "dist");
const manifest = fs.readFileSync(path.join(dist, "manifest.txt"), "utf8").trim().split("\n");
if (manifest.length !== 2400) throw new Error("manifest length");
let total = 0;
let digest = crypto.createHash("sha256");
for (const line of manifest) {
  const [name, bytes] = line.split(" ");
  const data = fs.readFileSync(path.join(dist, "chunks", name));
  if (data.length !== Number(bytes)) throw new Error("size " + name);
  total += data.length;
  digest.update(data);
}
const libs = [];
for (const pkg of ["lib-alpha", "lib-beta"]) {
  const pkgJson = JSON.parse(fs.readFileSync(path.join(root, "node_modules", pkg, "package.json"), "utf8"));
  if (pkgJson.name !== pkg) throw new Error("bad package " + pkg);
  libs.push(pkgJson.name);
}
if (fs.readFileSync(path.join(dist, "ready"), "utf8").trim() !== "ok") throw new Error("not ready");
console.log("ok", total, digest.digest("hex").slice(0, 16), libs.join(","));
