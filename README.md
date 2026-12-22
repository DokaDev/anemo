# anemo

Fans and temperatures of your Apple Silicon Mac, in the terminal.

![anemo on its three pages: both fans turning, one put on its curve and speeding up on a warm Mac while the other stays the Mac's, then the sensors and the curve](https://dokadev.github.io/anemo/demo/hero.gif)

These are simulated values from a demo build of anemo that is not shipped, marked DEMO on screen.

anemo reads the System Management Controller (SMC) directly: every fan's speed against its
own minimum and maximum, and every temperature sensor the Mac has, found at run time and
grouped into CPU performance cores, efficiency cores, GPU, SSD, battery and the rest. Two
time-series charts follow the fans and the hottest sensor of each group over the last 1, 5 or
10 minutes, and when the terminal has room, each fan is drawn turning, faster as it speeds up
(a pace of its own: a real fan turns far faster than a terminal can show).

It also holds a fan at a speed you pick, or has it follow a
temperature curve you draw, and hands it back to the system when you say so or when anemo
ends. That needs root, so it asks for your password as it starts (through `sudo`); `anemo --view`
only reads, and asks for nothing. A small root daemon can keep your curves running [with no anemo
open](#with-no-anemo-open-the-daemon).

## Requirements

- An Apple Silicon Mac (it is developed on an M3 Pro, `Mac15,7`). It does not build elsewhere.
- To build it, Rust 1.89 or newer (`rust-toolchain.toml` pins 1.93; rustup picks it up).
- A terminal with truecolor for the full palette; others get the nearest 256 colours.
- A [Nerd Font](https://www.nerdfonts.com) (v3) for the icons, or run with `--no-icons`.

## Install

```sh
brew install dokadev/tap/anemo
```

Or build it (below), or unpack the archive of a [release](https://github.com/DokaDev/anemo/releases).

## The pages

**Overview** (`1`): every fan's speed against its own range, the hottest sensor and the average of
each group, and a chart of each over time.

![The overview: two fans turning, their speeds and the temperatures with a chart of each](https://dokadev.github.io/anemo/demo/overview.png)

**Sensors** (`2`): every temperature sensor the Mac has, group by group.

![The sensors page: every temperature sensor, grouped](https://dokadev.github.io/anemo/demo/sensors.png)

**Curve** (`3`): the curve a fan follows, to edit point by point or start from a preset.

![The curve page: a fan's curve over temperature, with the fan following it](https://dokadev.github.io/anemo/demo/curve.png)

**Small panes.** Below 78 columns or 14 rows, as in a tmux pane beside other work, it shows what fits: the fans
first, and always what is wrong with one, or that no CPU temperature reads. Below 78 columns two fans are drawn
turning from 18 columns and 5 rows, each with its speed below and, where that fits, how it runs. The temperatures
take the room left, and a hint of the keys what they leave (`view only` with `--view`). Smaller, each fan has a
line, down to one line for all. Wide and low, as below, the fans stand beside a graph: drawn where there is room,
else a line each. The keys that set a fan work only while `▸` shows which (`All▸`: every fan).

![The overview in a pane 200 columns wide and 6 rows high: both fans, a graph of the temperatures and their figures side by side](https://dokadev.github.io/anemo/demo/small.png)

## Run

```sh
anemo                    # asks for your password, to control the fans
anemo --view             # only read, no password
anemo --interval 0.5     # read every half second
anemo --no-icons         # for a font without Nerd Font icons
```

From a checkout, `cargo build --release -p anemo-tui` makes it as `./target/release/anemo`.

Started as you, anemo runs itself again through `/usr/bin/sudo`, which asks for the password (or
does not, as your sudo is set up); anemo never sees it. Without the right one it does not open.
`sudo anemo` does the same. A Mac without fans is not asked, and only read. As it starts, a fan
whose curve was being followed when you last left it is followed again.

Each fan runs one of three ways, shown under its bar with the one it runs in lit:

- **Mac**: the Mac runs it, as without anemo (automatic, or held by the system: on battery the
  fans may stop).
- **Fixed**: anemo holds it at a speed you set: drag its bar, or `+` `-`.
- **Curve**: anemo has it follow the curve you draw on the curve page, and does so again as it
  starts.

While the firmware holds the fans itself, as on an M3 Pro when it is cool and they rest, the Mac must
let go of all of them for anemo to hold one. Then the other fans go along with the one you set to
Fixed or Curve: each follows its own curve, Balanced if you drew none, and says `Curve · with fan 0`.
On a warm M3 Pro, whose fans macOS has running, one can be held alone and the other stays the Mac's,
until it cools and macOS wants them at rest: then anemo takes the fan again, which takes some ten
seconds, and the other goes along from there on. They go back to the Mac when the one you set does;
until then, setting one of them to Mac changes nothing. None of this is saved: set such a fan to Fixed
or Curve to have it so for itself.

Click a word with the mouse (pressed and let go on it), or press space to go round them
(not with `--view`). A fan another app holds, or
another anemo, says `held elsewhere` instead. The line below the fans, All, does the same for every fan at once.

| Key | |
|---|---|
| `Tab`, `1`, `2`, `3` | overview, sensors, curve |
| `w` | chart window: 1, 5 or 10 minutes |
| `j` `k` | overview: pick a fan, or All below them; sensors: scroll (`g` `G` ends) |
| `space` | overview: Mac, Fixed or Curve, in turn |
| `+` `-`, `PgUp` `PgDn` | Fixed, 100 or 500 rpm faster or slower |
| `x` | Fixed at its maximum |
| `a`, `A` | Mac for it (unless it goes along with another, see above), or for every fan |
| `m` | mouse on or off (on at start; off, the terminal selects text) |
| mouse | overview: drag a fan's bar to hold it where the pointer is (a press alone does nothing); All's bar moves them together. The wheel scrolls as the arrow keys do, except on the curve page |
| `c` | the selected fan's curve |
| curve: `h` `l`, `H` `L`, `j` `k` (`J` `K`) | pick a point, move it 1 °C, 5% (1%) |
| curve: `n` `d`, `p`, `[` `]` | add, delete a point; next preset; the other fan |
| curve: `Enter`, `a` | Curve; Mac |
| `?` | help |
| `q` | quit, handing every fan back |

## Fan control and its safety

The SMC enforces nothing, so anemo does:

- A target stays within the fan's own minimum and maximum, as the firmware reports them. The
  fans moved together (All) go at one speed within the range they share, so none goes past
  the slowest one's maximum.
- A fan is handed back by writing automatic whatever its mode reads (a read just after anemo's
  own write can still show the mode before it), and for 5 seconds after anemo makes sure it
  stays back: a fan that turns manual again at anemo's target is handed back again, one that
  another program takes at a target of its own is left to it.
- A fan whose mode reads manual when anemo did not set it is held elsewhere, most likely by
  another app, and is not taken. Quit other fan apps (Macs Fan Control, Stats' fan control) first.
- macOS needs a few seconds to have a fan again after it was handed back, and refuses it until
  then. A fan asked for meanwhile is waited for (`taking…`), for 10 seconds at most.
- When the hottest CPU or GPU sensor, averaged over a few seconds, reaches 95 °C, or one
  reading reaches 100 °C, or there is no temperature, every fan anemo holds goes to its
  maximum, and no lower target is taken until the average is below 90 °C. Cooling only goes up;
  held fans stay at max after that for you to lower, and followed curves ease back down. When
  none of the Mac's CPU sensors reads, anemo counts that as no temperature, even if the GPU's
  do. While there is no temperature, no fan is newly taken.
- Where the firmware holds the fans itself (see above), holding one means unlocking them all, and
  macOS then runs none: a fan nobody holds stays at its minimum. So anemo holds the others
  along with it, and hands them all back together. One it cannot get says `at its minimum`; it is
  tried again, later each time, and at once when it gets as hot as above. Another app's is left
  alone until that lets go of it.
- While anemo holds a fan, the guard looks every second, whatever `--interval` is.
- A held fan the system took back (after sleep) is taken again 5 seconds later, at most three
  times in two minutes; then the system keeps it. If that fails, it is asked for once more 30
  seconds after the Mac wakes for you.
- Every fan anemo holds goes back to the system when anemo ends: `q`, Ctrl-C, SIGTERM, SIGHUP,
  SIGQUIT, a closed terminal, a panic. anemo says when one did not come back, and a fan that
  will not go back stays on screen as `NOT BACK` while anemo keeps trying. Nothing can hand a
  fan back at `kill -9` itself: the next `anemo` does as it starts, or run
  `anemo --restore` (a restart does too), also with an `anemo --view` open. One that will not go back then is set to its
  maximum, and anemo keeps trying while it is open.
- One anemo at a time controls the fans: a second one only reads, says so, and can
  control them once the first ends, however it ends. The one in control locks
  `/var/run/anemo/control.lock`, and marks the fans as its own in `/var/run/anemo/owned` from
  before it takes one until a few seconds after all are back. Without that mark a fan in manual
  mode is another app's and left alone; with it the next anemo hands every fan back, also one
  another app holds. With `--view` nothing is locked or written.

## Curves

A curve is two to eight points, each a temperature and a place in the fan's range (0% its
minimum, 100% its maximum), joined by straight lines; a hotter Mac never gets a slower fan.
It reads the hottest CPU or GPU sensor averaged over about five seconds: on Apple Silicon that
maximum jumps by degrees from second to second, and on an M3 Pro it sits around 80-95 °C
under everyday load. A followed fan speeds up with it and slows down by at most 50 rpm a
second; changes under 25 rpm are not written. The guard comes first. Presets: Quiet (minimum
until 80 °C), Balanced (65-102 °C), Cool (50-95 °C).

Curves live in `~/.config/anemo/curves.toml`, with whether each is followed as anemo starts
(`follow = true`, set by `Enter` on the curve page and cleared by `a` or by setting the fan by
hand). That file is yours even though anemo runs as root: it runs itself as that user to read and
write it, never as root. A file that cannot be read is left as it is and not saved over.

"Back to the system" means anemo writes the fan's mode to automatic and steps aside: the SMC
firmware and macOS (`thermalmonitord`) drive it as they do with no fan app installed.

A value marked `~` on the sensors page has held exactly for 30 seconds: core and GPU sensors
park at a fixed value while their cluster idles, so such a sensor is left out of its group's
figures. The SSD and the battery move slowly and are never marked.

## With no anemo open: the daemon

anemo follows your curves while it is open. The daemon goes on with them when it is not, from the
start of the Mac on: launchd runs a copy of anemo, as root.

```sh
anemo daemon install     # install it, or put this version in place of the one installed
anemo daemon status      # whether it runs and what it does; needs no password
anemo daemon apply       # have it follow the curves in your file, all of them, as they are now
anemo daemon uninstall   # hand the fans back, and take all of it away
```

`install`, `apply` and `uninstall` ask for your password, through `sudo`.

- It follows the fans you have on **Curve**. A fan you set to Mac or Fixed is the Mac's after you
  quit, except that when the Mac must let go of all fans for one that follows, it goes along on its
  own curve. To pause the daemon, set every fan to Mac (`A`).
- While anemo is open the daemon steps aside, and it goes on when anemo ends. `anemo --view`
  leaves it at work, and shows the fans it has as `by the daemon`.
- It goes by its own file, `/Library/Application Support/anemo/curves.toml`, which anemo writes as
  you change curves. What you change in `anemo --view` or by hand in your own file reaches it with
  `anemo daemon apply`.
- The guard is the same, with one difference: with no temperature to read, the daemon hands the
  fans back to the Mac instead of taking them to their maximum, and follows again later.
- A watchdog hands the fans back if it hangs, and after too many starts that did not end well it
  leaves them to the Mac. It logs to `/var/log/anemo.log`.
- `anemo --restore` is refused while it runs: it hands back by itself what a killed anemo held. To
  have a fan it follows back, set it to Mac in anemo.
- `brew upgrade` replaces only the anemo you run. The daemon keeps its copy until you run
  `anemo daemon install` again, and anemo tells you so as it opens.
- anemo 0.3 only reads while the daemon follows. Quit any anemo older than 0.3 first: it knows
  nothing of the daemon, and can take a fan that the daemon does not hold.

To undo everything, in this order:

```sh
anemo daemon uninstall    # the daemon, its copy, its curves and its log
brew uninstall anemo
rm -r ~/.config/anemo     # your own curves
```

What stays is `/var/run/anemo/control.lock`, which anemo itself uses too and a restart clears.

If anemo is gone already, the daemon's copy takes itself away:
`sudo "/Library/Application Support/anemo/anemo" daemon uninstall`.

## What has been tried on a real Mac

anemo is developed against one Mac, a 16-inch M3 Pro MacBook Pro, on macOS 27.2 and 27.3. Seen
there: a resting fan taken and handed back; on a warm Mac a fan taken at once while the other
stayed the Mac's, and one held at a fixed speed for a long while without macOS taking it away; a
second anemo only reading; the next anemo handing back after `kill -9`; the daemon installed,
going on with a curve once anemo quit, and back by itself after a restart; and the daemon killed
with `kill -9`, started again by launchd, which handed the fans back and then followed the curve
again.

Sleep and wake were seen with the daemon: as the Mac went to sleep, macOS took the fans back and
rested them, and the daemon noticed and asked for the held fan again, with the other along. macOS
has the fans during sleep. The daemon and an open anemo ask for a lost fan again about half a
minute after the Mac wakes for you, so the curve is usually back within a minute. That timing has
been tested with a simulated Mac only, and falling asleep while the fans are held on a cool Mac has
not been seen on a real one.

Uninstalling the daemon was seen too, while it held both fans: they went back to macOS, and its
service and files were gone.

Not seen there: any other model; macOS resting its fans because the Mac cooled down while one is
held, which anemo answers in the same way. Those are tried against a simulated SMC only.

## Layout

- `crates/core`: the UI-free core: the SMC (`smc`; its IOKit calls in `smc::apple` and the calls
  `geteuid`, `getpeereid`, `kill` and `clock_gettime` in `system` are the only unsafe code), value
  types, sensor groups, the sampler and its staleness rule, histories, fan control (`control`). No
  terminal code and no UI text.
- `crates/tui`: the `anemo` binary on ratatui and its daemon; the device thread (`device`) owns
  the SMC.
- `spikes/smc-write`: a throwaway experiment that **writes to the SMC as root**: it takes one
  fan to a fixed speed for a few seconds and gives it back (`--restore` hands every fan back).
  It is not part of the workspace. Read its source before running it.

Modules use `foo.rs` with `foo/`, and unit tests live in `foo/tests.rs`.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The pictures above are made again from each release, from the demo build (feature `demo`: a simulated Mac, never
shipped) with [VHS](https://github.com/charmbracelet/vhs). With `vhs`, `ttyd`, `ffmpeg` and
JetBrainsMono Nerd Font installed, `bash docs/demo/render.sh <out-dir>` makes them again, and
fails when a screen no longer matches its tape.

## License

MIT or Apache-2.0, at your option.
