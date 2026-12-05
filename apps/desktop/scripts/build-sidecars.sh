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
# With APPLE_SIGNING_IDENTITY set (the release workflow, after it imported the
# certificate), the sidecars Tauri bundles are code-signed with it: fixed
# identifiers dev.pons.cli / dev.pons.ponsd and the hardened runtime, from the
# keychain in PONS_KEYCHAIN if set. Each binary also carries an embedded
# Info.plist with that identifier (apps/cli/build.rs, apps/daemon/build.rs),
# so Tauri's own re-signing of the sidecars keeps it.
#
# See "Bundled command line tools" and "Code signing" in docs/SPEC.md.
set +x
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

identifier() { # identifier <binary name>
  case "$1" in
    pons) echo dev.pons.cli ;;
    ponsd) echo dev.pons.ponsd ;;
  esac
}

sign() { # sign <file> <binary name>
  [ -n "${APPLE_SIGNING_IDENTITY:-}" ] || return 0
  # Sign by the certificate's SHA-1 when the import step found it: a name only
  # resolves through macOS's identity lookup, which says "no identity found"
  # on a runner without a login session (the Studio's) even though the
  # identity is in PONS_KEYCHAIN. The SHA-1 names it exactly.
  local who="${PONS_SIGNING_SHA1:-$APPLE_SIGNING_IDENTITY}"
  local args=(--force --sign "$who" --identifier "$(identifier "$2")" --options runtime)
  [ -n "${PONS_KEYCHAIN:-}" ] && args+=(--keychain "$PONS_KEYCHAIN")
  codesign "${args[@]}" "$1"
  codesign --verify --strict "$1"
  codesign -dr - "$1" >/dev/null 2>&1
}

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
    sign "$out/$b-universal-apple-darwin" "$b"
  done
else
  host="$(rustc -vV | sed -n 's/^host: //p')"
  build ""
  for b in "${bins[@]}"; do
    cp "$target_dir/$profile/$b" "$out/$b-$host"
    sign "$out/$b-$host" "$b"
  done
fi

ls -l "$out"
