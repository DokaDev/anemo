#!/usr/bin/env bash
# Writes the Homebrew formula of release <tag> to stdout: the Apple Silicon archive, downloaded
# from <base-url>, with its checksum from <dist> (release-archive.sh's .sha256 file).
# Usage: homebrew-formula.sh <tag> <base-url> <dist>
set -euo pipefail

tag=$1
base=$2
dist=$3

file=$dist/anemo-$tag-aarch64-apple-darwin.tar.gz.sha256
if [[ ! -f $file ]]; then
  echo "no $file" >&2
  exit 1
fi
sha=$(cut -d ' ' -f 1 "$file")

cat << FORMULA
class Anemo < Formula
  desc "Fans and temperatures of your Apple Silicon Mac, in the terminal"
  homepage "https://github.com/DokaDev/anemo"
  url "$base/anemo-$tag-aarch64-apple-darwin.tar.gz"
  sha256 "$sha"
  license any_of: ["MIT", "Apache-2.0"]

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "anemo"
    doc.install "README.md", "THIRD-PARTY-NOTICES.html"
  end

  def caveats
    <<~EOS
      anemo controls the fans as root: it asks for your password, through sudo.
      To only read fans and temperatures, with no password:
        anemo --view
      If anemo is ever killed while it holds a fan, hand the fans back with:
        anemo --restore
      To have fans follow their curves with no anemo open, install the daemon:
        anemo daemon install
      It keeps its own copy of anemo: after brew upgrade, run that again.
      Before brew uninstall anemo, take the daemon away:
        anemo daemon uninstall
    EOS
  end

  test do
    assert_equal "anemo #{version}", shell_output("#{bin}/anemo --version").strip
    assert_match "uninstall", shell_output("#{bin}/anemo daemon --help")
  end
end
FORMULA
