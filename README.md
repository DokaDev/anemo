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

It also holds a fan at a speed you pick, or has it follow a temperature curve you draw, and hands
it back to the system when you say so. A small root daemon does that: you install it once, with your
password, and from then on every anemo you open is a remote control for it, without one. What you set
stays with no anemo open, and after a restart, until you set something else.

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

```sh
anemo daemon install     # once, with your password: now you can control the fans
anemo                    # from here on, no password
```

anemo opens without the daemon too, and then only reads. Press a key that sets a fan, and it offers to
install it. A Mac without fans is only read.

**From 0.4:** run `anemo daemon install` once more after `brew upgrade`. A fan that followed a curve goes
on with the same one, the others are the Mac's, and the old file stays in case you go back. Until then the
old daemon works as before, and so does anemo with it, password included.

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
turning from 18 columns and 5 rows, each with its speed below and, where that fits, how it runs; that one is
Fixed always shows, as `F` where there is no room for more, and in the narrowest panes by its colour alone. The
temperatures take the room left, and a hint of the keys what they leave (`view only` with `--view`). Smaller,
each fan has a line, down to one line for all. Wide and low, as below, the fans stand beside a graph: drawn
where there is room, else a line each. The keys that set a fan work only while `▸` shows which (`All▸`: every
fan).

![The overview in a pane 200 columns wide and 6 rows high: both fans, a graph of the temperatures and their figures side by side](https://dokadev.github.io/anemo/demo/small.png)

## Run

```sh
anemo                    # see the fans, and control them
anemo --view             # only look: it changes nothing, whatever you press
anemo --interval 0.5     # read every half second
anemo --no-icons         # for a font without Nerd Font icons
anemo --restore          # every fan back to the Mac
```

From a checkout, `cargo build --release -p anemo-tui` makes it as `./target/release/anemo`.

Open several if you like, 16 at most: what you change in one, the others show at once. Closing one changes
nothing.

![Two anemo windows, opened without a password: a fan set to its maximum in one shows so in the other, and still turns at it after both were closed](https://dokadev.github.io/anemo/demo/remote.gif)

Each fan runs one of three ways, shown under its bar with the one it runs in lit:

- **Mac**: the Mac runs it, as without anemo (automatic, or held by the system: on battery the
  fans may stop).
- **Fixed**: it is held at a speed you set: drag its bar, or `+` `-`. It gets no faster as the Mac gets
  warmer, until the guard below steps in at 95 °C.
- **Curve**: it follows the curve you draw on the curve page.

All three stay as you set them: with every window closed, after sleep and after a restart. A low Fixed speed
is easily forgotten, so anemo shows since when it is set, and says so as it opens. To undo it, set the fan
to Mac (`a`), or every fan (`A`, or `anemo --restore`).

While the firmware holds the fans itself, as on an M3 Pro when it is cool and they rest, the Mac must
let go of all of them for anemo to hold one. Then the other fans go along with the one you set to
Fixed or Curve: each follows its own curve, Balanced if you drew none, and says `Curve · with fan 0`.
On a warm M3 Pro, whose fans macOS has running, one can be held alone and the other stays the Mac's,
until it cools and macOS wants them at rest: then anemo takes the fan again, which takes some ten
seconds, and the other goes along from there on. They go back to the Mac when the one you set does;
until then, setting one of them to Mac changes nothing. None of this is saved: set such a fan to Fixed
or Curve to have it so for itself.

Click a word with the mouse (pressed and let go on it), or press space to go round them
(not with `--view`). A fan another app holds says `held elsewhere` instead. The line below the fans,
All, does the same for every fan at once.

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
| `q` | quit; the fans stay as they are set |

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
  reading reaches 100 °C, every fan anemo holds goes to its maximum until the average is below 90 °C.
  Then it eases back down to its speed or its curve. If that happens three times within half an hour, a
  Fixed fan stays at its maximum until the Mac was below 75 °C for five minutes.
- When there is no temperature, the fans go back to the Mac, and are taken again once there is one.
  None of the Mac's CPU sensors reading counts as that, even if the GPU's do.
- Where the firmware holds the fans itself (see above), holding one means unlocking them all, and
  macOS then runs none: a fan nobody holds stays at its minimum. So anemo holds the others
  along with it, and hands them all back together. One it cannot get says `at its minimum`; it is
  tried again, later each time, and at once when it gets as hot as above. Another app's is left
  alone until that lets go of it.
- While a fan is held, the guard looks every second, whatever `--interval` is, with or without a window.
- A held fan the system took back (after sleep) is taken again 5 seconds later, at most three
  times in two minutes. If that fails, it is asked for once more 30 seconds after the Mac wakes for
  you, and after that again, later each time.
- A window holds no fan, so nothing happens to them when it is closed, crashes or is killed. When the
  daemon ends, it hands every fan back first. Nothing can do that at `kill -9` itself: the fans stay at
  their last speed for some seconds, until launchd has started the next one, which hands them back and
  then holds them as they are set. If the daemon hangs, a watchdog hands them back, and after five bad
  starts within ten minutes it leaves them to the Mac. A restart of the Mac resets the fans too.
- `anemo --restore` has the daemon set every fan to Mac, and reads whether they are back. When the daemon
  does not do it, or there is none, it does so itself, with your password. It has to stop the daemon for that,
  which starts again with the Mac and holds the fans as they were set. So that it does not, take it away
  (`anemo daemon uninstall`), or start it (`anemo daemon install`) and run `anemo --restore` again. A fan that will not go back
  says `NOT BACK`, is set to its maximum, and is tried again.

## Who may control the fans

The user who installed the daemon, and root. Everyone else on the Mac can open anemo and look. To change who
that is, run `anemo daemon install` as the other user.

No password also means that any program you run can do what you can in anemo. At worst it holds your fans at
their minimum, and the Mac is hot and slow, or at their maximum, and it is loud, and that stays after a
restart. It cannot go below a fan's minimum, change the guard at 95 °C, have the daemon run a command or
open a file, or replace or remove it. Nor can it switch the fans on and off without end: after six
takes in ten minutes a fan that is set waits with the Mac for ten. You see what is set in every window and in
`anemo daemon status`.

## Curves

A curve is two to eight points, each a temperature and a place in the fan's range (0% its
minimum, 100% its maximum), joined by straight lines; a hotter Mac never gets a slower fan.
It reads the hottest CPU or GPU sensor averaged over about five seconds: on Apple Silicon that
maximum jumps by degrees from second to second, and on an M3 Pro it sits around 80-95 °C
under everyday load. A followed fan speeds up with it and slows down by at most 50 rpm a
second; changes under 25 rpm are not written. The guard comes first. Presets: Quiet (minimum
until 80 °C), Balanced (65-102 °C), Cool (50-95 °C).

The daemon keeps the curves with everything else you set. `~/.config/anemo/curves.toml` is your own copy:
the first install takes the curves from it, and `anemo daemon apply` does so again. With a daemon, anemo
does not write to it.

"Back to the system" means anemo writes the fan's mode to automatic and steps aside: the SMC
firmware and macOS (`thermalmonitord`) drive it as they do with no fan app installed.

A value marked `~` on the sensors page has held exactly for 30 seconds: core and GPU sensors
park at a fixed value while their cluster idles, so such a sensor is left out of its group's
figures. The SSD and the battery move slowly and are never marked.

## The daemon

launchd runs it from the start of the Mac on: a copy of anemo, as root.

```sh
anemo daemon install     # install it, or put this version in place of the one installed
anemo daemon status      # whether it runs, what it does, and how each fan is set
anemo daemon apply       # have it follow the curves in your own file, as they are now
anemo daemon uninstall   # hand the fans back, and take all of it away
```

`install` and `uninstall` ask for your password, through `sudo`; anemo never sees it.

- It keeps what you set in `/Library/Application Support/anemo/settings.toml`, and logs to
  `/var/log/anemo.log`. To pause it, set every fan to Mac (`A`).
- `brew upgrade` replaces only the anemo you run. The daemon keeps its copy until you run
  `anemo daemon install` again, and anemo tells you so as it opens.
- Without a daemon, `sudo anemo` still holds the fans itself for as long as it is open, and hands them back
  as it ends. That goes away in 0.8.0: from then on controlling the fans needs the daemon. In this mode a
  fan that got too hot stays at its maximum until you lower it, one without a temperature goes there too, and
  after a `kill -9` the next `sudo anemo`, or `anemo --restore`, hands the fans back.
- An anemo from 0.3 or 0.4 that you start with `sudo` has the daemon step aside until it ends; curves you
  change there are not kept. Quit any older one first: it knows nothing of the daemon.

To undo everything, in this order:

```sh
anemo daemon uninstall    # the daemon, its copy, what you set and its log
brew uninstall anemo
rm -r ~/.config/anemo     # your own curves
```

What stays are two lock files in `/var/run/anemo`, which a restart clears.

If anemo is gone already, the daemon's copy takes itself away:
`sudo "/Library/Application Support/anemo/anemo" daemon uninstall`.

## What has been tried on a real Mac

anemo is developed against one Mac, a 16-inch M3 Pro MacBook Pro, on macOS 27.2 and 27.3.

**With 0.5.0**, seen there: the daemon installed from the screen, with the curves followed before; a wrong
password and Ctrl-C at its prompt; two windows that show each other's changes; Fixed held on with every window
closed; `--view` changing nothing, and another user of the Mac getting nothing from the daemon. The daemon killed
with `kill -9`: launchd had the next one there within a second, which handed the fans back and held them at their
speeds again some twenty seconds later. `anemo --restore` with a daemon that hung: a little over a minute, and both
fans were the Mac's. An install over a running daemon, with a window open. And the guard with nobody there, in
everyday use with both fans Fixed at their minimum: to the maximum and slowly back, and to stay there at the third
time within half an hour.

**Not tried with 0.5.0** on a real Mac: falling asleep while the fans are held on a cool Mac, a restart with a
Fixed speed to go on with, the update from a daemon of 0.4, a second person's account, and `anemo daemon uninstall`.
These have been run against a simulated Mac or in tests only.

**With 0.4 and before**, seen there: a resting fan taken and handed back; on a warm Mac a fan taken at once while
the other stayed the Mac's, and one held at a fixed speed for a long while without macOS taking it away; the daemon
going on with a curve by itself after a restart; and uninstalling it while it held both fans, which went back to
macOS. As the Mac went to sleep, macOS took the fans back and rested them, and the daemon asked for the held fan
again, with the other along. It asks about half a minute after the Mac wakes for you, so a fan is usually held again
within a minute; that timing has been tested with a simulated Mac only.

Never seen: any other model, and macOS resting its fans because the Mac cooled down while one is held, which anemo
answers in the same way.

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

The demo build (feature `demo`, never shipped) runs on a simulated Mac, and needs no root. A folder is the Mac:

```sh
cargo build -p anemo-tui --features demo --target-dir target/demo
export ANEMO_DEMO_DIR=/tmp/anemo-mac     # in every terminal
target/demo/debug/anemo daemon run       # its daemon, until Ctrl-C
target/demo/debug/anemo                  # a window on it, in as many other terminals as you like
```

The pictures above are made again from each release, from that build, with [VHS](https://github.com/charmbracelet/vhs). With `vhs`, `ttyd`, `ffmpeg`, `tmux` and
JetBrainsMono Nerd Font installed, `bash docs/demo/render.sh <out-dir>` makes them again, and
fails when a screen no longer matches its tape.

## License

MIT or Apache-2.0, at your option.
