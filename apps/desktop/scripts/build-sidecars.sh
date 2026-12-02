#!/usr/bin/env bash
# Build the `pons` CLI and `ponsd` daemon that ship inside Pons.app, and put
# them where Tauri's `bundle.externalBin` (src-tauri/tauri.sidecars.conf.json)
# looks: src-tauri/binaries/<name>-<target triple>. Tauri copies each into
# Contents/MacOS/<name> (the triple dropped), next to the app's executable.
#
#   build-sidecars.sh              host arch, release profile
#   build-sidecars.sh --debug      host arch, debug profile (for `npm run app:dev`)
#   build-sidecars.sh --universal  aarch64 + x86_64, release, plus the lipo'd
#                                  universal-apple-darwin pair (the release
#                                  workflow; `tauri build --target
#                                  universal-apple-darwin` needs all three)
#
# See "Bundled command line tools" in docs/SPEC.md.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
out="$here/../src-tauri/binaries"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
bins=(pons ponsd)

mode=host
profile=release
for arg in "$@"; do
  case "$arg" in
    --debug) profile=debug ;;
    --universal) mode=universal ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

mkdir -p "$out"
cd "$root"

build() { # build <triple or empty>
  local args=(build -p pons-cli -p pons-daemon)
  [ "$profile" = release ] && args+=(--release)
  [ -n "$1" ] && args+=(--target "$1")
  cargo "${args[@]}"
}

if [ "$mode" = universal ]; then
  [ "$profile" = release ] || { echo "--universal builds release only" >&2; exit 2; }
  triples=(aarch64-apple-darwin x86_64-apple-darwin)
  for t in "${triples[@]}"; do
    build "$t"
    for b in "${bins[@]}"; do
      cp "$target_dir/$t/release/$b" "$out/$b-$t"
    done
  done
  for b in "${bins[@]}"; do
    lipo -create -output "$out/$b-universal-apple-darwin" \
      "$out/$b-aarch64-apple-darwin" "$out/$b-x86_64-apple-darwin"
    lipo -info "$out/$b-universal-apple-darwin"
  done
else
  host="$(rustc -vV | sed -n 's/^host: //p')"
  build ""
  for b in "${bins[@]}"; do
    cp "$target_dir/$profile/$b" "$out/$b-$host"
  done
fi

ls -l "$out"
