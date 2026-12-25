#!/usr/bin/env bash
# Third-party license inventory of the Linux release archive (#186).
#
#   scripts/license-inventory.sh           regenerate THIRD_PARTY_LICENSES.md
#   scripts/license-inventory.sh --check   fail if it is out of date, or if an asset
#                                          the daemon ships is missing from
#                                          THIRD_PARTY_NOTICES.md
#   scripts/license-inventory.sh --embedded FILE.d
#                                          fail if a built binary embeds a file of this
#                                          repository that THIRD_PARTY_NOTICES.md does not
#                                          list; FILE.d is what cargo wrote next to it
#
# The asset check reads source text. It catches ordinary assets and include macros,
# not source written to evade it. The release build asks the compiler too (--embedded).
#
# THIRD_PARTY_LICENSES.md lists every Rust crate in the engine's dependency graph
# for x86_64 Linux (normal and build dependencies; the root crate `mixyard` is part
# of that graph) and every production npm package of the embedded web UI, each with
# its license texts, plus the copyright notices in the crates' source files and
# vendored crates (scripts/licenses/crate-notices.mjs). Unidentified or unaccepted
# licenses fail (scripts/licenses/).
# THIRD_PARTY_NOTICES.md (hand-written) covers upstream code, assets and system
# libraries.
#
# MPL-2.0 (option-ext) is accepted because it ships unmodified and
# THIRD_PARTY_NOTICES.md names its exact version and source. Patching or vendoring
# it, or adding another MPL-2.0 crate, needs a new review of those notices.
#
# Needs: cargo, cargo-about $ABOUT_VERSION (or CARGO_ABOUT=/path/to/cargo-about), node
# and npm. Fetches the locked crates and runs `npm ci` in the web directory.
set -euo pipefail
# set -e also inside $(...), so a failing command there fails the check.
shopt -s inherit_errexit

ABOUT_VERSION=0.9.3
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ENGINE=$ROOT/engine/pipeweaver
LICENSES=$ROOT/THIRD_PARTY_LICENSES.md
NOTICES=$ROOT/THIRD_PARTY_NOTICES.md
CARGO_ABOUT=${CARGO_ABOUT:-cargo-about}

die() {
  printf 'license-inventory: %s\n' "$*" >&2
  exit 1
}

check=0
embedded=
case "${1:-}" in
  "") ;;
  --check) check=1 ;;
  --embedded)
    embedded=${2:-}
    [ -s "$embedded" ] || die "--embedded needs the .d file of a built binary"
    ;;
  *) die "usage: scripts/license-inventory.sh [--check | --embedded FILE.d]" ;;
esac

[ -n "$embedded" ] || version=$("$CARGO_ABOUT" --version 2> /dev/null | awk '{print $2}') ||
  die "cargo-about not found; install $ABOUT_VERSION or set CARGO_ABOUT"
[ -n "$embedded" ] || [ "$version" = "$ABOUT_VERSION" ] || die "cargo-about $version found, $ABOUT_VERSION required"

# Every asset file the binaries embed must have a row in the "Files the daemon ships"
# table of THIRD_PARTY_NOTICES.md:
#   - every file in the web UI's public/ (tracked or not: Vite copies them all);
#   - no symlink anywhere under engine/pipeweaver/web: Vite follows links, into files
#     this check would not see;
#   - every other file under engine/pipeweaver/web (outside node_modules and Vite's
#     dist/ output), wherever index.html or the sources may reference it from (Vite
#     also imports any file as text with ?raw), except source code (.vue, .js, .mjs,
#     .cjs, .ts, .css, .scss) and the project's own configuration and documentation
#     (WEB_PROJECT_FILES);
#   - every file that Rust code outside tests/ includes with include_bytes!, or with
#     include_str! unless it is code or JSON or TOML configuration, with any of the
#     macro delimiters.
# scripts/licenses/rust-includes.mjs finds the include macros outside comments, with
# a lexer for Rust's comments and literals. One whose argument is not a plain string
# literal, or a renamed one, fails: its file cannot be checked. include_dir! is
# allowed only for the Vite output (WEB_CONTENT below), which the npm inventory
# covers. Paths are relative to engine/pipeweaver, or to the repository for files
# outside it.
WEB_CONTENT="engine/pipeweaver/daemon/src/servers/http_server.rs ./daemon/web-content/"
WEB_PROJECT_FILES='^engine/pipeweaver/web/(\.editorconfig|\.gitattributes|\.gitignore|\.vscode/extensions\.json|README\.md|index\.html|jsconfig\.json|package\.json|package-lock\.json)$'
shipped_assets() {
  local public links
  links=$(cd "$ROOT" && find engine/pipeweaver/web \( -path engine/pipeweaver/web/node_modules \
    -o -path engine/pipeweaver/web/dist \) -prune -o -type l -print)
  [ -z "$links" ] || die "symlink under engine/pipeweaver/web, which the asset check cannot follow: ${links//$'\n'/, }"
  public=$(cd "$ROOT" && find engine/pipeweaver/web/public ! -type d | LC_ALL=C sort)
  [ -n "$public" ] || die "found no files in engine/pipeweaver/web/public; the asset scan is broken"
  printf '%s\n' "$public"
  (cd "$ROOT" && find engine/pipeweaver/web \( -path engine/pipeweaver/web/node_modules \
    -o -path engine/pipeweaver/web/public -o -path engine/pipeweaver/web/dist \) -prune \
    -o ! -type d -print) |
    { grep -Ev '\.(vue|js|mjs|cjs|ts|css|scss)$' || true; } | { grep -Ev "$WEB_PROJECT_FILES" || true; }
  (cd "$ROOT" && find src engine/pipeweaver -name '*.rs' -not -path '*/target/*' \
    -not -path '*/node_modules/*' -not -path '*/tests/*' -print0 | LC_ALL=C sort -z |
    xargs -0 node "$ROOT/scripts/licenses/rust-includes.mjs") | while IFS= read -r path; do
    case $path in
      "UNSUPPORTED "*) die "${path#UNSUPPORTED }: include_bytes!/include_str!/include_dir! without a plain string literal; the asset check cannot follow it" ;;
      "DIR "*)
        [ "${path#DIR }" = "$WEB_CONTENT" ] ||
          die "include_dir! other than the web UI's build output: ${path#DIR }; record what it embeds"
        continue
        ;;
    esac
    realpath -m --relative-to="$ROOT" "$ROOT/$path"
  done
}
# The first column of the "Files the daemon ships" table: `path` per row. A row
# without an origin or a license fails.
recorded_assets() {
  awk '/^## Files the daemon ships/ { on = 1; next } /^## / { on = 0 }
    on && /^\| `/ {
      # An escaped \| is part of a cell, not a column boundary.
      row = $0; gsub(/\\[|]/, "\001", row)
      split($0, cell, "`"); n = split(row, col, "|")
      origin = col[3]; license = col[4]; gsub(/^[ \t]+|[ \t]+$/, "", origin); gsub(/^[ \t]+|[ \t]+$/, "", license)
      if (n != 5 || origin == "" || license == "") {
        print "license-inventory: THIRD_PARTY_NOTICES.md row without an origin or a license: " cell[2] > "/dev/stderr"
        bad = 1
      }
      print cell[2]
    }
    END { exit bad }' "$NOTICES"
}
recorded=$(recorded_assets)
[ -n "$recorded" ] || die "THIRD_PARTY_NOTICES.md has no rows in its \"Files the daemon ships\" table"
if [ -n "$embedded" ]; then
  # Besides Rust sources: the web UI's build output, and what its build watches. The check
  # above and the npm inventory cover both.
  files=$(sed 's/^[^:]*: //' "$embedded" | sed 's/\\ /\x01/g' | tr ' ' '\n' | tr '\001' ' ' | { grep -v '\.rs$' || true; })
  [ -n "$files" ] || [ "$(basename "$embedded")" != mixyard-daemon.d ] || die "$embedded lists no embedded files"
  bad=0
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    path=$(realpath -m --relative-to="$ENGINE" "$file")
    case $path in web/* | daemon/web-content/*) continue ;; esac
    grep -qxF -- "$path" <<< "$recorded" || { printf 'license-inventory: embedded file not listed in THIRD_PARTY_NOTICES.md: %s\n' "$path" >&2; bad=1; }
  done <<< "$files"
  [ $bad = 0 ] || exit 1
  echo "license-inventory: embedded files of $(basename "$embedded" .d) are recorded"
  exit 0
fi
assets=$(shipped_assets)
missing=()
while IFS= read -r asset; do
  grep -qxF -- "${asset#engine/pipeweaver/}" <<< "$recorded" || missing+=("$asset")
done <<< "$assets"
if [ ${#missing[@]} -gt 0 ]; then
  printf 'license-inventory: shipped asset not listed in THIRD_PARTY_NOTICES.md: %s\n' "${missing[@]}" >&2
  exit 1
fi

# All platforms: cargo-about reads the full `cargo metadata` before filtering by target.
cargo fetch --locked --manifest-path "$ENGINE/Cargo.toml" > /dev/null
(cd "$ENGINE/web" && npm ci --ignore-scripts --no-audit --no-fund > /dev/null)

out=$(mktemp)
rust=$(mktemp)
trap 'rm -f "$out" "$rust"' EXIT
# --fail: a crate whose license cannot be determined fails instead of being left out.
"$CARGO_ABOUT" generate --fail --frozen --manifest-path "$ENGINE/Cargo.toml" \
  -c "$ROOT/scripts/licenses/about.toml" "$ROOT/scripts/licenses/rust.hbs" > "$rust"
{
  cat << EOF
# Third-party licenses

Generated by \`scripts/license-inventory.sh\` with cargo-about $ABOUT_VERSION from
\`engine/pipeweaver/Cargo.lock\` and \`engine/pipeweaver/web/package-lock.json\`;
do not edit by hand. Upstream code, images and system libraries are in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

EOF
  cat "$rust"
  echo
  node "$ROOT/scripts/licenses/crate-notices.mjs" "$rust" "$ENGINE/Cargo.toml"
  echo
  node "$ROOT/scripts/licenses/web-licenses.mjs" "$ENGINE/web"
} | tr -d '\r' > "$out" # some packages' texts have Windows line endings

# cargo-about skips crates marked `publish = false` (meant for Mixyard's own). A crate
# from git could carry that mark too: every git crate in Cargo.lock must appear.
git_crates=$(awk '/^\[\[package\]\]/ { name = ""; version = "" }
  /^name = / { gsub(/"/, "", $3); name = $3 }
  /^version = / { gsub(/"/, "", $3); version = $3 }
  /^source = "git\+/ { print name, version }' "$ENGINE/Cargo.lock")
while IFS=' ' read -r name version; do
  [ -n "$name" ] || continue
  grep -qF "\`$name $version\`" "$out" || die "$name $version (from git) is missing from the inventory"
done <<< "$git_crates"

# MPL-2.0 is accepted for option-ext 0.2.0 from crates.io only: THIRD_PARTY_NOTICES.md
# names that version's source. Another MPL-2.0 crate or version fails until its notice
# is reviewed.
mpl=$(awk '/^### .*\(MPL-2\.0\)/ { on = 1; next } /^### / { on = 0 } on && /^Used by:/' "$out")
# shellcheck disable=SC2016 # literal backticks
[ "$mpl" = 'Used by: [`option-ext 0.2.0`](https://github.com/soc/option-ext.git)' ] ||
  die "MPL-2.0 crates changed (THIRD_PARTY_NOTICES.md names option-ext 0.2.0 only): $mpl"
grep -A2 '^name = "option-ext"$' "$ENGINE/Cargo.lock" | grep -qxF 'source = "registry+https://github.com/rust-lang/crates.io-index"' ||
  die "option-ext no longer comes from crates.io; review its MPL-2.0 source notice"
grep -A1 '^name = "option-ext"$' "$ENGINE/Cargo.lock" | grep -qxF 'version = "0.2.0"' ||
  die "option-ext is no longer 0.2.0; review its MPL-2.0 source notice"

if [ $check = 1 ]; then
  if ! diff -u "$LICENSES" "$out" > /dev/null 2>&1; then
    diff -u "$LICENSES" "$out" | head -n 60 >&2 || true
    die "THIRD_PARTY_LICENSES.md is out of date: run scripts/license-inventory.sh and commit the result"
  fi
  echo "license-inventory: up to date"
else
  cp "$out" "$LICENSES"
  echo "license-inventory: wrote $LICENSES"
fi
