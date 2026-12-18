# anemo

Fans and temperatures of your Apple Silicon Mac, in the terminal.

anemo reads the System Management Controller (SMC) directly: every fan's speed against its
own minimum and maximum, and every temperature sensor the Mac has, found at run time and
grouped into CPU performance cores, efficiency cores, GPU, SSD, battery and the rest. Two
time-series charts follow the fans and the hottest sensor of each group over the last 1, 5 or
10 minutes. Reading needs no root.

Fan control (fixed speeds and temperature curves, through a small root daemon) is the next
milestone; this one only reads.

## Requirements

- An Apple Silicon Mac (it is developed on an M3 Pro, `Mac15,7`). It does not build elsewhere.
- Rust 1.93 (pinned in `rust-toolchain.toml`; rustup picks it up).
- A terminal with truecolor for the full palette; others get the nearest 256 colours.

## Run

```sh
cargo run --release -p anemo-tui
# or every half second
cargo run --release -p anemo-tui -- --interval 0.5
```

| Key | |
|---|---|
| `Tab`, `1`, `2` | overview, sensors |
| `w` | chart window: 1, 5 or 10 minutes |
| `j` `k`, `g` `G` | scroll the sensors |
| `?` | help |
| `q` | quit |

A value marked `~` on the sensors page has held exactly for 30 seconds: core and GPU sensors
park at a fixed value while their cluster idles, so such a sensor is left out of its group's
figures. The SSD and the battery move slowly and are never marked.

## Layout

- `crates/core`: the UI-free core: the SMC (`smc`, the only unsafe code, in `smc::apple`),
  value types, sensor groups, the sampler and its staleness rule, histories. No terminal code
  and no UI text.
- `crates/tui`: the `anemo` binary on ratatui.
- `spikes/smc-write`: a throwaway experiment that **writes to the SMC as root**: it takes one
  fan to a fixed speed for a few seconds and gives it back (`--restore` hands every fan back).
  It is not part of the workspace. Read its source before running it.

Modules use `foo.rs` with `foo/`, and unit tests live in `foo/tests.rs`.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

MIT or Apache-2.0, at your option.
