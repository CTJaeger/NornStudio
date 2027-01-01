#!/usr/bin/env bash
# Sign the release files for the app's own update and write latest.json
# (issue #117).
#
# Runs in the release job after the release was created. Needs minisign 2
# and the secret key in UPDATE_SIGNING_KEY (the file contents of the
# password-less minisign2 key pair from `minisign -G -W`, the same format
# Ogmara signs with). The signature names the version and the file, so an
# old file can never be offered as a new one — and the script verifies
# every signature with the public key that is built into the app before
# writing the feed, so a release never ships a file the app would refuse.
#
# Usage: sign-update.sh <folder with the release files> <version> <tag>
set -euo pipefail

[ $# -eq 3 ] || { echo "usage: $0 <folder> <version> <tag>" >&2; exit 1; }
dir=$1 version=$2 tag=$3
[ -n "${UPDATE_SIGNING_KEY:-}" ] || { echo "error: no UPDATE_SIGNING_KEY" >&2; exit 1; }

# The public key built into the app (tauri.conf.json holds the base64 of
# the minisign public-key file).
root=$(cd "$(dirname "$0")/.." && pwd)
pub=$(node -p "require('$root/src-tauri/tauri.conf.json').plugins.updater.pubkey")
[ -n "$pub" ] || { echo "error: tauri.conf.json carries no updater pubkey" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
(umask 077; printf '%s\n' "$UPDATE_SIGNING_KEY" > "$work/key")
printf '%s' "$pub" | base64 -d > "$work/pub"

# The targets the app can install in place, with the file names the
# bundles carry (Package::target / Package::file_name in
# src-tauri/src/commands/update.rs). The MSI is optional: the Windows job
# builds the NSIS installer first and the MSI beside it.
sign_one() {
	target=$1 file=$2
	[ -f "$dir/$file" ] || { echo "error: $file is missing" >&2; exit 1; }
	comment=$(printf 'timestamp:%s\tfile:%s\tversion:%s' "$(date +%s)" "$file" "$version")
	minisign -S -s "$work/key" -m "$dir/$file" -x "$work/sig" -t "$comment" < /dev/null > /dev/null
	# What the app will do: verify with the built-in key, and the trusted
	# comment must come back unchanged.
	signed=$(minisign -V -Q -p "$work/pub" -m "$dir/$file" -x "$work/sig" 2>/dev/null) || signed=
	[ "$signed" = "$comment" ] || { echo "error: the signature of $file is not valid in the app" >&2; exit 1; }
	entry="\"$target\": {
      \"signature\": \"$(base64 -w0 "$work/sig")\",
      \"url\": \"https://github.com/Test0rMaik/NornStudio/releases/download/$tag/$file\"
    }"
	platforms="${platforms:+$platforms,}
    $entry"
}

platforms=
sign_one linux-x86_64-appimage "Norn.Studio_${version}_amd64.AppImage"
sign_one windows-x86_64-nsis "Norn.Studio_${version}_x64-setup.exe"
if [ -f "$dir/Norn.Studio_${version}_x64_en-US.msi" ]; then
	sign_one windows-x86_64-msi "Norn.Studio_${version}_x64_en-US.msi"
fi

cat > "$dir/latest.json" <<JSON
{
  "version": "$version",
  "pub_date": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "platforms": {$platforms
  }
}
JSON
node -e "JSON.parse(require('fs').readFileSync('$dir/latest.json', 'utf8'))" \
	|| { echo "error: latest.json is not valid JSON" >&2; exit 1; }
echo "wrote latest.json for $version, signed for the app's own key"