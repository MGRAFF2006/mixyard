// Copyright notices that cargo-about's output lacks, as Markdown on stdout (#186).
//
// When cargo-about cannot match a crate's license file, it prints the generic SPDX
// text, whose copyright line is a placeholder ("<year> <copyright holders>") or the
// license author's own (ISC, Zlib, 0BSD). Apache-2.0's appendix placeholders are part
// of its text and need no notice. For every crate under a generic text this prints:
//   - the crate's own license, copying, copyright, notice and authors files;
//   - the SPDX-FileCopyrightText lines of its source files (REUSE-style crates);
//   - its reviewed entry in crate-copyrights.json, if any;
//   - its Cargo.toml license, authors and source.
// A crate under a generic text fails unless its own files have a real copyright
// line, its sources have SPDX copyright lines, or it has a reviewed entry. An entry
// that no crate uses fails too, so a version change forces a new review. Every
// NOTICE file of any listed crate is printed as well (Apache-2.0 section 4(d)).
//
// Vendored crates (path dependencies outside Mixyard's own crates, such as a patched copy
// under engine/pipeweaver/vendor/) have publish = false, so cargo-about's private
// ignore drops them. They are listed here instead, with their license, copying and
// authors files verbatim, their MIXYARD.md describing Mixyard's changes, and their
// NOTICE files. One fails without an accepted license (about.toml), a license file
// with a real copyright line, or a MIXYARD.md.
//
// Usage: node crate-notices.mjs CARGO_ABOUT_OUTPUT.md ENGINE_CARGO_TOML
// Needs the crates fetched (cargo fetch --locked).
import { lstatSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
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
const reviewed = JSON.parse(readFileSync(new URL("crate-copyrights.json", import.meta.url), "utf8"));
delete reviewed._comment;

// Generic texts: SPDX placeholders, and the template authors of ISC, Zlib and 0BSD.
const GENERIC = /<year>|<copyright holders?>|<owner>|<organization>|Internet Systems Consortium|Jean-loup Gailly|Rob Landley/i;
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
  if (!/\(Apache-2\.0/.test(id) && GENERIC.test(section)) crates.forEach((c) => generic.add(c));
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

// spdxCopyrights(dir): the distinct SPDX-FileCopyrightText values in the crate's files.
const spdxCopyrights = (dir) => {
  const found = new Set();
  const walk = (d) => {
    for (const name of readdirSync(d).sort()) {
      const path = join(d, name);
      if (statSync(path).isDirectory()) walk(path);
      else if (/\.(rs|toml|md|txt)$/.test(name)) {
        for (const m of readFileSync(path, "utf8").matchAll(/SPDX-FileCopyrightText:\s*(.+?)\s*(\*\/)?$/gm)) {
          found.add(m[1]);
        }
      }
    }
  };
  walk(dir);
  return [...found].sort();
};

const realCopyright = (text) =>
  text.split("\n").some((l) => /copyright\s*(\(c\)|©)?\s*\d{4}/i.test(l) && !GENERIC.test(l));

const problems = [];
const lookup = (crate) => {
  const pkg = packages.get(crate);
  if (!pkg) problems.push(`${crate}: not in cargo metadata`);
  return pkg;
};

const out = ["## Copyright notices for generic license texts", ""];
out.push(
  "cargo-about could not match the license files of these crates, so the texts above",
  "are generic ones without the crate's copyright line. For each crate: its own license",
  "files, the copyright lines in its source files, and a copyright notice reviewed from",
  "its upstream repository (`scripts/licenses/crate-copyrights.json`) where its package",
  "has none.",
  "",
);
for (const crate of [...generic].sort()) {
  const pkg = lookup(crate);
  if (!pkg) continue;
  const dir = dirname(pkg.manifest_path);
  const own = files(dir, /^(licen[cs]e|copying|copyright|notice|authors)/i);
  const spdx = spdxCopyrights(dir);
  const entry = reviewed[crate];
  if (!entry && spdx.length === 0 && !own.some((t) => realCopyright(t.text))) {
    problems.push(
      `${crate}: generic license text and no copyright notice in the package; add a reviewed entry to scripts/licenses/crate-copyrights.json`,
    );
  }
  out.push(`### ${crate}`, "");
  out.push(
    `License: ${pkg.license}. Authors in its Cargo.toml: ${pkg.authors.join("; ") || "none listed"}.`,
    `Source: ${pkg.repository ?? `https://crates.io/crates/${pkg.name}`}.`,
    "",
  );
  if (entry) {
    out.push("Copyright notice from its upstream repository:", "", "```text", ...entry.copyright, "```", "");
    out.push(`(${entry.source})`, "");
  }
  if (spdx.length > 0) {
    out.push("Copyright lines in its source files:", "", "```text", ...spdx, "```", "");
  }
  if (own.length === 0) out.push("No license file in the package.", "");
  for (const t of own) out.push(`\`${t.file}\`:`, "", "```text", t.text, "```", "");
}
for (const key of Object.keys(reviewed)) {
  if (!generic.has(key)) {
    problems.push(`crate-copyrights.json: "${key}" is not a crate under a generic text; remove or update it`);
  }
}

// Path dependencies other than Mixyard's own crates (the engine's workspace members and
// the repository's root crate): vendored copies of third-party crates.
const repo = resolve(dirname(manifest), "..", "..");
const members = new Set(metadata.workspace_members);
const vendored = metadata.packages
  .filter((p) => p.source === null && !members.has(p.id) && dirname(p.manifest_path) !== repo)
  .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
const aboutToml = readFileSync(new URL("about.toml", import.meta.url), "utf8");
const accepted = new Set(
  [...aboutToml.match(/^accepted = \[([^\]]*)\]/m)[1].matchAll(/^\s*"([^"]+)"/gm)].map((m) => m[1]),
);
out.push("## Vendored crates, modified by Mixyard", "");
if (vendored.length === 0) {
  out.push("None.", "");
}
for (const pkg of vendored) {
  const dir = dirname(pkg.manifest_path);
  const where = relative(repo, dir);
  const own = files(dir, /^(licen[cs]e|copying|copyright|notice|authors)/i);
  const changes = files(dir, /^MIXYARD\.md$/);
  if (!accepted.has(pkg.license)) problems.push(`${where}: license "${pkg.license}" is not accepted in about.toml`);
  // MPL-2.0 is accepted for unmodified option-ext only; a modified copy needs its own review.
  if (/MPL/i.test(pkg.license)) problems.push(`${where}: ${pkg.license} for a modified crate needs a license review`);
  if (!own.some((t) => realCopyright(t.text))) problems.push(`${where}: no license file with a copyright line`);
  if (changes.length === 0) problems.push(`${where}: no MIXYARD.md describing Mixyard's changes`);
  out.push(`### ${pkg.name} ${pkg.version} (\`${where}\`)`, "");
  out.push(
    `A modified copy of ${pkg.name} ${pkg.version} (${pkg.repository ?? `https://crates.io/crates/${pkg.name}`}),`,
    `under ${pkg.license}. \`${where}/MIXYARD.md\` describes the changes; the copy`,
    "is in Mixyard's source repository.",
    "",
  );
  for (const t of own) out.push(`\`${t.file}\`:`, "", "```text", t.text, "```", "");
}

// Notices in the crates' own source files. MIT and BSD notices must travel with the
// code they cover, and some crates carry code from elsewhere with its own notice, or
// its own license, in a file header (code copied from another crate, or a port of a
// C library). For every crate listed, from its .rs, C and assembly sources outside
// tests, benches and examples:
//   - each distinct line naming a copyright: "copyright" followed by a year, "(c)",
//     "©", "ⓒ" or a capitalised name, or an SPDX-FileCopyrightText, with comment
//     markers stripped;
//   - verbatim, each comment block that grants a license of its own ("Redistribution
//     and use in source and binary forms", "Permission is hereby granted", "Permission
//     to use, copy, modify"), since the crate's own license texts may not include it.
// The lists are a superset: they include build-only crates and disabled features.
const SOURCE = /\.(rs|c|h|cc|cpp|hpp|s|S)$/;
const SKIP = new Set(["tests", "benches", "examples", "target", "fuzz", ".git"]);
const NOTICE_LINE = /\bcopyright\b\s*(\(c\)|©|ⓒ|\d{4})|SPDX-FileCopyrightText:/i;
const NAMED_LINE =
  /\b[Cc]opyright\s+(?!(?:[Nn]otice|[Hh]olders?|[Oo]wner|[Ll]icense|[Ll]aw|[Ss]tring|[Tt]ext|[Ss]tatement|[Ii]nfo)\b)[A-Z]/;
const GRANT = /Redistribution and use in source and binary forms|Permission is hereby granted|Permission to use, copy, modify/i;
const stripComment = (raw) => {
  let line = raw.replace(/\s*\*\/\s*$/, "");
  for (let before = ""; before !== line; ) {
    before = line;
    line = line.replace(/^\s*(\/\/[!/]?|\/?\*+|#|;+)\s*/, "");
  }
  return line.replace(/\s+/g, " ").trim();
};
// grantBlock(lines, i): the comment block around line i, as written.
const grantBlock = (lines, i) => {
  let from = i;
  let to = i;
  const open = lines.slice(0, i + 1).map((l) => l.includes("/*")).lastIndexOf(true);
  const closed = lines.slice(0, i).map((l) => l.includes("*/")).lastIndexOf(true);
  if (!/^\s*\/\//.test(lines[i]) && !(open !== -1 && open > closed)) return lines[i].trim();
  if (open !== -1 && open > closed) {
    from = open;
    while (to < lines.length - 1 && !lines[to].includes("*/")) to++;
  } else {
    // A block of line comments with the grant's marker (//, /// or //!), across blank
    // lines between them.
    const marker = (l) => /^\s*(\/\/[/!]?)/.exec(l)?.[1];
    const own = marker(lines[i]);
    const sameOrBlank = (l) => /^\s*$/.test(l) || marker(l) === own;
    while (from > 0 && sameOrBlank(lines[from - 1])) from--;
    while (to < lines.length - 1 && sameOrBlank(lines[to + 1])) to++;
    while (from < i && marker(lines[from]) !== own) from++;
    while (to > i && marker(lines[to]) !== own) to--;
  }
  return lines.slice(from, to + 1).map((l) => l.trimEnd()).join("\n");
};
const sourceNotices = (dir) => {
  const found = new Set();
  const grants = new Map(); // block -> files that carry it
  const walk = (d) => {
    for (const name of readdirSync(d).sort()) {
      const path = join(d, name);
      const st = lstatSync(path);
      if (st.isDirectory()) {
        if (!SKIP.has(name)) walk(path);
      } else if (st.isFile() && SOURCE.test(name)) {
        const lines = readFileSync(path, "utf8").replace(/\r/g, "").split("\n");
        lines.forEach((raw, i) => {
          const line = stripComment(raw);
          if (line && (NOTICE_LINE.test(raw) || NAMED_LINE.test(line))) found.add(line);
          if (GRANT.test(raw)) {
            const block = grantBlock(lines, i);
            const file = relative(dir, path);
            const files = grants.get(block) ?? [];
            if (!files.includes(file)) files.push(file);
            grants.set(block, files);
          }
        });
      }
    }
  };
  walk(dir);
  return { lines: [...found].sort(), grants: [...grants].map(([block, files]) => ({ block, files })) };
};
const listed = [
  ...[...all].sort().map((crate) => [crate, lookup(crate)]),
  ...vendored.map((pkg) => [`${pkg.name} ${pkg.version}`, pkg]),
];
const scanned = listed.filter(([, pkg]) => pkg).map(([crate, pkg]) => [crate, sourceNotices(dirname(pkg.manifest_path))]);
out.push("## Copyright lines in crate sources", "");
out.push(
  "The copyright notices in each crate's source files, as MIT, BSD and similar licenses",
  "require them to accompany the code. The license texts they refer to are above, or, for",
  "source files with a license of their own, in the next section. The list is a superset:",
  "it includes build-only crates and code behind disabled features. Crates without such",
  "lines are not listed.",
  "",
);
for (const [crate, { lines }] of scanned) {
  if (lines.length > 0) out.push(`### ${crate}`, "", "```text", ...lines, "```", "");
}
out.push("## License texts in crate sources", "");
out.push(
  "Source files that carry a license grant of their own, usually for code taken from",
  "elsewhere. Each grant's comment block is reproduced as written.",
  "",
);
for (const [crate, { grants }] of scanned) {
  for (const g of grants) {
    out.push(`### ${crate}`, "", `In ${g.files.map((f) => `\`${f}\``).join(", ")}:`, "", "```text", g.block, "```", "");
  }
}

const notices = [];
for (const pkg of vendored) {
  for (const t of files(dirname(pkg.manifest_path), /^notice/i)) notices.push({ crate: `${pkg.name} ${pkg.version}`, ...t });
}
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
