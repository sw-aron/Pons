#!/usr/bin/env bash
# The release's code-signing certificate, in a temporary keychain that lives
# only as long as the job (L111). Self-hosted runners run as a person's own
# account (the Mac mini's is the owner's), so this never touches the login
# keychain or the default keychain: it creates its own keychain in
# $RUNNER_TEMP, puts it first in the user's keychain search list (codesign,
# including Tauri's codesign calls, finds identities only there), and
# `cleanup` deletes it and restores the saved search list and default.
#
#   signing-keychain.sh import    needs APPLE_CERTIFICATE (base64 .p12),
#                                 APPLE_CERTIFICATE_PASSWORD,
#                                 APPLE_SIGNING_IDENTITY (name, e.g.
#                                 "Developer ID Application: <Company>
#                                 (<TEAMID>)", or SHA-1)
#   signing-keychain.sh cleanup   safe to run when import never did
#
# import exports PONS_KEYCHAIN and PONS_SIGNING_SHA1 to $GITHUB_ENV (when
# set), without printing the identity. See "Code signing" in docs/SPEC.md.
set +x
set -euo pipefail
umask 077

# Physical path: the search list shows keychains that way (/tmp is /private/tmp).
keychain="$(cd "${RUNNER_TEMP:?RUNNER_TEMP is not set}" && pwd -P)/pons-signing.keychain-db"
state="${keychain%.keychain-db}.state"

# The user's keychain search list without $1, one path per line.
search_list_without() {
  security list-keychains -d user | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//' | awk -v exclude="$1" '$0 != exclude'
}

remove_keychain() {
  local result=0 rest=() original_default
  if [ -e "$keychain" ]; then
    security delete-keychain "$keychain" || { rm -f "$keychain" || result=1; }
  fi
  if [ -f "$state/ready" ]; then
    original_default="$(cat "$state/default")"
    # Empty: the user had no default keychain; import never set one, so leave it.
    if [ -n "$original_default" ]; then
      security default-keychain -d user -s "$original_default" || result=1
    fi
    while IFS= read -r k; do [ -n "$k" ] && rest+=("$k"); done <"$state/search-list"
    security list-keychains -d user -s ${rest[@]+"${rest[@]}"} || result=1
    # Keep the snapshot if restoration fails so the always() step can retry.
    if [ "$result" = 0 ]; then rm -rf "$state"; fi
  fi
  return "$result"
}

case "${1:-}" in
  import)
    for v in APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY; do
      [ -n "${!v:-}" ] || { echo "::error::$v is not set (see scripts/make-signing-cert.sh)"; exit 1; }
    done
    remove_keychain # a stale one from a run that didn't clean up
    mkdir -p "$state"
    search_list_without "$keychain" >"$state/search-list"
    # A runner that runs as a background user with no login session (the
    # Studio's LaunchDaemons) has no default keychain at all: save "none"
    # (an empty file) rather than fail, and cleanup then leaves it unset.
    { security default-keychain -d user 2>/dev/null || true; } \
      | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//' >"$state/default"
    touch "$state/ready" # all recovery state exists before create-keychain
    password="$(openssl rand -hex 24)"
    echo "::add-mask::$password"
    p12="$(mktemp "$RUNNER_TEMP/pons-signing.XXXXXX")"
    # Roll back immediately on import failure, as well as in always().
    on_import_exit() {
      local exit_status=$?
      rm -f "$p12"
      if [ "$exit_status" != 0 ]; then remove_keychain || true; fi
      exit "$exit_status"
    }
    trap on_import_exit EXIT
    printf %s "$APPLE_CERTIFICATE" | base64 --decode >"$p12"

    security create-keychain -p "$password" "$keychain"
    # No auto-lock for 6 hours: a build takes far longer than the default 5
    # minutes, and the identity is used at the very end.
    security set-keychain-settings -lut 21600 "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    security import "$p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -f pkcs12 -T /usr/bin/codesign >/dev/null \
      || { echo "::error::couldn't import APPLE_CERTIFICATE (wrong APPLE_CERTIFICATE_PASSWORD?)"; remove_keychain; exit 1; }
    # Lets codesign use the key without a keychain dialog nobody can click.
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null

    # A Developer ID signature needs Apple's intermediate ("Developer ID
    # Certification Authority", G2 for current certificates, the original for
    # older ones) to build its chain; a self-hosted Mac without Xcode may not
    # have it. Into this keychain only. Harmless for a self-signed one.
    for ca in DeveloperIDG2CA DeveloperIDCA; do
      if curl -fsSL --retry 3 -o "$RUNNER_TEMP/$ca.cer" "https://www.apple.com/certificateauthority/$ca.cer"; then
        security import "$RUNNER_TEMP/$ca.cer" -k "$keychain" >/dev/null 2>&1 || true
        rm -f "$RUNNER_TEMP/$ca.cer"
      else
        echo "::warning::couldn't download Apple's $ca.cer; a Developer ID signature may fail to build its chain"
      fi
    done

    # Ours first, everything else as it was.
    rest=()
    while IFS= read -r k; do [ -n "$k" ] && rest+=("$k"); done <"$state/search-list"
    security list-keychains -d user -s "$keychain" ${rest[@]+"${rest[@]}"}

    identities="$(security find-identity -p codesigning "$keychain")"
    line="$(grep -iF -- "$APPLE_SIGNING_IDENTITY" <<<"$identities" | head -1 || true)"
    if [ -z "$line" ]; then
      echo "::error::APPLE_SIGNING_IDENTITY isn't a code-signing identity in APPLE_CERTIFICATE."
      remove_keychain
      exit 1
    fi
    sha1="$(awk '{print $2}' <<<"$line")"
    # Diagnostics without the identity: how many identities macOS trusts for
    # signing here (0 means the chain doesn't verify on this machine).
    echo "Signing identities in the temporary keychain: $(grep -c ')' <<<"$identities" || true) found, $(security find-identity -v -p codesigning "$keychain" | grep -c ')' || true) valid"
    # Tauri logs the resolved identity; mask the derived hash as well as the
    # original GitHub secret (which may have been the certificate's name).
    echo "::add-mask::$sha1"
    if [ -n "${GITHUB_ENV:-}" ]; then
      { echo "PONS_KEYCHAIN=$keychain"; echo "PONS_SIGNING_SHA1=$sha1"; } >>"$GITHUB_ENV"
    fi
    ;;
  cleanup)
    remove_keychain
    echo "Removed the temporary signing keychain and restored keychain settings."
    ;;
  *)
    echo "usage: signing-keychain.sh import|cleanup" >&2
    exit 2
    ;;
esac
