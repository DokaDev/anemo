#!/usr/bin/env bash
# The tools that record the README's pictures (docs/demo/render.sh) on an Apple Silicon runner:
# VHS, the ffmpeg it drives and JetBrainsMono Nerd Font, each pinned to a version and to the
# SHA-256 of the file (from the GitHub release's asset digest); a download that does not match
# fails here. ttyd, which VHS also drives, publishes no macOS binary: it comes from Homebrew,
# which checks its own bottles, and its version is checked. So does tmux, which shows two windows at
# once in one tape. VHS records with the runner's Chrome.
# CI tools only, never dependencies of anemo.
# To bump one: change its version and its digest together.
set -euo pipefail

vhs_version=2.0.1
vhs_sha256=fd6ebdca9c4d824926c6eaf1d52c3ab164d47b122bcd155dbcb5bb8d0c5d0438
ffmpeg_release=b6.1.1
ffmpeg_sha256=8923876afa8db5585022d7860ec7e589af192f441c56793971276d450ed3bbfa
ttyd_version=1.7.7
nerd_fonts_version=v3.5.1
font_sha256=04d5e8f903693f9dd13e16f867e994834e681eb3c72c0d337a770dcda09010cf

if [[ $(uname -sm) != "Darwin arm64" ]]; then
  echo "demo-tools.sh sets up an Apple Silicon runner; this is $(uname -sm)" >&2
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
  if ! echo "$2  $file" | shasum -a 256 -c - >/dev/null; then
    echo "$1: the download does not match its pinned SHA-256 ($2)" >&2
    return 1
  fi
}

name=vhs_${vhs_version}_Darwin_arm64
fetch "https://github.com/charmbracelet/vhs/releases/download/v$vhs_version/$name.tar.gz" "$vhs_sha256"
tar -xzf "$work/$name.tar.gz" -C "$work"
install -m 0755 "$work/$name/vhs" "$bin/vhs"

fetch "https://github.com/eugeneware/ffmpeg-static/releases/download/$ffmpeg_release/ffmpeg-darwin-arm64.gz" \
  "$ffmpeg_sha256"
gunzip -c "$work/ffmpeg-darwin-arm64.gz" > "$bin/ffmpeg"
chmod 0755 "$bin/ffmpeg"

fetch "https://github.com/ryanoasis/nerd-fonts/releases/download/$nerd_fonts_version/JetBrainsMono.tar.xz" \
  "$font_sha256"
mkdir -p "$work/font" "$HOME/Library/Fonts"
tar -xJf "$work/JetBrainsMono.tar.xz" -C "$work/font"
cp "$work"/font/JetBrainsMonoNerdFont-*.ttf "$HOME/Library/Fonts/"

HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install ttyd tmux
got=$(ttyd --version)
if [[ $got != "ttyd version $ttyd_version"* ]]; then
  echo "Homebrew has another ttyd than $ttyd_version: $got" >&2
  exit 1
fi

if [[ -n ${GITHUB_PATH:-} ]]; then
  echo "$bin" >> "$GITHUB_PATH"
fi
"$bin/vhs" --version
"$bin/ffmpeg" -version | sed -n 1p
