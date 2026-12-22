#!/usr/bin/env bash
# no-demo.sh <binary>: fails unless this is the real anemo, with nothing of the demo build (the
# feature `demo` of anemo-tui): a simulated Mac and no way to the SMC.
set -euo pipefail

bin=${1:?usage: no-demo.sh <binary>}
# Every check is made, so that each can be seen to fail.
failed=0
version=$("$bin" --version)
if [[ $version == *demo* ]]; then
  echo "$bin says that it is a demo: $version" >&2
  failed=1
fi
if grep -qaF 'simulated, not this Mac' "$bin"; then
  echo "$bin has the simulated Mac in it" >&2
  failed=1
fi
linked=$(otool -L "$bin")
if [[ $linked != *IOKit.framework* ]]; then
  echo "$bin does not link IOKit: it cannot reach the SMC" >&2
  failed=1
fi
if ((failed)); then
  exit 1
fi
echo "$bin is the real anemo ($version)"
