#!/usr/bin/env bash
# Packs the release build as dist/anemo-<tag>-aarch64-apple-darwin.tar.gz: the binary, both
# licenses, the README and THIRD-PARTY-NOTICES.html (generated beforehand by
# scripts/third-party-notices.sh), in one top-level directory; next to it <archive>.sha256. The
# binary's `--version` must be the tag's version.
# Usage: release-archive.sh <tag>
set -euo pipefail

tag=$1
target=aarch64-apple-darwin
name=anemo-$tag-$target

rm -rf "dist/$name"
mkdir -p "dist/$name"
cp "target/$target/release/anemo" "dist/$name/"
cp LICENSE-MIT LICENSE-APACHE README.md THIRD-PARTY-NOTICES.html "dist/$name/"

said=$("dist/$name/anemo" --version)
if [[ $said != "anemo ${tag#v}" ]]; then
  echo "the binary says \"$said\", not \"anemo ${tag#v}\"" >&2
  exit 1
fi
echo "$said"

cd dist
archive=$name.tar.gz
# No AppleDouble (._*) files from macOS tar.
COPYFILE_DISABLE=1 tar -czf "$archive" "$name"
shasum -a 256 "$archive" > "$archive.sha256"
rm -rf "$name"
cat "$archive.sha256"
