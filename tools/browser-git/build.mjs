import { build } from "esbuild";
import { readFile, readdir, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const root = new URL(".", import.meta.url);
const out = "../../web/ocs-git-worker.js";
const { metafile } = await build({
  absWorkingDir: fileURLToPath(root),
  entryPoints: ["worker.js"],
  outfile: out,
  bundle: true,
  minify: true,
  legalComments: "linked",
  metafile: true,
  platform: "browser",
  target: "es2022",
  inject: ["polyfills.js"],
});
const packages = new Set();
for (const input of Object.keys(metafile.inputs)) {
  const path = input.match(/^.*node_modules\/(?:@[^/]+\/)?[^/]+/);
  if (path) packages.add(path[0]);
}
const notices = ["License texts for dependencies shipped in the Open CAD Studio Git worker"];
for (const path of [...packages].sort()) {
  const dir = new URL(path + "/", root);
  const pkg = JSON.parse(await readFile(new URL("package.json", dir), "utf8"));
  const licenses = (await readdir(dir)).filter((file) => /^(?:licen[cs]e|copying|notice)(?:[._-].*)?$/i.test(file)).sort();
  if (!licenses.length && pkg.name === "clean-git-ref" && pkg.version === "2.0.1") {
    notices.push(pkg.name + " " + pkg.version + " (Apache-2.0, author: " + pkg.author + ")\n\n" +
      (await readFile(new URL("licenses/Apache-2.0.txt", root), "utf8")).trim());
    continue;
  }
  if (!licenses.length && pkg.name === "diff3" && pkg.version === "0.0.3") {
    for (const file of ["diff3.js", "onp.js"]) {
      const source = await readFile(new URL(file, dir), "utf8");
      const comment = file === "diff3.js" ? source.split("\n\n", 1)[0] : source.split("*/", 1)[0] + "*/";
      if (!comment.includes("Permission is hereby granted")) throw new Error("Missing diff3 license");
      notices.push(pkg.name + " " + pkg.version + " (" + file + ")\n\n" + comment);
    }
    continue;
  }
  if (!licenses.length) throw new Error("No packaged license text for " + pkg.name);
  for (const file of licenses) {
    notices.push(pkg.name + " " + pkg.version + " (" + file + ")\n\n" +
      (await readFile(new URL(file, dir), "utf8")).trim());
  }
}
await writeFile(new URL(out + ".LICENSES.txt", root), notices.join("\n\n" + "=".repeat(70) + "\n\n") + "\n");
