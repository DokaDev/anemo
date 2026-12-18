# anemo

Fans and temperatures of your Apple Silicon Mac, in the terminal.

anemo reads the System Management Controller (SMC) directly: every fan's speed against its
own minimum and maximum, and every temperature sensor the Mac has, found at run time and
grouped into CPU performance cores, efficiency cores, GPU, SSD, battery and the rest. Two
time-series charts follow the fans and the hottest sensor of each group over the last 1, 5 or
10 minutes. Reading needs no root.

Run as root (`sudo anemo`), it also holds a fan at a speed you pick, and hands it back to the
system when you say so or when anemo ends. Temperature curves, and a small root daemon that
keeps them running without the TUI, come next.

## Requirements

- An Apple Silicon Mac (it is developed on an M3 Pro, `Mac15,7`). It does not build elsewhere.
- Rust 1.93 (pinned in `rust-toolchain.toml`; rustup picks it up).
- A terminal with truecolor for the full palette; others get the nearest 256 colours.

## Run

```sh
cargo build --release -p anemo-tui
./target/release/anemo                    # read only
sudo ./target/release/anemo               # and control the fans
./target/release/anemo --interval 0.5     # read every half second
```

| Key | |
|---|---|
| `Tab`, `1`, `2` | overview, sensors |
| `w` | chart window: 1, 5 or 10 minutes |
| `j` `k` | overview: pick a fan; sensors: scroll (`g` `G` ends) |
| `+` `-`, `PgUp` `PgDn` | hold the fan 100 or 500 rpm faster or slower (root) |
| `x` | hold it at its maximum (root) |
| `a`, `A` | hand it, or every fan, back to the system (root) |
| `?` | help |
| `q` | quit, handing every fan back |

## Fan control and its safety

The SMC enforces nothing, so anemo does:

- A target stays within the fan's own minimum and maximum, as the firmware reports them.
- A fan whose mode reads manual when anemo did not set it belongs to another app and is not
  taken. Quit other fan apps (Macs Fan Control, Stats' fan control) first.
- When a CPU or GPU sensor reaches 95 °C, or none can be read, every fan anemo holds goes to
  its maximum, and no lower target is taken until the hottest is below 90 °C. Cooling only goes
  up; the fans stay at max after that for you to lower.
- While anemo holds a fan, the guard looks every second, whatever `--interval` is.
- A held fan the system took back (after sleep) is taken again 5 seconds later, at most three
  times in two minutes; then the system keeps it.
- Every fan anemo holds goes back to the system when anemo ends: `q`, Ctrl-C, SIGTERM, SIGHUP,
  SIGQUIT, a closed terminal, a panic. anemo says when one did not come back, and a fan that
  will not go back stays on screen as `NOT BACK` while anemo keeps trying. Nothing can hand a
  fan back after `kill -9`: then run `sudo anemo --restore` (a restart does too).

"Back to the system" means anemo writes the fan's mode to automatic and steps aside: the SMC
firmware and macOS (`thermalmonitord`) drive it as they do with no fan app installed.

A value marked `~` on the sensors page has held exactly for 30 seconds: core and GPU sensors
park at a fixed value while their cluster idles, so such a sensor is left out of its group's
figures. The SSD and the battery move slowly and are never marked.

## Layout

- `crates/core`: the UI-free core: the SMC (`smc`; its IOKit calls in `smc::apple` and
  `geteuid` in `system` are the only unsafe code), value types, sensor groups, the sampler and
  its staleness rule, histories, fan control (`control`). No terminal code and no UI text.
- `crates/tui`: the `anemo` binary on ratatui; the device thread (`device`) owns the SMC.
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
