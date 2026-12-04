#!/usr/bin/env bash
# Checks that Pons.app and its bundled pons and ponsd are code-signed with a
# real identity (not ad-hoc, not unsigned), with the fixed identifiers and the
# hardened runtime, and that ponsd's embedded Info.plist is bound to its
# signature. The release fails if this does (L111): without a stable
# signature macOS forgets ponsd's privacy grants and asks on every access.
#
#   check-signature.sh <path to Pons.app> [expected certificate SHA-1]
#
# With a SHA-1 (the release workflow passes the imported certificate's), every
# signature's leaf certificate must be that one. A Developer ID signature must
# also carry a Team ID (the same on all three) and Apple's anchor in its
# designated requirement. With PONS_NOTARIZED=1 the app must also pass
# Gatekeeper and have its ticket stapled. See "Code signing" in docs/SPEC.md.
set +x
set -euo pipefail

app="${1:?usage: check-signature.sh <Pons.app> [certificate SHA-1]}"
want_sha1="$(tr 'a-f' 'A-F' <<<"${2:-}")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failed=0
teams=""

fail() { echo "::error::$*"; failed=1; }

check_slice() { # check_slice <path> <identifier or empty> <architecture>
  local path="$1" id="$2" arch="$3" info dr
  echo "== $path ($arch)"
  if ! info="$(codesign --arch "$arch" -dvv "$path" 2>&1)"; then
    fail "$path ($arch): no readable code signature"
    return
  fi
  dr="$(codesign --arch "$arch" -dr - "$path" 2>&1)" || { fail "$path: no designated requirement"; return; }
  # Authority and designated requirements can contain the secret's name or
  # hash. Inspect them without writing their values to the job log.
  printf '%s\n' "$info" | grep -E '^(Identifier|CodeDirectory|Info.plist)' || true
  if [ -n "$id" ]; then
    grep -qxF "Identifier=$id" <<<"$info" || fail "$path: identifier isn't $id"
    grep -qF "designated => identifier \"$id\"" <<<"$dr" || fail "$path: designated requirement doesn't name $id (macOS couldn't remember its grants)"
  fi
  if grep -q '^Signature=adhoc' <<<"$info"; then fail "$path: ad-hoc signature, not the release identity"; fi
  grep -q '^Authority=' <<<"$info" || fail "$path: no signing certificate"
  grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<<"$info" || fail "$path: no hardened runtime"
  if [ "$id" = dev.pons.ponsd ] || [ "$id" = dev.pons.cli ]; then
    grep -q '^Info.plist entries=' <<<"$info" || fail "$path ($arch): no embedded Info.plist bound to its signature"
  fi
  if grep -q '^Authority=Developer ID Application' <<<"$info"; then
    local team
    team="$(sed -n 's/^TeamIdentifier=//p' <<<"$info")"
    if [ -z "$team" ] || [ "$team" = "not set" ]; then fail "$path: Developer ID signature without a Team ID"; fi
    teams="$teams $team"
    grep -qF "anchor apple generic" <<<"$dr" || fail "$path: Developer ID signature whose requirement lacks Apple's anchor"
  fi
  if [ -n "$want_sha1" ]; then
    rm -f "$work"/cert*
    codesign --arch "$arch" -d --extract-certificates="$work/cert" "$path" 2>/dev/null \
      || { fail "$path ($arch): cannot extract signing certificate"; return; }
    local got
    got="$(shasum -a 1 "$work/cert0" | cut -d' ' -f1 | tr 'a-f' 'A-F')"
    [ "$got" = "$want_sha1" ] || fail "$path ($arch): signed by another certificate"
  fi
}

check() { # check <path> <identifier or empty> [Mach-O executable for a bundle]
  local path="$1" id="$2" binary="${3:-$1}" arches arch
  arches="$(lipo -archs "$binary")" || { fail "$binary: cannot read architectures"; return; }
  [ -n "$arches" ] || { fail "$binary: no architectures"; return; }
  for arch in $arches; do check_slice "$path" "$id" "$arch"; done
}

echo "== codesign --verify --deep --strict $app"
codesign --verify --deep --strict --all-architectures --verbose=2 "$app" || fail "$app doesn't verify"
main="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
check "$app" dev.pons.app "$app/Contents/MacOS/$main"
check "$app/Contents/MacOS/pons" dev.pons.cli
check "$app/Contents/MacOS/ponsd" dev.pons.ponsd
# Deep verification accepts valid ad-hoc signatures. Inspect any additional
# Mach-O code too, including code added to Resources or Frameworks later.
while IFS= read -r -d '' binary; do
  case "$binary" in
    "$app/Contents/MacOS/$main"|"$app/Contents/MacOS/pons"|"$app/Contents/MacOS/ponsd") continue ;;
  esac
  if file -b "$binary" | grep -q 'Mach-O'; then check "$binary" ""; fi
done < <(find "$app/Contents" -type f -print0)

if [ -n "$teams" ] && [ "$(tr ' ' '\n' <<<"$teams" | sed '/^$/d' | sort -u | wc -l | tr -d ' ')" != 1 ]; then
  fail "the app, pons and ponsd have different Team IDs:$teams"
fi

if [ "${PONS_NOTARIZED:-}" = 1 ]; then
  echo "== Gatekeeper and stapled ticket"
  spctl --assess --type execute -vv "$app" || fail "$app: Gatekeeper rejects it (not notarized?)"
  xcrun stapler validate "$app" || fail "$app: no stapled notarization ticket"
fi

if [ "$failed" != 0 ]; then
  echo "::error::$app isn't signed the way a release must be; see above."
  exit 1
fi
echo "Signed: $app, pons, ponsd."
