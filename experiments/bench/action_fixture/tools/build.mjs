import fs from "fs";
import path from "path";
const root = process.cwd();
const dist = path.join(root, "dist");
fs.rmSync(dist, { recursive: true, force: true });
fs.mkdirSync(path.join(dist, "chunks"), { recursive: true });
const files = [];
for (const pkg of ["lib-alpha", "lib-beta"]) {
  const dir = path.join(root, "node_modules", pkg, "src");
  for (const name of fs.readdirSync(dir).sort()) {
    files.push({ name: pkg + "/" + name, data: fs.readFileSync(path.join(dir, name)) });
  }
}
const manifest = [];
for (let i = 0; i < 2400; i++) {
  const a = files[i % files.length];
  const b = files[(i * 17 + 3) % files.length];
  const name = "chunk-" + String(i).padStart(4, "0") + ".js";
  const body = "// " + a.name + " + " + b.name + "\n" + a.data.toString("utf8") + "\n" + b.data.toString("utf8") + "\n";
  fs.writeFileSync(path.join(dist, "chunks", name), body);
  manifest.push(name + " " + Buffer.byteLength(body));
}
fs.writeFileSync(path.join(dist, "manifest.txt"), manifest.join("\n") + "\n");
fs.writeFileSync(path.join(dist, "ready"), "ok\n");
console.log("built", manifest.length, "chunks");
