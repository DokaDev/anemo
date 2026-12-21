#!/usr/bin/env bash
# check-tools.sh <tool>: one of the checkers CI runs, as its release binary for x86_64 Linux:
# `actionlint` (the workflows) or `cargo-deny` (deny.toml). Each is pinned to a version and to
# the SHA-256 of its archive (from the GitHub release's asset digest); a download that does not
# match fails here. CI tools only, never
# dependencies of anemo. Installed in $RUNNER_TEMP/bin, which goes on the PATH of the steps after
# this one.
# To bump one: change its version and its digest together.
set -euo pipefail

actionlint_version=1.7.12
actionlint_sha256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
cargo_deny_version=0.22.3
cargo_deny_sha256=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c

if [[ $(uname -sm) != "Linux x86_64" ]]; then
  echo "check-tools.sh downloads the x86_64 Linux builds; this is $(uname -sm)" >&2
  exit 1
fi

bin=${RUNNER_TEMP:?}/bin
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$bin"

# fetch <url> <sha256>: the file in $work, downloaded with retries and checked.
fetch() {
  local file=$work/${1##*/}
  curl -sSfL --retry 9 --retry-all-errors --retry-max-time 600 --connect-timeout 30 -o "$file" "$1"
  if ! echo "$2  $file" | sha256sum -c --status -; then
    echo "$1: the download does not match its pinned SHA-256 ($2)" >&2
    return 1
  fi
}

case "${1:-}" in
  actionlint)
    name=actionlint_${actionlint_version}_linux_amd64.tar.gz
    fetch "https://github.com/rhysd/actionlint/releases/download/v$actionlint_version/$name" "$actionlint_sha256"
    tar -xzf "$work/$name" -C "$bin" actionlint
    "$bin/actionlint" -version
    ;;
  cargo-deny)
    name=cargo-deny-$cargo_deny_version-x86_64-unknown-linux-musl
    fetch "https://github.com/EmbarkStudios/cargo-deny/releases/download/$cargo_deny_version/$name.tar.gz" \
      "$cargo_deny_sha256"
    tar -xzf "$work/$name.tar.gz" -C "$bin" --strip-components=1 "$name/cargo-deny"
    "$bin/cargo-deny" --version
    ;;
  *)
    echo "usage: check-tools.sh actionlint|cargo-deny" >&2
    exit 2
    ;;
esac

if [[ -n ${GITHUB_PATH:-} ]]; then
  echo "$bin" >> "$GITHUB_PATH"
fi
