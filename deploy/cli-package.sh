#!/usr/bin/env bash
# Builds the `write` command for one system, tries it in an empty home folder without a sign-in, and puts together the
# folder that `silicon-apps pack` turns into a package. It publishes nothing.
#   deploy/cli-package.sh TARGET RUST_TARGET OUT [PROGRAM THAT RUNS IT]
#   deploy/cli-package.sh macos-aarch64 aarch64-apple-darwin programs
set -euo pipefail
target="$1" rust="$2" out="$3" runner="${4:-}"
cd "$(dirname "$0")/.."
version="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/write-cli/Cargo.toml)"
exe=""; case "$target" in windows-*) exe=.exe;; esac

# No folder name of the computer that builds it may end up in the program. When two of these fit, Rust takes the last one.
flags="--remap-path-prefix=$HOME=/home --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/write"
if [ -n "$exe" ]; then
  # Windows writes its folders another way, and the program must bring Microsoft's C library along. The linker writes down
  # where the file for debuggers lies (PDBALTPATH), and Microsoft's C compiler names the source files of the encryption
  # library, in the old short spelling (RUNNER~1; d1trimfile cuts off the start). Git's shell must not take these settings
  # for folders and translate them.
  mkdir -p "${CARGO_HOME:-$HOME/.cargo}"; short="$(cygpath -d "${CARGO_HOME:-$HOME/.cargo}")"
  here="$(cygpath -w "$PWD")" cargo="$(cygpath -w "${CARGO_HOME:-$HOME/.cargo}")" home="$(cygpath -w "$HOME")"
  flags="--remap-path-prefix=$home=/home --remap-path-prefix=$cargo=/cargo --remap-path-prefix=$here=/write -C target-feature=+crt-static"
  flags="$flags -C link-arg=/PDBALTPATH:write.pdb"
  export CFLAGS="-d1trimfile:$short\\" MSYS2_ENV_CONV_EXCL="RUSTFLAGS;CFLAGS"
fi
build=build; case "$target" in linux-*) build=zigbuild;; esac
RUSTFLAGS="$flags" cargo "$build" --locked --release -p write-cli --bin write --target "$rust"

folder="$out/$target"
rm -rf "$folder"; mkdir -p "$folder/bin"
program="$folder/bin/write$exe"
cp "${CARGO_TARGET_DIR:-target}/$rust/release/write$exe" "$program"
cat > "$folder/apps.yaml" <<YAML
schema_version: 1
app_id: write
version: $version
command: write
targets:
  $target:
    binary: bin/write$exe
YAML

# The three commands every app must answer, the version, and a look for folder names of this computer.
home="$(mktemp -d)"
write() { env HOME="$home" SILICON_HOME="$home" $runner "$program" "$@"; }
[ "$(write --version | tr -d '\r')" = "write $version" ]
write --help | grep -q "Every command has --help"
write accounts --json | grep -q '"app_id": *"write"'
status="$(write login status --json || true)"
grep -q '"authenticated": *false' <<< "$status"
folders="$(LC_ALL=C grep -aoiE '(/Users/|/home/runner|[cd]:[\\/]+(users|a)[\\/])[ -~]{0,60}' "$program" | sort -u || true)"
if [ -n "$folders" ]; then echo "folder names of this computer are in the program:"; head -40 <<< "$folders"; exit 1; fi
rm -rf "$home"

if command -v sha256sum > /dev/null; then sum() { sha256sum "$1"; }; else sum() { shasum -a 256 "$1"; }; fi
cat > "$folder/source.json" <<JSON
{
  "version": "$version",
  "commit": "${GITHUB_SHA:-${WRITE_COMMIT:-unknown}}",
  "target": "$target",
  "rust_target": "$rust",
  "rustc": "$(rustc --version)",
  "lock_sha256": "$(sum Cargo.lock | cut -d' ' -f1)",
  "program_sha256": "$(sum "$program" | cut -d' ' -f1)"
}
JSON
echo "$target: write $version works, $(wc -c < "$program" | tr -d ' ') bytes"
