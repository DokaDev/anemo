#!/usr/bin/env bash
# Every picture the README shows from https://dokadev.github.io/anemo/demo/ must be one a tape
# makes (docs/demo/render.sh): <name>.gif needs docs/demo/tapes/<name>.tape, <name>.png a tape
# that takes `Screenshot <name>.png`. Otherwise the README links to a file that is never published.
set -euo pipefail
cd "$(dirname "$0")/../.."

tapes=docs/demo/tapes
missing=0
while read -r name; do
  case $name in
    *.gif) [[ -f $tapes/${name%.gif}.tape && $name != settings.gif ]] && continue ;;
    *.png) grep -qxF "Screenshot $name" "$tapes"/*.tape && continue ;;
  esac
  echo "README.md shows demo/$name, which no tape in $tapes makes" >&2
  missing=1
done < <(grep -oE 'https://dokadev\.github\.io/anemo/demo/[A-Za-z0-9_-]+\.(gif|png)' README.md | sed 's|.*/||' | sort -u)
exit "$missing"
