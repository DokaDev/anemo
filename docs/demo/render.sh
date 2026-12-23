#!/usr/bin/env bash
# Renders the README's recordings with VHS: every docs/demo/tapes/*.tape into <out-dir>, as
# <name>.gif and the stills the tape takes.
#   docs/demo/render.sh <out-dir>
# Needs vhs, ttyd, ffmpeg, tmux and JetBrainsMono Nerd Font. It records the demo build of anemo (a
# simulated Mac, never shipped), which it builds itself; ANEMO_DEMO_BIN names one built already.
# Each tape has a simulated Mac of its own, in a scratch folder, with its daemon. A tape whose Wait
# does not match the screen fails the run: the recordings never show a screen anemo no longer has.
set -euo pipefail

if [ $# -ne 1 ]; then
  echo "usage: $0 <out-dir>" >&2
  exit 2
fi
demo=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
for tool in vhs ttyd ffmpeg tmux; do
  command -v "$tool" >/dev/null || { echo "$tool is not on the PATH" >&2; exit 1; }
done

bin=${ANEMO_DEMO_BIN:-}
if [ -z "$bin" ]; then
  cargo build --release --locked --features demo --manifest-path "$demo/../../crates/tui/Cargo.toml"
  target=$(cargo metadata --no-deps --format-version 1 --manifest-path "$demo/../../Cargo.toml" |
    sed -E 's/.*"target_directory":"([^"]*)".*/\1/')
  bin=$target/release/anemo
fi
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")
version=$("$bin" --version)
if [[ $version != *demo* ]]; then
  echo "$bin is not a demo build: it would record, and drive, this Mac" >&2
  exit 1
fi
echo "$version"

scratch=$(mktemp -d)
daemon=
# Ends what a tape leaves behind: its tmux and its daemon.
end_mac() {
  tmux -L anemo-demo kill-server 2>/dev/null || true
  if [ -n "$daemon" ]; then
    kill "$daemon" 2>/dev/null || true
    wait "$daemon" 2>/dev/null || true
    daemon=
  fi
}
trap 'end_mac; rm -rf "$scratch"' EXIT

failed=()
for tape in "$demo"/tapes/*.tape; do
  name=$(basename "$tape" .tape)
  [ "$name" = settings ] && continue
  run=$scratch/$name
  mkdir -p "$run/work" "$run/bin" "$run/mac"
  cp "$tape" "$demo/tapes/settings.tape" "$run/work/"
  # The tape's `anemo`: the demo, on a Mac of its own.
  cat > "$run/bin/anemo" <<WRAPPER
#!/bin/sh
export ANEMO_DEMO_DIR='$run/mac' COLORTERM=truecolor
unset NO_COLOR
exec '$bin' "\$@"
WRAPPER
  chmod +x "$run/bin/anemo"
  # The Mac begins here, and its load with it.
  ANEMO_DEMO_DIR=$run/mac "$bin" daemon run 2>"$run/daemon.log" &
  daemon=$!
  if (cd "$run/work" && PATH="$run/bin:$PATH" vhs "$name.tape" -o "$out/$name.gif") && [ -s "$out/$name.gif" ]; then
    # Every still the tape says it takes.
    while read -r _ png; do
      if [ -s "$run/work/$png" ]; then
        mv "$run/work/$png" "$out/"
      else
        echo "$name.tape took no $png" >&2
        failed+=("$name")
      fi
    done < <(grep '^Screenshot ' "$tape")
  else
    failed+=("$name")
    cat "$run/daemon.log" >&2
  fi
  end_mac
done

ls -l "$out"
if [ ${#failed[@]} -gt 0 ]; then
  echo "These recordings no longer match anemo: ${failed[*]}" >&2
  exit 1
fi
