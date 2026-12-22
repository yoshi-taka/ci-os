import fs from "fs";
import path from "path";
const root = process.cwd();
const dist = path.join(root, "dist");
fs.rmSync(dist, { recursive: true, force: true });
fs.mkdirSync(path.join(dist, "chunks"), { recursive: true });
const packages = ["debug", "lodash", "semver"];
const files = [];
for (const pkg of packages) {
  const dir = path.join(root, "node_modules", pkg);
  for (const name of fs.readdirSync(dir).sort()) {
    const p = path.join(dir, name);
    if (fs.statSync(p).isFile()) files.push(fs.readFileSync(p));
  }
}
const manifest = [];
for (let i = 0; i < 600; i++) {
  const data = files[i % files.length];
  const name = "chunk-" + String(i).padStart(4, "0") + ".bin";
  const body = Buffer.concat([data, Buffer.from("\n#" + i + "\n")]);
  fs.writeFileSync(path.join(dist, "chunks", name), body);
  manifest.push(name + " " + body.length);
}
fs.writeFileSync(path.join(dist, "manifest.txt"), manifest.join("\n") + "\n");
fs.writeFileSync(path.join(dist, "ready"), "ok\n");
console.log("built", manifest.length, "chunks");
