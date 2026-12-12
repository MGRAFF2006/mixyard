#!/usr/bin/env bash
# Third-party license inventory of the Linux release archive (#186).
#
#   scripts/license-inventory.sh           regenerate THIRD_PARTY_LICENSES.md
#   scripts/license-inventory.sh --check   fail if it is out of date, or if an asset
#                                          the daemon ships is missing from
#                                          THIRD_PARTY_NOTICES.md
#
# THIRD_PARTY_LICENSES.md lists every Rust crate in the engine's dependency graph
# for x86_64 Linux (normal and build dependencies; the root crate `mixyard` is part
# of that graph) and every production npm package of the embedded web UI, each with
# its license texts. Unidentified or unaccepted licenses fail (scripts/licenses/).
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
case "${1:-}" in
  "") ;;
  --check) check=1 ;;
  *) die "usage: scripts/license-inventory.sh [--check]" ;;
esac

version=$("$CARGO_ABOUT" --version 2> /dev/null | awk '{print $2}') ||
  die "cargo-about not found; install $ABOUT_VERSION or set CARGO_ABOUT"
[ "$version" = "$ABOUT_VERSION" ] || die "cargo-about $version found, $ABOUT_VERSION required"

# Every asset file the binaries embed must have a row in the "Files the daemon ships"
# table of THIRD_PARTY_NOTICES.md: every file or symlink in the web UI's public/
# (tracked or not: Vite copies them all, following links), every file in its src/
# that is not source code, and every file that Rust code outside tests/ includes with
# include_bytes!, or with include_str! unless it is code or JSON or TOML configuration.
# An include macro whose argument is not a plain string literal fails: its file cannot
# be checked. Lines that are only a // comment (doc examples) are skipped; a macro
# anywhere else counts, so a false match fails rather than hides a file. The rest of the Vite output, which the daemon embeds with include_dir!,
# is covered by the npm inventory. Paths are relative to engine/pipeweaver, or to the
# repository for files outside it.
shipped_assets() {
  local public
  public=$(cd "$ROOT" && find engine/pipeweaver/web/public ! -type d | LC_ALL=C sort)
  [ -n "$public" ] || die "found no files in engine/pipeweaver/web/public; the asset scan is broken"
  printf '%s\n' "$public"
  (cd "$ROOT" && find engine/pipeweaver/web/src ! -type d) |
    { grep -Ev '\.(vue|js|mjs|cjs|ts|css|scss|json|html|d\.ts)$' || true; }
  # shellcheck disable=SC2016 # Perl code, not shell.
  (cd "$ROOT" && find src engine/pipeweaver -name '*.rs' -not -path '*/target/*' \
    -not -path '*/node_modules/*' -not -path '*/tests/*' -print0 |
    xargs -0 perl -0777 -ne 's{^[ \t]*//.*$}{}mg;
    while (/include_(bytes|str)!\s*\(\s*("([^"\\]+)")?/g) {
      my ($m, $t) = ($1, $3);
      if (!defined $t) { print "UNSUPPORTED $ARGV\n"; next; }
      next if $m eq "str" && $t =~ /\.(rs|json|toml)$/;
      (my $d = $ARGV) =~ s{/[^/]+$}{};
      print "$d/$t\n";
    }') | while IFS= read -r path; do
    case $path in
      "UNSUPPORTED "*) die "${path#UNSUPPORTED }: include_bytes!/include_str! without a plain string literal; the asset check cannot follow it" ;;
    esac
    realpath -m --relative-to="$ROOT" "$ROOT/$path"
  done
}
# The first column of the "Files the daemon ships" table: `path` per row.
recorded_assets() {
  awk '/^## Files the daemon ships/ { on = 1; next } /^## / { on = 0 }
    on && /^\| `/ { split($0, cell, "`"); print cell[2] }' "$NOTICES"
}
recorded=$(recorded_assets)
[ -n "$recorded" ] || die "THIRD_PARTY_NOTICES.md has no rows in its \"Files the daemon ships\" table"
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
"$CARGO_ABOUT" generate --frozen --manifest-path "$ENGINE/Cargo.toml" \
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
} > "$out"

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
