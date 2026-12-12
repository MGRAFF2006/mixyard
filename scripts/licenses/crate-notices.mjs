// Copyright notices that cargo-about's output lacks, as Markdown on stdout (#186).
//
// When cargo-about cannot match a crate's license file, it prints the generic SPDX
// text, whose copyright line is a placeholder ("<year> <copyright holders>"). For
// every crate under such a text (MIT, BSD and the like; Apache-2.0's own appendix
// placeholders are part of its text), this prints the crate's own license, copying
// and notice files, or, for a crate that ships none, its authors from Cargo.toml.
// It also prints every NOTICE file of any listed crate (Apache-2.0 section 4(d)).
// A crate with a generic text, no files and no authors fails with exit 1.
//
// Usage: node crate-notices.mjs CARGO_ABOUT_OUTPUT.md ENGINE_CARGO_TOML
// Needs the crates fetched (cargo fetch --locked).
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { execFileSync } from "node:child_process";

const [aboutOutput, manifest] = process.argv.slice(2);
const rust = readFileSync(aboutOutput, "utf8");
const metadata = JSON.parse(
  execFileSync(
    "cargo",
    ["metadata", "--locked", "--offline", "--format-version", "1", "--manifest-path", manifest],
    { encoding: "utf8", maxBuffer: 256 * 1024 * 1024 },
  ),
);
const packages = new Map(metadata.packages.map((p) => [`${p.name} ${p.version}`, p]));

const PLACEHOLDER = /<year>|<copyright holders?>|<owner>|<organization>/i;
const usedBy = (section) => {
  const line = section.match(/^Used by: (.*)$/m);
  return line ? [...line[1].matchAll(/\[`([^`]+)`\]/g)].map((m) => m[1]) : [];
};

const sections = rust.split(/^(?=### )/m).filter((s) => s.startsWith("### "));
const generic = new Set();
const all = new Set();
for (const section of sections) {
  const crates = usedBy(section);
  crates.forEach((c) => all.add(c));
  const id = section.split("\n", 1)[0];
  if (!/\(Apache-2\.0/.test(id) && PLACEHOLDER.test(section)) crates.forEach((c) => generic.add(c));
}

// files(dir, pattern): matching files in the crate's directory, sorted, with their texts;
// a matching directory (such as LICENSES/) contributes its files.
const files = (dir, pattern) => {
  const out = [];
  for (const name of readdirSync(dir).filter((f) => pattern.test(f)).sort()) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      for (const inner of readdirSync(path).sort()) {
        out.push({ file: `${name}/${inner}`, text: readFileSync(join(path, inner), "utf8").trimEnd() });
      }
    } else {
      out.push({ file: name, text: readFileSync(path, "utf8").trimEnd() });
    }
  }
  return out;
};

const problems = [];
const lookup = (crate) => {
  const pkg = packages.get(crate);
  if (!pkg) problems.push(`${crate}: not in cargo metadata`);
  return pkg;
};

const out = ["## Copyright notices for generic license texts", ""];
out.push(
  "cargo-about could not match the license files of these crates, so the texts above",
  "are the generic ones with a placeholder copyright line. Each crate's own license",
  "files follow; a crate that ships none is listed with the authors in its Cargo.toml.",
  "",
);
for (const crate of [...generic].sort()) {
  const pkg = lookup(crate);
  if (!pkg) continue;
  out.push(`### ${crate}`, "");
  const own = files(dirname(pkg.manifest_path), /^(licen[cs]e|copying|copyright|notice|authors)/i);
  if (own.length === 0 && pkg.authors.length === 0) {
    problems.push(`${crate}: generic license text, no license file and no authors; add a notice by hand`);
  }
  out.push(
    `License: ${pkg.license}. Authors in its Cargo.toml: ${pkg.authors.join("; ") || "none listed"}.`,
    `Source: ${pkg.repository ?? `https://crates.io/crates/${pkg.name}`}.`,
    "",
  );
  if (own.length === 0) out.push("No license file in the package.", "");
  for (const t of own) out.push(`\`${t.file}\`:`, "", "```text", t.text, "```", "");
}

const notices = [];
for (const crate of [...all].sort()) {
  const pkg = lookup(crate);
  if (!pkg) continue;
  for (const t of files(dirname(pkg.manifest_path), /^notice/i)) notices.push({ crate, ...t });
}
out.push("## NOTICE files", "");
if (notices.length === 0) {
  out.push("None of the crates above ships a NOTICE file.", "");
} else {
  for (const n of notices) out.push(`### ${n.crate}: \`${n.file}\``, "", "```text", n.text, "```", "");
}

if (problems.length > 0) {
  for (const p of problems) console.error(`crate-notices: ${p}`);
  process.exit(1);
}
process.stdout.write(out.join("\n"));
