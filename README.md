# <img src="extension/icons/gamescale.svg" width="32" alt=""> gamescale

[![ci](https://github.com/arclight-digital/gamescale/actions/workflows/ci.yml/badge.svg)](https://github.com/arclight-digital/gamescale/actions/workflows/ci.yml)

Run a game at 1× monitor scale so XWayland hands it your panel's real mode
instead of an overscaled framebuffer — then put your desktop back when it
exits. GNOME/Mutter on Wayland; works with Flatpak Steam and other Flatpak
launchers.

> Built with [Claude](https://claude.ai). This changes your display
> configuration — read the source before you run it. CI runs clippy,
> shellcheck, the unit tests and seven shell suites on every push.

## Why

Under GNOME fractional scaling, XWayland gets an integer scale applied to your
*logical* resolution. On a 2560×1600 panel at 133%:

| | |
|---|---|
| Panel (physical) | 2560×1600 |
| Logical | 1920×1200 |
| XWayland factor `1` | reports **1920×1200** — blurry upscale |
| XWayland factor `2` | reports **3840×2400** — 2.25× render cost |

Neither is 2560×1600, and borderless-fullscreen-only games take whatever the
desktop reports. Scale 1.0 is the only configuration where XWayland is handed
the real mode, so gamescale sets it for the lifetime of one process,
compensates font and cursor size so the desktop stays usable, and reverts on
exit — surviving crashes and SIGKILL via a watchdog, a state file, and a login
reconcile unit, and holding the scale when mutter takes it back after a
suspend or a hotplug.

## Install

```sh
curl -fsSL https://github.com/arclight-digital/gamescale/releases/latest/download/install.sh | sh
```

Or from a checkout (a checkout also installs the top-bar indicator
extension):

```sh
RUSTFLAGS='-C target-feature=+crt-static' \
    cargo build --release --target x86_64-unknown-linux-gnu
./install.sh
```

It is built static so the same file runs on the host and inside every Flatpak
runtime, whatever glibc each ships; releases are that build, for x86_64. Installs to `~/.local/bin/gamescale`, grants the
launchers you name what they need, installs the login reconcile unit, runs
`--doctor`. Re-runnable; downloads are checksum-verified; `--uninstall`
removes everything.

If your OS image already ships gamescale, skip this: a home install overrides
the system copy and stops following its updates. `--doctor` says when that has
happened, and `install.sh --uninstall` goes back to the system copy.

Upgrading from 1.x: the extension's uuid changed to `gamescale@arclight.digital`,
which the shell treats as a different extension rather than a newer one.
Installing from a checkout removes the old one and puts the new one in its
place — log out and back in to pick it up. The piped installer ships no
extension at all, so it leaves the old one alone and tells you it is stale.

| | |
|---|---|
| `--platform NAME...` | launchers to grant: `steam` (default) `faugus` `lutris` `heroic` `bottles` `all`, or a Flatpak app id |
| `--dry-run` | print every action, take none |
| `--uninstall` | remove everything it installed |
| `GAMESCALE_REF` | pin a release tag |
| `GAMESCALE_BINDIR` | install location (default `~/.local/bin`) |
| `GAMESCALE_NO_FLATPAK` / `NO_UNIT` / `NO_EXTENSION` / `NO_VERIFY` | `1` to skip that part |

Inside a Flatpak, gamescale reaches your session through a small broker on
the host: `gamescale-broker.socket`, a user unit listening in
`~/.local/state/gamescale`, which the launcher is already granted. The sandbox
sends one fixed request (a scale and three switches, never a command) and
holds the connection while the game runs. The broker puts the desktop back
when the game exits, or the moment the connection drops, however the sandbox
went away. `gamescale --install-unit` sets it up, and the installer runs that
for you.

The launcher grant still includes `--talk-name=org.freedesktop.Flatpak`, the
older route, which lets the app run any command on the host and so
effectively ends that launcher's sandbox isolation. Through it, gamescale
starts the same broker with `flatpak-spawn --host` and speaks the same
protocol over its pipes. It uses the socket whenever it is there. Without
either one, games launch unmodified.

## Use

Steam launch options:

```
gamescale %command%
```

Anywhere else: `gamescale -- /path/to/game`.

Wrapper flags:

| | | |
|---|---|---|
| `-x` | `--no-scale` | env-only: export, exec, touch nothing else |
| `-f` | `--no-font` | skip font/cursor compensation |
| `-s FACTOR` | `--scale FACTOR` | scale while playing (default `1`) |

Environment shorthands (aliases of `-e`; combine as `-wn`):

| | | |
|---|---|---|
| `-w` | `--env-wayland` | `-e PROTON_ENABLE_WAYLAND=1` |
| `-n` | `--env-ntsync` | `-e PROTON_USE_NTSYNC=1` |
| `-m` | `--env-mangohud` | `-e MANGOHUD=1` |
| `-e KEY=VAL` | `--env KEY=VAL` | export into the game; repeatable |

These names rot as Proton evolves (on stock Valve Proton `-w` and `-n` are
currently inert); `--doctor` prints the expansion table with caveats, and `-e`
with the right name always works.

Modes:

| | |
|---|---|
| `--status [appid]` | monitors, scales, stale state; with appid, what that game gets |
| `--doctor` | dependency and permission check |
| `--restore` | put the display back from a stranded state file |
| `--set-game <appid> <entry>` | write a `games.conf` entry (`-` removes) |
| `--install-unit` | install the login reconcile service and the broker |
| `--help` | how it works, flags, per-game defaults |

Env: `GAMESCALE_SCALE`, `GAMESCALE_NO_FONT=1`, `GAMESCALE_NO_WATCH=1`,
`GAMESCALE_NO_KEEP=1`, `GAMESCALE_DEBUG=1`.

Per-game defaults in `~/.local/state/gamescale/games.conf`, so every title can
keep the same launch options string:

```
1817070 = wn                # flag letters
620     = w, MANGOHUD=1     # or literal KEY=VAL
```

Precedence: explicit flags > `games.conf` > inherited environment. Any
explicit flag disables the config lookup for that launch; every export is
echoed at launch with its origin.

## The indicator extension

Installed from a checkout: a top-bar icon while a run is active, a menu
listing what will be restored, "Restore now", and a red icon if the run died
without restoring. It keeps the px-sized shell chrome (dash, alt-tab,
notification and OSD icons) at its apparent size, and hides the accessibility
icon when gamescale's font compensation is the only reason it lit up.

## If your desktop is stuck at 1×

```sh
gamescale --restore
```

## Requirements

- GNOME on Wayland with fractional scaling on — tested on 50.3, expected to
  work on 48/49, `--doctor` will tell you
- `gsettings` for the font and cursor compensation (part of GNOME)
- `systemd-run` for the watchdog — optional; without it a game killed outright
  is restored at the next login instead
