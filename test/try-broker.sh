#!/usr/bin/env bash
#
# Try the broker from this checkout on a machine whose OS image ships an older
# gamescale, without installing anything else. Build it static first, so the
# copy runs inside the launchers' runtimes too:
#
#   RUSTFLAGS='-C target-feature=+crt-static' \
#       cargo build --release --target x86_64-unknown-linux-gnu
#
#   ./test/try-broker.sh on     broker units in ~/.config/systemd/user, running
#                               this checkout's build; a copy of it the
#                               launchers can see
#   ./test/try-broker.sh off    remove all of that again
#
# Then, as the Steam launch option of a game:
#
#   ~/.local/state/gamescale/gamescale-dev %command%
#
# and confirm it went through the socket, not the flatpak-spawn fallback a
# launcher that still has --talk-name=org.freedesktop.Flatpak would quietly use
# (that runs a broker too, but no gamescale-broker@ unit):
#
#   journalctl --user -b -o cat | grep -A1 'Started gamescale-broker@'
#
# Deliberately not --install-unit: that also writes gamescale-reconcile.service
# into ~/.config, which shadows an OS image's own unit of that name. The broker
# runs the checkout's build, never the copy: the sandbox can write the state
# directory the copy sits in, so a host unit must not execute anything there.
#
# Turn it off before the OS image ships these units: copies in ~/.config
# outrank /usr/lib and would keep running this checkout.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/x86_64-unknown-linux-gnu/release/gamescale"
UNITS="$HOME/.config/systemd/user"
STATE="$HOME/.local/state/gamescale"
COPY="$STATE/gamescale-dev"

case "${1:-}" in
    on)
        [[ -x "$BIN" ]] || { echo "no static build at $BIN; see the top of this file" >&2; exit 1; }
        mkdir -p "$UNITS" "$STATE"
        cp "$ROOT/systemd/gamescale-broker.socket" "$UNITS/"
        sed "s|^ExecStart=.*|ExecStart=$BIN --broker|" \
            "$ROOT/systemd/gamescale-broker@.service" > "$UNITS/gamescale-broker@.service"
        install -m 0755 "$BIN" "$COPY"
        systemctl --user daemon-reload
        systemctl --user enable --now gamescale-broker.socket
        echo "broker on: $("$BIN" --version) at $STATE/broker.sock"
        echo "launch option:  $COPY %command%"
        ;;
    off)
        systemctl --user disable --now gamescale-broker.socket 2>/dev/null || true
        rm -f "$UNITS/gamescale-broker.socket" "$UNITS/gamescale-broker@.service" "$COPY"
        systemctl --user daemon-reload
        echo "broker off; put the launch options back"
        ;;
    *)
        sed -n '3,29p' "$0" | sed 's/^# \{0,1\}//'
        exit 2
        ;;
esac
