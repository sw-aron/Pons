#!/usr/bin/env bash
# The free fallback for release signing (L111): creates a self-signed
# code-signing certificate for release.yml to sign Pons.app, ponsd and pons
# with, and prints the three repo secrets to add. The main path is a
# Developer ID Application certificate (docs/areas/ci.md, Code signing); use
# this when there's none. Either way a stable signature is what lets macOS
# remember privacy grants (Documents, Desktop, ...) for ponsd across launches
# and updates.
#
#   scripts/make-signing-cert.sh [output dir]     (default ~/.pons-signing)
#
# Writes <dir>/pons-signing.p12 (certificate and private key), its password
# and the base64 form the secret wants, all mode 0600, outside any git
# checkout. Nothing is written to the repo, to your login keychain or to
# GitHub: add the secrets yourself with the commands it prints.
#
# Keep the .p12 and its password safe. A new certificate changes the
# signature's designated requirement, so every Mac asks for its privacy
# grants once more after the next update; rotate only when it expires
# (10 years) or leaks. A Developer ID certificate can replace it later (same
# three secrets) and enables notarization. See "Code signing" in
# docs/SPEC.md and docs/areas/ci.md.
set -euo pipefail

[ "$(uname -s)" = Darwin ] || { echo "make-signing-cert.sh: run this on a Mac" >&2; exit 1; }

name="${PONS_SIGNING_NAME:-Pons Code Signing}"
days=3650
out="${1:-$HOME/.pons-signing}"
p12="$out/pons-signing.p12"

if [ -e "$p12" ]; then
  echo "$p12 already exists. Reuse it (a new certificate makes every Mac ask for its privacy grants again), or move it away first." >&2
  exit 1
fi
umask 077
mkdir -p "$out"
out="$(cd "$out" && pwd)"
p12="$out/pons-signing.p12"
if git -C "$out" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "$out is inside a git checkout; pick a directory outside any repository." >&2
  rmdir "$out" 2>/dev/null || true
  exit 1
fi

# Apple's LibreSSL, with 3DES for both the key and the certificate: a .p12
# that `security import` reads on every macOS version and OpenSSL 3 reads
# without -legacy (release.yml's prepare job checks the password with it).
openssl=/usr/bin/openssl
work="$(mktemp -d)"
keychain="$work/check.keychain-db"
# create-keychain adds the keychain to the user's search list; take it out
# again whatever happens.
cleanup() {
  if [ -e "$keychain" ]; then security delete-keychain "$keychain" 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

cat >"$work/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $name
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
EOF

"$openssl" req -x509 -new -newkey rsa:3072 -nodes -sha256 -days "$days" \
  -config "$work/cert.cnf" -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
password="$("$openssl" rand -hex 24)"
"$openssl" pkcs12 -export -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -name "$name" -inkey "$work/key.pem" -in "$work/cert.pem" \
  -passout "pass:$password" -out "$p12"
base64 <"$p12" | tr -d '\n' >"$p12.base64"
printf %s "$password" >"$out/pons-signing.password"
sha1="$("$openssl" x509 -in "$work/cert.pem" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g')"
expires="$("$openssl" x509 -in "$work/cert.pem" -noout -enddate | sed 's/notAfter=//')"

# Check it the way the release does: import into a throwaway keychain (never
# the login keychain) and sign a copy of a small binary with it.
kpass="$("$openssl" rand -hex 16)"
security create-keychain -p "$kpass" "$keychain"
security unlock-keychain -p "$kpass" "$keychain"
security import "$p12" -k "$keychain" -P "$password" -f pkcs12 -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$kpass" "$keychain" >/dev/null
cp /usr/bin/true "$work/probe"
codesign --force --sign "$sha1" --keychain "$keychain" --identifier dev.pons.probe --options runtime "$work/probe"
codesign --verify --strict "$work/probe"
codesign -dr - "$work/probe" 2>&1 | grep -q "certificate leaf = H\"$(tr 'A-F' 'a-f' <<<"$sha1")\"" \
  || { echo "the test signature doesn't name the new certificate" >&2; exit 1; }

cat <<EOF

Created a code-signing certificate "$name" (SHA-1 $sha1),
valid until $expires.

  $p12            certificate and private key
  $p12.base64     the same, base64 (APPLE_CERTIFICATE)
  $out/pons-signing.password  its password (APPLE_CERTIFICATE_PASSWORD)

Add the three repo secrets (Settings > Secrets and variables > Actions), or
with gh:

  gh secret set APPLE_CERTIFICATE -R sw-aron/Pons < "$p12.base64"
  gh secret set APPLE_CERTIFICATE_PASSWORD -R sw-aron/Pons < "$out/pons-signing.password"
  gh secret set APPLE_SIGNING_IDENTITY -R sw-aron/Pons --body "$sha1"

APPLE_SIGNING_IDENTITY is the certificate's SHA-1, so codesign can't confuse
it with another certificate of the same name. Back up $out somewhere safe
(a password manager), then you may delete it from this Mac.
EOF
