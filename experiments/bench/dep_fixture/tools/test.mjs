import fs from "fs";
import path from "path";
import { createRequire } from "module";
const require = createRequire(import.meta.url);
const _ = require("lodash");
const semver = require("semver");
const debug = require("debug");
const root = process.cwd();
const dist = path.join(root, "dist");
const manifest = fs.readFileSync(path.join(dist, "manifest.txt"), "utf8").trim().split("\n");
if (manifest.length !== 600) throw new Error("manifest length");
for (const line of manifest) {
  const [name, bytes] = line.split(" ");
  const data = fs.readFileSync(path.join(dist, "chunks", name));
  if (data.length !== Number(bytes)) throw new Error("size " + name);
}
if (!_.isEqual([1, 2, 3], [1, 2, 3])) throw new Error("lodash");
if (!semver.gt("1.2.0", "1.1.0")) throw new Error("semver");
const log = debug("ci-os:test");
if (typeof log !== "function") throw new Error("debug");
if (fs.readFileSync(path.join(dist, "ready"), "utf8").trim() !== "ok") throw new Error("ready");
console.log("ok", manifest.length, _.VERSION, semver.valid("1.2.3"));
