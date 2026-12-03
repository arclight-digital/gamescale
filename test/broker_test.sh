#!/usr/bin/env bash
#
# Broker tests: the host half of a sandboxed run, and the sandbox's half.
#
# The broker is where a sandboxed launcher's request becomes something done in
# your session, with nothing between them but a one-line protocol. So what it
# refuses is asserted as hard as what it does: every malformed or hostile
# request is answered "no" and moves nothing, and nothing a sandbox plants in
# the state directory redirects a write the broker makes.
#
# The broker is driven two ways. Over a FIFO, so a test decides when the "game"
# ends; and over a real unix socket, through a small activator that does what
# systemd's Accept=yes does (one broker per connection, the connection on stdin
# and stdout), so the sandbox's client runs end to end. The session commands
# are the shared stubs. flatpak-spawn is a stub too, and is asserted never to
# run: reaching the host without it is the point.
#
#   ./test/broker_test.sh

set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="${GAMESCALE_BIN:-$ROOT/target/debug/gamescale}"
WORK=$(mktemp -d); export WORK
cleanup() { pkill -9 -f "$WORK" 2>/dev/null; rm -rf "$WORK"; }
trap cleanup EXIT

STUBS="$WORK/bin"; FAKEHOME="$WORK/home"
GSDIR="$FAKEHOME/.local/state/gamescale"
STATE="$GSDIR/state"; RUNF="$GSDIR/run"; LOCK="$GSDIR/lock"
SOCK="$GSDIR/broker.sock"
LOG="$WORK/python3.log"; GS_LOG="$WORK/gsettings.log"
RUN_LOG="$WORK/systemd-run.log"; BROKER_ERR="$WORK/broker.err"
# The sandbox's own logs. Anything session-shaped that ran sandbox-side would
# land here instead of the broker's, and answer for a session it never touched.
SPAWN_LOG="$WORK/spawn.log"; SB_PY_LOG="$WORK/sandbox-python3.log"
SB_GS_LOG="$WORK/sandbox-gsettings.log"
FAKE_INFO="$WORK/flatpak-info"; : > "$FAKE_INFO"
mkdir -p "$GSDIR"

# shellcheck source=test/stubs.sh
. "$(cd "$(dirname "$0")" && pwd)/stubs.sh"
make_stubs "$STUBS"

FIXTURE=$(printf 'eDP-1\t1.3333333730697632\tyes\t0\t0\tnormal')
VERSION=$("$SCRIPT" --version | cut -d" " -f2)

PASS=0; FAIL=0
ok()  { printf '  \033[32mok\033[0m   %s\n' "$1"; PASS=$((PASS + 1)); }
bad() { printf '  \033[31mFAIL\033[0m %s\n' "$1"; FAIL=$((FAIL + 1)); }

for cmd in flock setsid mkfifo pkill; do
    command -v "$cmd" >/dev/null 2>&1 || { echo "  skip: no $cmd"; exit 0; }
done
REAL_PY=""
for p in /usr/bin/python3 /bin/python3 /usr/local/bin/python3; do
    [[ -x "$p" ]] && { REAL_PY="$p"; break; }
done
[[ -n "$REAL_PY" ]] || { echo "  skip: no python3"; exit 0; }

reset() {
    : > "$LOG"; : > "$GS_LOG"; : > "$RUN_LOG"; : > "$BROKER_ERR"
    : > "$SPAWN_LOG"; : > "$SB_PY_LOG"; : > "$SB_GS_LOG"
    rm -f "$STATE" "$RUNF" "$WORK/marker" "$WORK/game.pid"
}

# Polls instead of sleeping, so a slow runner waits longer rather than failing.
await() {  # await SECONDS COMMAND...  — true once COMMAND succeeds
    local i n=$(( $1 * 10 )); shift
    for ((i = 0; i < n; i++)); do
        "$@" && return 0
        sleep 0.1
    done
    return 1
}
has()     { grep -q -- "$2" "$1" 2>/dev/null; }
absent()  { [[ ! -e "$1" ]]; }
present() { [[ -e "$1" ]]; }
dead()    { ! kill -0 "$1" 2>/dev/null; }

# The broker as systemd starts it: on the host, the session stubbed. The
# watchdog is the real script under the systemd-run stub.
# FIX and PY_FAIL_RC vary it per case; env takes the last of a name it is given.
BROKER_ENV=(DETECT_FIXTURE="$FIXTURE" PY_LOG="$LOG" GS_LOG="$GS_LOG"
            SYSTEMD_RUN_LOG="$RUN_LOG" HOME="$FAKEHOME" PATH="$STUBS:/usr/bin:/bin")
BROKER_CMD=(env "${BROKER_ENV[@]}" "$SCRIPT" --broker)
broker_argv() {
    BARGV=(env "${BROKER_ENV[@]}" ${FIX:+DETECT_FIXTURE="$FIX"}
           ${PY_FAIL_RC:+PY_FAIL_RC="$PY_FAIL_RC"} "$SCRIPT" --broker)
}
broker() { broker_argv; "${BARGV[@]}" 2>>"$BROKER_ERR"; }

# One request on a pipe: the answer, and EOF straight after it.
ask() { printf '%s\n' "$1" | broker; }

# A broker on a FIFO held open here, so the test says when the game is over.
# Started directly rather than through broker(), so $! is the broker itself
# (env execs it) and a signal sent to BPID reaches it.
open_broker() {
    rm -f "$WORK/in"; mkfifo "$WORK/in"; : > "$WORK/out"
    broker_argv
    "${BARGV[@]}" < "$WORK/in" > "$WORK/out" 2>>"$BROKER_ERR" &
    BPID=$!
    exec 5>"$WORK/in"
}
tell() { printf '%s\n' "$1" >&5; }

echo "broker"
echo

# --- the protocol -------------------------------------------------------------
reset
out=$(ask "gamescale/1 ping")
if [[ "$out" == "pong $VERSION" ]]; then
    ok "ping answers with the version"
else
    bad "ping answered: $out"
fi

# Each of these must be refused, and refused before anything happens.
hostile=(
    ""
    "hello"
    "gamescale/2 ping"
    "gamescale/1 ping now"
    "gamescale/1 restore"
    "gamescale/1 start"
    "gamescale/1 start scale=0"
    "gamescale/1 start scale=0.0"
    "gamescale/1 start scale=4.5"
    "gamescale/1 start scale=-1"
    "gamescale/1 start scale=1e3"
    "gamescale/1 start scale=.5"
    "gamescale/1 start scale=1;id"
    "gamescale/1 start scale=\$(id)"
    "gamescale/1 start scale=\`id\`"
    "gamescale/1 start scale=1 scale=1"
    "gamescale/1 start scale=1 font=2"
    "gamescale/1 start scale=1 font"
    "gamescale/1 start scale=1 keep=yes"
    "gamescale/1 start scale=1 app=abc"
    "gamescale/1 start scale=1 app=1234567890123"
    "gamescale/1 start scale=1 exec=/bin/sh"
    "gamescale/1 start scale=1 =1"
    "gamescale/1 start scale=1 $(printf 'x%.0s' {1..300})"
)
refused=0; leaked=0
for req in "${hostile[@]}"; do
    out=$(ask "$req")
    if [[ "$out" == "no "* && "$out" != *$'\n'* ]]; then
        refused=$((refused + 1))
    else
        bad "accepted: '${req:0:60}' -> $out"
    fi
done
grep -qE 'apply|watch|verify' "$LOG" && leaked=1
grep -q '^set ' "$GS_LOG" && leaked=1
[[ -s "$RUN_LOG" || -e "$STATE" ]] && leaked=1
if [[ $refused == "${#hostile[@]}" ]]; then
    ok "all ${#hostile[@]} malformed or hostile requests are refused"
fi
if [[ $leaked == 0 ]]; then
    ok "a refused request moves nothing: no display, font, watchdog or state"
else
    bad "a refused request touched the session"
    printf '        python3: %s\n' "$(tr '\n' '|' < "$LOG")"
fi

# No newline, then EOF: not a request.
out=$(printf 'gamescale/1 ping' | broker)
if [[ "$out" == "no "* ]]; then
    ok "a request with no newline is refused"
else
    bad "an unterminated request got: $out"
fi

# --- a held run, over a FIFO ------------------------------------------------
reset
open_broker
tell "gamescale/1 start scale=1 app=620"
if await 10 has "$WORK/out" '^ok scaled$'; then
    ok "start answers ok scaled"
else
    bad "start did not answer"; cat "$WORK/out" "$BROKER_ERR" | sed 's/^/        /'
fi
if grep -q -- 'apply --pack eDP-1;1;yes' "$LOG" && [[ -f "$STATE" ]]; then
    ok "the broker applies 1x and records the original state"
else
    bad "nothing was applied"; printf '        %s\n' "$(tr '\n' '|' < "$LOG")"
fi
if grep -q 'set org.gnome.desktop.interface text-scaling-factor 1.33333' "$GS_LOG"; then
    ok "font compensation is the broker's"
else
    bad "font was not compensated"
fi
if grep -q -- '--watchdog' "$RUN_LOG"; then
    ok "the broker starts the watchdog"
else
    bad "no watchdog was started"
fi
if grep -q 'watch 1 ' "$LOG"; then
    ok "the broker starts the keeper"
else
    bad "no keeper was started"
fi
if grep -q 'for app 620' "$BROKER_ERR"; then
    ok "the appid reaches the journal"
else
    bad "the appid was not logged"
fi
if flock -n "$LOCK" -c true 2>/dev/null; then
    bad "the lock is free while the broker holds a run"
else
    ok "the broker holds the lock for the run"
fi
sleep 1
if [[ -f "$STATE" ]] && ! grep -q 'eDP-1;1.3333333730697632;yes' "$LOG"; then
    ok "nothing is restored while the connection is open"
else
    bad "restored while the game was still running"
fi
tell "stop"
if await 10 has "$WORK/out" '^restored$'; then
    ok "stop restores and says so"
else
    bad "stop got no restored"; sed 's/^/        /' "$WORK/out"
fi
if grep -q 'eDP-1;1.3333333730697632;yes' "$LOG" && [[ ! -f "$STATE" ]]; then
    ok "the display is back and the state cleared"
else
    bad "stop did not restore"
fi
if [[ "$(cat "$WORK/out")" == $'ok scaled\nrestored' ]]; then
    ok "nothing but the replies reaches the connection"
else
    bad "the connection carried more than replies:"; sed 's/^/        /' "$WORK/out"
fi
exec 5>&-
if await 5 dead "$BPID"; then
    ok "the broker exits after stop"
else
    bad "the broker lingered"
fi

# EOF with no stop: the sandbox went away however it went.
reset
open_broker
tell "gamescale/1 start scale=1"
await 10 has "$WORK/out" '^ok scaled$'
exec 5>&-
if await 10 absent "$STATE" && grep -q 'eDP-1;1.3333333730697632;yes' "$LOG"; then
    ok "EOF restores without a stop"
else
    bad "EOF did not restore"
fi

# TERM, which is what the session ending does to it.
reset
open_broker
tell "gamescale/1 start scale=1"
await 10 has "$WORK/out" '^ok scaled$'
kill -TERM "$BPID"
if await 10 dead "$BPID" && [[ ! -f "$STATE" ]]; then
    ok "TERM restores and ends the broker"
else
    bad "TERM did not restore, or the broker kept waiting"
fi
exec 5>&-

# The switches the sandbox's flags turn into.
reset
open_broker
tell "gamescale/1 start scale=1 font=0 keep=0 watch=0"
await 10 has "$WORK/out" '^ok scaled$'
tell "stop"; await 10 has "$WORK/out" '^restored$'; exec 5>&-
# The restore sets the original back either way; compensation is the 1.33.
if grep -q 'text-scaling-factor 1.33' "$GS_LOG"; then
    bad "font=0 still compensated"
else
    ok "font=0 leaves the font alone"
fi
if grep -q 'watch ' "$LOG"; then
    bad "keep=0 still started the keeper"
else
    ok "keep=0 starts no keeper"
fi
if [[ -s "$RUN_LOG" ]]; then
    bad "watch=0 still started the watchdog"
else
    ok "watch=0 starts no watchdog"
fi

# --- what the broker answers instead of launching ------------------------------
reset
out=$(FIX=$(printf 'eDP-1\t1.0\tyes\t0\t0\tnormal') ask "gamescale/1 start scale=1")
if [[ "$out" == "ok unchanged" && ! -f "$STATE" ]]; then
    ok "already at the scale: ok unchanged, no state"
else
    bad "already at the scale got: $out"
fi
reset
out=$(PY_FAIL_RC=2 ask "gamescale/1 start scale=1")
if [[ "$out" == "no mutter rejected"* && ! -f "$STATE" ]]; then
    ok "a layout mutter refuses is answered no, and the state cleared"
else
    bad "a refused layout got: $out"
fi
reset
flock -x "$LOCK" -c 'sleep 8' &
holder=$!
await 5 bash -c "! flock -n '$LOCK' -c true"
out=$(ask "gamescale/1 start scale=1")
kill "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
if [[ "$out" == "no another gamescale holds"* ]]; then
    ok "a second game while one is scaled is answered no"
else
    bad "a held lock got: $out"
fi

# --- what a sandbox can plant in the state directory ---------------------------
# The sandbox can write this directory; the broker writes in it as you.
reset
printf 'precious\n' > "$WORK/victim"
ln -s "$WORK/victim" "$RUNF"
rm -f "$LOCK"; ln -s "$WORK/created-through-lock" "$LOCK"
ln -s "$WORK/victim" "$STATE.new"
open_broker
tell "gamescale/1 start scale=1"
await 10 has "$WORK/out" '^ok scaled$'
tell "stop"; await 10 has "$WORK/out" '^restored$'; exec 5>&-
if [[ "$(cat "$WORK/victim")" == "precious" ]]; then
    ok "a symlink planted as the run or state file redirects no write"
else
    bad "a planted symlink was written through"; sed 's/^/        /' "$WORK/victim"
fi
if [[ ! -e "$WORK/created-through-lock" && -f "$LOCK" && ! -L "$LOCK" ]]; then
    ok "a symlink planted as the lock creates nothing, and is replaced"
else
    bad "the lock symlink was followed"
fi
rm -f "$STATE.new"

reset
mkfifo "$STATE"
ask "gamescale/1 start scale=1" > /dev/null &
asker=$!
hung=0
await 15 dead "$asker" || { hung=1; pkill -9 -P "$asker"; kill -9 "$asker"; }
rm -f "$STATE"
if [[ $hung == 0 ]]; then
    ok "a FIFO planted as the state file does not hang the broker"
else
    bad "a planted FIFO hung the broker"
fi

# --- the sandbox's side, over a real socket ------------------------------------
# What systemd's Accept=yes does: one broker per connection, the connection as
# its stdin and stdout, signals as systemd leaves them (python ignores SIGPIPE,
# and an ignored signal survives exec).
cat > "$WORK/activator.py" <<'PY'
import os, signal, socket, sys
path, log, cmd = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    os.unlink(path)
except FileNotFoundError:
    pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(path)
srv.listen(8)
signal.signal(signal.SIGCHLD, signal.SIG_IGN)
while True:
    conn, _ = srv.accept()
    if os.fork() == 0:
        for s in (signal.SIGCHLD, signal.SIGPIPE):
            signal.signal(s, signal.SIG_DFL)
        srv.close()
        os.dup2(conn.fileno(), 0)
        os.dup2(conn.fileno(), 1)
        err = os.open(log, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        os.dup2(err, 2)
        os.execvp(cmd[0], cmd)
    conn.close()
PY
start_activator() {
    "$REAL_PY" -I "$WORK/activator.py" "$SOCK" "$BROKER_ERR" "${BROKER_CMD[@]}" &
    APID=$!
    await 5 test -S "$SOCK"
}
stop_activator() { kill "$APID" 2>/dev/null; wait "$APID" 2>/dev/null; rm -f "$SOCK"; }

# The sandbox: a fake /.flatpak-info, the socket where the launcher's grant puts
# it, and a flatpak-spawn that would log if anything reached for it.
sandboxed() {  # sandboxed ARGS...  ->  OUT, RC
    OUT=$(env GAMESCALE_FLATPAK_INFO="$FAKE_INFO" HOME="$FAKEHOME" \
        SPAWN_LOG="$SPAWN_LOG" PY_LOG="$SB_PY_LOG" GS_LOG="$SB_GS_LOG" \
        PATH="$STUBS:$(dirname "$SCRIPT"):/app/bin:/app/utils/bin:/usr/bin:/bin" \
        "$@" 2>&1)
    RC=$?
}

start_activator
reset
# shellcheck disable=SC2016  # expands in the game's shell
sandboxed "$SCRIPT" -e FOO=bar -- sh -c \
    '[ -f "$0" ] && echo "scaled FOO=$FOO" > "$1"; exit 7' "$STATE" "$WORK/marker"
if [[ "$(cat "$WORK/marker" 2>/dev/null)" == "scaled FOO=bar" ]]; then
    ok "the game runs scaled, with the sandbox's exports"
else
    bad "the game did not run scaled"; printf '%s\n' "$OUT" | sed 's/^/        /'
fi
if [[ ! -f "$STATE" ]] && grep -q 'eDP-1;1.3333333730697632;yes' "$LOG"; then
    ok "the display is back before the launcher sees the game end"
else
    bad "the game ended before the restore"
fi
if [[ $RC == 7 ]]; then
    ok "the game's exit status comes back"
else
    bad "exit status $RC, not 7"
fi
if [[ ! -s "$SPAWN_LOG" ]]; then
    ok "flatpak-spawn is never used"
else
    bad "flatpak-spawn was used:"; sed 's/^/        /' "$SPAWN_LOG"
fi
if [[ ! -s "$SB_PY_LOG" && ! -s "$SB_GS_LOG" ]]; then
    ok "nothing session-shaped runs in the sandbox"
else
    bad "the sandbox ran:"; cat "$SB_PY_LOG" "$SB_GS_LOG" | sed 's/^/        /'
fi
if [[ -f "$GSDIR/lastrun-cmdline" ]]; then
    ok "the sandbox writes its own last-run record"
else
    bad "no last-run record"
fi

reset
# shellcheck disable=SC2016
sandboxed "$SCRIPT" -- sh -c 'kill -TERM $$'
if [[ $RC == 143 ]]; then
    ok "a game killed by a signal is reported as one"
else
    bad "a signalled game came back as $RC"
fi

reset
sandboxed env SteamAppId=730 "$SCRIPT" -f -- true
if grep -q 'for app 730' "$BROKER_ERR"; then
    ok "SteamAppId reaches the broker"
else
    bad "SteamAppId was not sent"
fi
if grep -q 'text-scaling-factor 1.33' "$GS_LOG"; then
    bad "-f still compensated the font"
else
    ok "-f reaches the broker as font=0"
fi

reset
sandboxed "$SCRIPT" -s 9 -- touch "$WORK/marker"
if [[ -f "$WORK/marker" && "$OUT" == *"bad scale"* && ! -s "$LOG" ]]; then
    ok "a scale the broker refuses launches unmodified, and says why"
else
    bad "a refused scale: $OUT"
fi

reset
sandboxed "$SCRIPT" -x -- touch "$WORK/marker"
if [[ -f "$WORK/marker" && ! -s "$BROKER_ERR" ]]; then
    ok "-x never reaches the broker"
else
    bad "-x connected to the broker"
fi

# The client killed outright: the game still holds the connection, so nothing
# is restored under it, and the game ending is what restores.
reset
# shellcheck disable=SC2016
env GAMESCALE_FLATPAK_INFO="$FAKE_INFO" HOME="$FAKEHOME" SPAWN_LOG="$SPAWN_LOG" \
    PY_LOG="$SB_PY_LOG" GS_LOG="$SB_GS_LOG" \
    PATH="$STUBS:$(dirname "$SCRIPT"):/usr/bin:/bin" \
    "$SCRIPT" -- sh -c 'echo $$ > "$0"; exec sleep 30' "$WORK/game.pid" \
    >/dev/null 2>&1 &
client=$!
disown "$client"
await 10 present "$WORK/game.pid"
await 10 present "$STATE"
kill -9 "$client"
sleep 2
if [[ -f "$STATE" ]]; then
    ok "killing the client while the game runs restores nothing"
else
    bad "the display was restored under a running game"
fi
kill "$(cat "$WORK/game.pid")" 2>/dev/null
if await 10 absent "$STATE"; then
    ok "the game ending after its client was killed restores"
else
    bad "nothing restored once the game was gone"
fi

# --- doctor and status, through the broker ---------------------------------------
reset
sandboxed "$SCRIPT" --doctor
if [[ $RC == 0 && "$OUT" == *"broker answers (gamescale $VERSION)"* ]]; then
    ok "doctor in the sandbox reaches the broker and passes"
else
    bad "doctor in the sandbox (rc $RC):"; printf '%s\n' "$OUT" | sed 's/^/        /'
fi
if [[ ! -s "$SPAWN_LOG" && ! -s "$SB_PY_LOG" ]]; then
    ok "doctor in the sandbox spawns nothing"
else
    bad "doctor in the sandbox reached for the host"
fi
sandboxed "$SCRIPT" --status
if [[ "$OUT" == *"host access:  broker (gamescale $VERSION)"* ]]; then
    ok "status names the broker"
else
    bad "status: $OUT"
fi
sandboxed "$SCRIPT" --restore
if [[ $RC == 1 && "$OUT" == *"runs on the host"* ]]; then
    ok "--restore in the sandbox points at the host"
else
    bad "--restore: $OUT"
fi

out=$(env HOME="$FAKEHOME" DETECT_FIXTURE="$FIXTURE" PY_LOG="$WORK/host-py.log" \
    GS_LOG="$WORK/host-gs.log" PATH="$STUBS:/usr/bin:/bin" \
    "$SCRIPT" --doctor 2>&1)
if [[ "$out" == *"broker listening for Flatpak launchers"* ]]; then
    ok "doctor on the host sees the broker"
else
    bad "host doctor: $out"
fi
stop_activator

# A socket file nobody listens on: the game still starts.
reset
"$REAL_PY" -I -c 'import socket,sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$SOCK"
sandboxed "$SCRIPT" -- touch "$WORK/marker"
if [[ -f "$WORK/marker" && "$OUT" == *"cannot reach the gamescale broker"* ]]; then
    ok "a dead broker launches the game unmodified, and says why"
else
    bad "a dead broker: $OUT"
fi
rm -f "$SOCK"

# --- mixed versions -------------------------------------------------------------
# A launcher keeps the copy it started with until it restarts, and an OS image's
# broker and a home copy on the sandbox PATH can differ for a while. The last
# bash release and this one speak the same protocol, so each must work with the
# other, both ways round.
OLD="$WORK/gamescale-2.1.sh"
if git -C "$ROOT" show v2.1.0:gamescale.sh > "$OLD" 2>/dev/null; then
    # shellcheck disable=SC2016  # expands in the game's shell
    game='[ -f "$0" ] && touch "$1"; exit "$2"'
    mixed_ok() {  # mixed_ok RC
        [[ -f "$WORK/marker" && $RC == "$1" && ! -f "$STATE" ]] \
            && grep -q 'eDP-1;1.3333333730697632;yes' "$LOG"
    }

    start_activator
    reset
    sandboxed bash "$OLD" -- sh -c "$game" "$STATE" "$WORK/marker" 5
    if mixed_ok 5; then
        ok "the 2.1 client runs a game scaled through this broker, and it restores"
    else
        bad "2.1 client, this broker (rc $RC)"; printf '%s\n' "$OUT" | sed 's/^/        /'
    fi
    stop_activator

    SAVED_CMD=("${BROKER_CMD[@]}")
    BROKER_CMD=(env "${BROKER_ENV[@]}" bash "$OLD" --broker)
    start_activator
    reset
    sandboxed "$SCRIPT" -- sh -c "$game" "$STATE" "$WORK/marker" 6
    if mixed_ok 6; then
        ok "this client runs a game scaled through the 2.1 broker, and it restores"
    else
        bad "this client, 2.1 broker (rc $RC)"; printf '%s\n' "$OUT" | sed 's/^/        /'
    fi
    sandboxed "$SCRIPT" --status
    if [[ "$OUT" == *"host access:  broker (gamescale 2.1.0)"* ]]; then
        ok "status names the older broker's version"
    else
        bad "status against the 2.1 broker: $OUT"
    fi
    stop_activator
    BROKER_CMD=("${SAVED_CMD[@]}")
else
    echo "  skip mixed versions (no v2.1.0 tag in this checkout)"
fi

# --- the units ----------------------------------------------------------------
# --install-unit writes them for a home copy; the release ships the same text
# for /usr/bin. They must not drift apart.
UNITHOME="$WORK/unithome"; CTL_LOG="$WORK/systemctl.log"
mkdir -p "$WORK/ctl"
# shellcheck disable=SC2016  # expands in the stub
printf '#!/bin/sh\necho "$*" >> "$CTL_LOG"\n' > "$WORK/ctl/systemctl"
chmod +x "$WORK/ctl/systemctl"
env HOME="$UNITHOME" CTL_LOG="$CTL_LOG" PATH="$WORK/ctl:/usr/bin:/bin" \
    "$SCRIPT" --install-unit >/dev/null 2>&1
drift=0
for unit in gamescale-broker.socket gamescale-broker@.service; do
    sed "s|^ExecStart=$SCRIPT --broker\$|ExecStart=/usr/bin/gamescale --broker|" \
        "$UNITHOME/.config/systemd/user/$unit" 2>/dev/null \
        | diff -u "$ROOT/systemd/$unit" - >/dev/null || { drift=1; bad "$unit drifted from systemd/$unit"; }
done
[[ $drift == 0 ]] && ok "--install-unit writes what systemd/ ships"
if grep -qx -- '--user enable --now gamescale-broker.socket' "$CTL_LOG"; then
    ok "--install-unit starts the socket now, not at next login"
else
    bad "the socket was not enabled --now"
fi

echo
echo "  $PASS passed, $FAIL failed"
[[ $FAIL -eq 0 ]]
