#!/usr/bin/env bash
# Stores the secrets the release workflow needs to sign and notarize macOS builds.
# Run it yourself in Terminal; it prompts for everything, and nothing is echoed or written to disk.
#
# Before running:
#   1. Export the certificate from Keychain Access: My Certificates → right-click
#      "Developer ID Application: …" → Export → .p12, with a password of your choice.
#   2. Create an app-specific password at https://account.apple.com → Sign-In and Security →
#      App-Specific Passwords (used only for notarization).
#
# Sets these GitHub Actions secrets on the repository:
#   MACOS_CERT_P12 (base64), MACOS_CERT_PASSWORD, APPLE_ID, APPLE_APP_PASSWORD, APPLE_TEAM_ID
# and saves the same Apple ID credentials in your login keychain as the notarytool profile
# "cw2daw-notary", for notarizing locally.

set -euo pipefail

command -v gh >/dev/null || { echo "gh (GitHub CLI) is required" >&2; exit 1; }
gh auth status >/dev/null 2>&1 || { echo "Run 'gh auth login' first" >&2; exit 1; }
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
echo "Setting notarization secrets for $repo"

read -r -p "Path to the exported .p12 file: " p12
p12=${p12/#\~/$HOME}
p12=${p12%\"}; p12=${p12#\"}; p12=${p12%\'}; p12=${p12#\'}
[ -f "$p12" ] || { echo "Not found: $p12" >&2; exit 1; }
read -r -s -p "Password of the .p12 file: " p12_password; echo

# Check the password and find the team ID before storing anything.
subject=$(openssl pkcs12 -in "$p12" -nokeys -passin fd:3 3<<<"$p12_password" 2>/dev/null \
  | openssl x509 -noout -subject 2>/dev/null) \
  || subject=$(openssl pkcs12 -legacy -in "$p12" -nokeys -passin fd:3 3<<<"$p12_password" 2>/dev/null \
  | openssl x509 -noout -subject 2>/dev/null) \
  || { echo "Could not read the .p12 (wrong password?)" >&2; exit 1; }
case "$subject" in
  *"Developer ID Application"*) ;;
  *) echo "The .p12 does not contain a Developer ID Application certificate: $subject" >&2; exit 1 ;;
esac
team_id=$(sed -n 's/.*OU *= *\([A-Z0-9]\{10\}\).*/\1/p' <<<"$subject")
[ -n "$team_id" ] || read -r -p "Team ID (10 characters): " team_id
echo "Certificate OK, team ID $team_id"

read -r -p "Apple ID (email) of the developer account: " apple_id
read -r -s -p "App-specific password: " app_password; echo

base64 -i "$p12" | gh secret set MACOS_CERT_P12 --repo "$repo"
gh secret set MACOS_CERT_PASSWORD --repo "$repo" <<<"$p12_password"
gh secret set APPLE_ID --repo "$repo" <<<"$apple_id"
gh secret set APPLE_APP_PASSWORD --repo "$repo" <<<"$app_password"
gh secret set APPLE_TEAM_ID --repo "$repo" <<<"$team_id"

xcrun notarytool store-credentials cw2daw-notary \
  --apple-id "$apple_id" --team-id "$team_id" --password "$app_password" >/dev/null \
  && echo "Saved notarytool profile 'cw2daw-notary' in your keychain" \
  || echo "Warning: could not validate the Apple ID credentials with notarytool; check the app-specific password" >&2

echo "Done. Secrets set on $repo:"
gh secret list --repo "$repo"
