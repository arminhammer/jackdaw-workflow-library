#!/usr/bin/env bash
# Install a pinned solidcraft-cli (linux x86_64) after verifying the release archive's sha256.
# Usage: scripts/install-solidcraft.sh [destination]    (default: tools/solidcraft, git-ignored)
set -euo pipefail
VERSION=0.48.1
SHA256=0781bd71de0a67a4bf98ad9e2cc8aa5248d3b6e7db2b7f1dfae7f426555d8b67
ASSET="solidcraft-${VERSION}-linux-x86_64.tar.gz"
URL="https://github.com/tangency-labs/solidcraft/releases/download/v${VERSION}/${ASSET}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${1:-$HERE/tools/solidcraft}"
if [ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]; then
  echo "only linux x86_64 is pinned; install solidcraft-cli ${VERSION} yourself" >&2
  exit 1
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/$ASSET" "$URL"
echo "$SHA256  $tmp/$ASSET" | sha256sum -c - || { echo "checksum mismatch, not installing" >&2; exit 1; }
mkdir -p "$DEST" "$tmp/x"
tar -xzf "$tmp/$ASSET" -C "$tmp/x"
cp -a "$tmp/x/." "$DEST/"
CLI="$DEST/solidcraft-${VERSION}-linux-x86_64/bin/solidcraft-cli"
[ -f "$CLI" ] || { echo "solidcraft-cli not found in the archive" >&2; exit 1; }
chmod +x "$CLI"
"$CLI" --version
echo "installed: $CLI"
