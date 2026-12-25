// Lists the npm packages that can end up in the daemon's embedded web UI, with
// their licenses and license texts, as Markdown on stdout (#186). Reads the
// lockfile and the installed node_modules (run `npm ci` in the web directory
// first). Every non-dev package in the lockfile is listed, and the build tools
// that write their own helper code into the bundle (Vite's module-preload
// polyfill and preload helper, plugin-vue's component helper, Rollup's and
// esbuild's output helpers): a superset of what Vite bundles. A package without
// a license file, or under a license that is not accepted, fails with exit 1.
// Usage: node web-licenses.mjs WEB_DIR
import { readFileSync, readdirSync, existsSync } from "node:fs";
import { join } from "node:path";

const ACCEPTED = new Set(["MIT", "ISC", "BSD-2-Clause", "BSD-3-Clause", "Apache-2.0", "0BSD", "CC0-1.0"]);
// Font Awesome Free: icons CC BY 4.0, code MIT; it ships its own LICENSE.txt.
const ACCEPTED_EXPRESSIONS = new Set(["(CC-BY-4.0 AND MIT)"]);
// Dev dependencies whose code still ends up in the bundle.
const BUNDLED_TOOLS = new Set([
  "node_modules/vite",
  "node_modules/@vitejs/plugin-vue",
  "node_modules/rollup",
  "node_modules/esbuild",
]);

const web = process.argv[2];
const lock = JSON.parse(readFileSync(join(web, "package-lock.json"), "utf8"));
const problems = [];
const packages = [];
for (const path of BUNDLED_TOOLS) {
  if (!lock.packages[path]) problems.push(`${path}: listed as a bundled build tool but not in the lockfile`);
}
for (const [path, entry] of Object.entries(lock.packages)) {
  if (path === "" || ((entry.dev || entry.devOptional) && !BUNDLED_TOOLS.has(path))) continue;
  const dir = join(web, path);
  const manifest = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  const license = typeof manifest.license === "string" ? manifest.license : entry.license;
  const name = manifest.name;
  if (!license || !(ACCEPTED.has(license) || ACCEPTED_EXPRESSIONS.has(license))) {
    problems.push(`${name}@${manifest.version}: license ${JSON.stringify(license)} is not accepted`);
  }
  const files = readdirSync(dir).filter((f) => /^(licen[cs]e|copying|notice)/i.test(f)).sort();
  if (files.length === 0) problems.push(`${name}@${manifest.version}: no license file`);
  const texts = files.map((f) => ({ file: f, text: readFileSync(join(dir, f), "utf8").trimEnd() }));
  packages.push({ name, version: manifest.version, license, repository: manifest.homepage ?? "", texts });
}
packages.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : a.version < b.version ? -1 : a.version > b.version ? 1 : 0));

if (problems.length > 0) {
  for (const p of problems) console.error(`web-licenses: ${p}`);
  process.exit(1);
}

const out = [];
out.push("## Web UI (npm packages)", "");
out.push(
  "The production dependencies in `engine/pipeweaver/web/package-lock.json`, and the",
  "build tools that write helper code into the bundle (`vite`, `@vitejs/plugin-vue`,",
  "`rollup`, `esbuild`). The daemon embeds the web UI that Vite bundles; this list is a",
  "superset of what the bundle contains.",
  "",
);
out.push("| Package | Version | License |", "| --- | --- | --- |");
for (const p of packages) out.push(`| \`${p.name}\` | ${p.version} | ${p.license} |`);
out.push("");
for (const p of packages) {
  out.push(`### ${p.name} ${p.version}`, "");
  for (const t of p.texts) {
    out.push(`\`${t.file}\`:`, "", "```text", t.text, "```", "");
  }
}
process.stdout.write(out.join("\n"));
