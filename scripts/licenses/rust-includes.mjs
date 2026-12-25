// The files Rust sources include at compile time, for the asset check in
// scripts/license-inventory.sh (#186).
//
// Usage: node rust-includes.mjs FILE.rs...
// Prints one line per include_bytes!/include_str!/include_dir! invocation:
//   DIR/LITERAL            include_bytes!, or include_str! of anything but .rs, .json
//                          or .toml, with DIR the including file's directory
//   DIR FILE LITERAL       include_dir!
//   UNSUPPORTED FILE       an argument that is not a plain string literal, or a macro
//                          renamed with `as`, which the check cannot follow
// Comments are removed by a small lexer that knows Rust's nested block comments,
// strings, raw strings, character literals and a leading shebang line, so a doc
// example does not count and an ordinary comment cannot hide an invocation. It is not
// a full Rust lexer: source written to evade it can (the release build also checks what the compiler embedded).
import { readFileSync } from "node:fs";
import { dirname } from "node:path";

const IDENT = /[A-Za-z0-9_]/;
// A raw string's opener, matched at a position of the whole source (any number of #).
const RAW_OPEN = /[bc]?r(#*)"/y;
// Rust's whitespace (Pattern_White_Space) is \s plus U+0085, U+200E and U+200F.
const WS = "[\\s\\u0085\\u200E\\u200F]";

// stripComments(src): src with each comment replaced by a space.
function stripComments(src) {
  let out = "";
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i];
    const d = src[i + 1];
    if (c === "/" && d === "/") {
      while (i < n && src[i] !== "\n") i++;
      out += " ";
      continue;
    }
    if (c === "/" && d === "*") {
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (src[i] === "/" && src[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (src[i] === "*" && src[i + 1] === "/") {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      out += " ";
      continue;
    }
    // Raw strings (r"..", r#".."#, br"..", cr"..") end only at their own delimiter.
    if ((c === "r" || ((c === "b" || c === "c") && d === "r")) && !(i > 0 && IDENT.test(src[i - 1]))) {
      RAW_OPEN.lastIndex = i;
      const m = RAW_OPEN.exec(src);
      if (m) {
        const close = `"${m[1]}`;
        const end = src.indexOf(close, i + m[0].length);
        const stop = end === -1 ? n : end + close.length;
        out += src.slice(i, stop);
        i = stop;
        continue;
      }
    }
    if (c === '"') {
      let j = i + 1;
      while (j < n && src[j] !== '"') j += src[j] === "\\" ? 2 : 1;
      out += src.slice(i, j + 1);
      i = j + 1;
      continue;
    }
    // A character literal ('"', '\'', '\u{..}'); otherwise a lifetime's quote.
    if (c === "'") {
      const m = /^'(\\(u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'/u.exec(src.slice(i, i + 16));
      if (m) {
        out += m[0];
        i += m[0].length;
        continue;
      }
    }
    out += c;
    i++;
  }
  return out;
}

// Rust drops a leading byte order mark, then a first line starting with #! unless
// the #! begins an inner attribute (#![..], with only whitespace or comments between).
function dropShebang(src) {
  const text = src.startsWith("\uFEFF") ? src.slice(1) : src;
  if (!text.startsWith("#!") || new RegExp(`^${WS}*\\[`).test(stripComments(text.slice(2)))) return text;
  const nl = text.indexOf("\n");
  return nl === -1 ? "" : text.slice(nl);
}

const MACRO = new RegExp(`\\binclude_(bytes|str|dir)${WS}*!${WS}*[([{]${WS}*`, "g");
const RENAMED = new RegExp(`\\binclude_(bytes|str|dir)${WS}+as\\b`);
for (const file of process.argv.slice(2)) {
  const code = stripComments(dropShebang(readFileSync(file, "utf8")));
  if (RENAMED.test(code)) console.log(`UNSUPPORTED ${file}`);
  for (const m of code.matchAll(MACRO)) {
    const literal = /^"([^"\\]+)"/.exec(code.slice(m.index + m[0].length));
    if (!literal) {
      console.log(`UNSUPPORTED ${file}`);
    } else if (m[1] === "dir") {
      console.log(`DIR ${file} ${literal[1]}`);
    } else if (!(m[1] === "str" && /\.(rs|json|toml)$/.test(literal[1]))) {
      console.log(`${dirname(file)}/${literal[1]}`);
    }
  }
}
