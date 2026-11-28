#!/usr/bin/env bash
# Signs macOS binaries and apps with a Developer ID certificate (hardened runtime, secure
# timestamp), has Apple notarize them, and staples the ticket to apps. Without the
# certificate it does nothing: the files stay ad-hoc signed, as the build left them.
#
#   macos-sign.sh <binary or .app>...
#
# Environment (GitHub secrets, see "Signing and notarizing" in the README):
#   MACOS_CERTIFICATE             the Developer ID Application certificate, a .p12 in base64
#   MACOS_CERTIFICATE_PASSWORD    its password
#   and the notary service's credentials, either an App Store Connect API key:
#   APPLE_API_KEY                 the .p8 file's contents
#   APPLE_API_KEY_ID, APPLE_API_ISSUER
#   or an Apple ID with an app-specific password:
#   APPLE_ID, APPLE_APP_PASSWORD, APPLE_TEAM_ID
set -euo pipefail

if [ -z "${MACOS_CERTIFICATE:-}" ]; then
  echo "No MACOS_CERTIFICATE: $* stay ad-hoc signed and are not notarized."
  exit 0
fi

work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sign.XXXXXX")"
keychain="$work/signing.keychain-db"
keychain_password="$(uuidgen)"
searched=()
while IFS= read -r k; do
  k="${k#"${k%%[![:space:]]*}"}"
  searched+=("${k//\"/}")
done < <(security list-keychains -d user)

cleanup() {
  # Put the keychain search list back, then drop the keychain with the certificate.
  security list-keychains -d user -s ${searched[@]+"${searched[@]}"} || true
  security delete-keychain "$keychain" 2> /dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

# notarytool's credentials.
if [ -n "${APPLE_API_KEY:-}" ]; then
  printf '%s\n' "$APPLE_API_KEY" > "$work/key.p8"
  notary=(--key "$work/key.p8" --key-id "${APPLE_API_KEY_ID:?}" --issuer "${APPLE_API_ISSUER:?}")
elif [ -n "${APPLE_ID:-}" ]; then
  notary=(--apple-id "$APPLE_ID" --password "${APPLE_APP_PASSWORD:?}" --team-id "${APPLE_TEAM_ID:?}")
else
  echo "::error::MACOS_CERTIFICATE is set, but not the notary's credentials: APPLE_API_KEY," \
    "APPLE_API_KEY_ID and APPLE_API_ISSUER, or APPLE_ID, APPLE_APP_PASSWORD and APPLE_TEAM_ID"
  exit 1
fi

# The certificate goes in a keychain of its own, which codesign may use without asking.
printf '%s' "$MACOS_CERTIFICATE" | base64 --decode > "$work/certificate.p12"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$work/certificate.p12" -k "$keychain" -f pkcs12 \
  -P "${MACOS_CERTIFICATE_PASSWORD:-}" -T /usr/bin/codesign > /dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" > /dev/null
security list-keychains -d user -s "$keychain" ${searched[@]+"${searched[@]}"}
identity="$(security find-identity -p codesigning "$keychain" |
  awk '/"Developer ID Application: / { print $2; exit }')"
if [ -z "$identity" ]; then
  echo "::error::MACOS_CERTIFICATE holds no Developer ID Application identity"
  exit 1
fi

for path in "$@"; do
  name="$(basename "$path")"
  echo "Signing $name"
  codesign --force --options runtime --timestamp --keychain "$keychain" --sign "$identity" "$path"
  codesign --verify --strict --verbose=2 "$path"

  echo "Notarizing $name"
  ditto -c -k --keepParent "$path" "$work/$name.zip"
  result="$(xcrun notarytool submit "$work/$name.zip" "${notary[@]}" --wait --timeout 30m \
    --output-format json)"
  status="$(printf '%s' "$result" | python3 -c 'import json, sys; print(json.load(sys.stdin).get("status", ""))')"
  if [ "$status" != "Accepted" ]; then
    id="$(printf '%s' "$result" | python3 -c 'import json, sys; print(json.load(sys.stdin).get("id", ""))')"
    echo "::error::Apple's notary service answered \"$status\" for $name"
    [ -n "$id" ] && xcrun notarytool log "$id" "${notary[@]}" || true
    exit 1
  fi

  # A ticket can be stapled to an app; for a bare binary macOS looks it up online.
  if [[ "$path" == *.app ]]; then
    xcrun stapler staple "$path"
  fi
done
