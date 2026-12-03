#!/bin/sh
#
# gamescale installer.
#
#   curl -fsSL https://github.com/arclight-digital/gamescale/releases/latest/download/install.sh | sh
#
# or, from a checkout, after a static build (see README):
#
#   ./install.sh
#
# Installs gamescale, grants the launchers you name what they need to reach
# the host session, installs the login reconcile unit, the broker sandboxed
# launchers reach the session through, and the top-bar indicator extension,
# and runs --doctor. Everything it does is printed and individually
# reversible; nothing needs root.
#
#   --platform NAME...   which launchers to grant (default: steam)
#   --uninstall          remove everything it installed
#   --dry-run            print every action, take none
#
# Known platform names, and any flatpak app id works too:
#
#   steam     com.valvesoftware.Steam
#   faugus    io.github.Faugus.faugus-launcher
#   lutris    net.lutris.Lutris
#   heroic    com.heroicgameslauncher.hgl
#   bottles   com.usebottles.bottles
#   all       every one of the above that is installed
#
#   ./install.sh --platform steam faugus
#   curl -fsSL .../install.sh | sh -s -- --platform steam faugus
#
# Granting is deliberately explicit. Handing an app portal access to your host
# session is the most consequential thing this script does, so it is never done
# to an app you did not name.
#
# Downloads are checked against the SHA256SUMS published with the release, and
# refused if they don't match. Releases are built for x86_64; elsewhere, build
# from a checkout. Releases before 3.0.0 ship a script instead and are not
# installed by this installer.
#
# ENV
#   GAMESCALE_REF          tag to install               (default: latest release)
#   GAMESCALE_BINDIR       install location             (default: ~/.local/bin)
#   GAMESCALE_NO_FLATPAK   1 to skip launcher grants entirely
#   GAMESCALE_NO_UNIT      1 to skip the login reconcile unit and the broker
#   GAMESCALE_NO_EXTENSION 1 to skip the top-bar indicator extension
#   GAMESCALE_NO_VERIFY    1 to install without checking the checksum

set -eu

REPO="arclight-digital/gamescale"
STATE_DIR="$HOME/.local/state/gamescale"
EXT_DIRS="$HOME/.local/share/gnome-shell/extensions"
EXT_UUID="gamescale@arclight.digital"
EXT_DIR="$EXT_DIRS/$EXT_UUID"

# The uuid v1 shipped under; see the migration at the extension install below.
EXT_UUID_V1="gamescale@proto-cool.github.io"
EXT_DIR_V1="$EXT_DIRS/$EXT_UUID_V1"

# gnome-extensions enable/disable asks the RUNNING shell, which only knows
# extensions it scanned at login — a freshly installed one "does not exist"
# until then. The enabled-extensions list is the ground truth the shell reads
# when it does scan, so edit that directly as the fallback. The list is a
# GVariant string array; an extension uuid holds no quotes or commas, so
# splitting on them is exact.
ext_list_edit() {  # add|remove [UUID]
    command -v gsettings >/dev/null 2>&1 || return 1
    uuid="${2:-$EXT_UUID}"
    cur=$(gsettings get org.gnome.shell enabled-extensions 2>/dev/null) || cur=""
    old=$(printf '%s\n' "$cur" | sed 's/^@as //; s/^\[//; s/\]$//' | tr ',' '\n' \
          | sed "s/^ *'//; s/' *\$//" | grep -v '^$' || true)
    new=$(printf '%s\n' "$old" | grep -vxF -- "$uuid" | grep -v '^$' || true)
    [ "$1" = add ] && new=$(printf '%s\n%s\n' "$new" "$uuid" | grep -v '^$')
    [ "$new" = "$old" ] && return 0
    if [ -z "$new" ]; then
        list="@as []"
    else
        list="[$(printf '%s\n' "$new" | sed "s/.*/'&'/" | paste -sd, - | sed 's/,/, /g')]"
    fi
    gsettings set org.gnome.shell enabled-extensions "$list"
}

# Disable, de-list and delete one extension. Returns 1 if there was nothing
# there, so callers can tell a removal from a no-op without stat-ing twice.
ext_remove() {  # ext_remove UUID DIR
    [ -d "$2" ] || return 1
    if [ "$DRY" = 1 ]; then
        act gnome-extensions disable "$1"
    else
        gnome-extensions disable "$1" >/dev/null 2>&1 || true
        # Unconditional: disable fails on an extension the shell never
        # loaded, and the uuid must not linger in enabled-extensions.
        ext_list_edit remove "$1" || true
    fi
    act rm -rf "$2"
}

# name:app-id — the app id is what everything below actually uses.
KNOWN="steam:com.valvesoftware.Steam \
faugus:io.github.Faugus.faugus-launcher \
lutris:net.lutris.Lutris \
heroic:com.heroicgameslauncher.hgl \
bottles:com.usebottles.bottles"

MODE="install"; DRY=0; PLATFORMS=""

# True only when $0 is this file on disk. Piped to sh, $0 is "sh", so anything
# that reads the script itself has to check first — and a file merely NAMED sh
# in the current directory must not qualify, hence the marker rather than -r.
running_from_file() {
    [ -r "$0" ] && head -n 3 "$0" 2>/dev/null | grep -q 'gamescale installer'
}

# The header comment doubles as --help when it can be read. Stops at the first
# non-comment line rather than a hardcoded range, which silently truncated the
# environment table as the header grew.
usage() {
    if running_from_file; then
        awk 'NR > 1 { if ($0 !~ /^#/) exit; sub(/^# ?/, ""); print }' "$0"
        return
    fi
    cat <<'USAGE'
gamescale installer

  --platform NAME...   which launchers to grant (default: steam)
                       steam faugus lutris heroic bottles all, or a flatpak id
  --uninstall          remove everything it installed
  --dry-run            print every action, take none
  --help               this text

  GAMESCALE_REF        tag to install               (default: latest release)
  GAMESCALE_BINDIR     install location             (default: ~/.local/bin)
  GAMESCALE_NO_FLATPAK 1 to skip launcher grants entirely
  GAMESCALE_NO_UNIT    1 to skip the login reconcile unit and the broker
  GAMESCALE_NO_EXTENSION 1 to skip the top-bar indicator extension
  GAMESCALE_NO_VERIFY  1 to install without checking the checksum

Full documentation: https://github.com/arclight-digital/gamescale
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --uninstall|-u) MODE="uninstall"; shift ;;
        --dry-run|-n)   DRY=1; shift ;;
        --platform|-p)
            shift
            while [ $# -gt 0 ]; do
                case "$1" in -*) break ;; esac
                PLATFORMS="$PLATFORMS $1"
                shift
            done
            ;;
        --help|-h)      usage; exit 0 ;;
        *)              printf 'unknown option: %s\n' "$1" >&2; exit 2 ;;
    esac
done

say()  { printf '\033[1m::\033[0m %s\n' "$*"; }
note() { [ "$DRY" = 1 ] || say "$@"; }
warn() { printf '\033[33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[31mxx\033[0m %s\n' "$*" >&2; exit 1; }

# Every mutation goes through this, so --dry-run can't miss one.
act() {
    if [ "$DRY" = 1 ]; then printf '\033[36m--\033[0m would: %s\n' "$*"; return 0; fi
    "$@"
}

known_ids()   { for p in $KNOWN; do printf '%s ' "${p#*:}"; done; }
name_for()    { for p in $KNOWN; do [ "${p#*:}" = "$1" ] && { printf '%s' "${p%%:*}"; return; }; done
                printf '%s' "$1"; }

# A name from the table, or any app id (anything containing a dot).
resolve_platform() {
    case "$1" in *.*) printf '%s' "$1"; return 0 ;; esac
    for p in $KNOWN; do
        [ "${p%%:*}" = "$1" ] && { printf '%s' "${p#*:}"; return 0; }
    done
    return 1
}

installed() { command -v flatpak >/dev/null 2>&1 && flatpak info "$1" >/dev/null 2>&1; }

APPS=""
[ -n "$PLATFORMS" ] || PLATFORMS="steam"
case " $PLATFORMS " in
    *" all "*)
        PLATFORMS=""
        for id in $(known_ids); do installed "$id" && PLATFORMS="$PLATFORMS $(name_for "$id")"; done
        [ -n "$PLATFORMS" ] || warn "no known launchers installed"
        ;;
esac
for p in $PLATFORMS; do
    id=$(resolve_platform "$p") \
        || die "unknown platform '$p' — known: $(for k in $KNOWN; do printf '%s ' "${k%%:*}"; done)or a flatpak app id"
    APPS="$APPS $id"
done

# Where the binary lives. Uninstall has to find an install that used a custom
# GAMESCALE_BINDIR without being told again, so look for it rather than
# assuming: the variable, then PATH, then a read-only grant we gave a launcher,
# then the default. A PATH hit in a directory we can't write is a system
# install (an OS image's /usr/bin), not ours.
find_bindir() {
    if [ -n "${GAMESCALE_BINDIR:-}" ]; then printf '%s' "$GAMESCALE_BINDIR"; return; fi

    found=$(command -v gamescale 2>/dev/null || true)
    if [ -n "$found" ] && [ -w "$(dirname "$found")" ]; then
        dirname "$found"; return
    fi

    if command -v flatpak >/dev/null 2>&1; then
        for id in $(known_ids); do
            granted=$(flatpak override --user --show "$id" 2>/dev/null \
                | sed -n 's/^filesystems=//p' | tr ';' '\n' \
                | sed -n 's/:ro$//p' | head -n 1)
            if [ -n "$granted" ] && [ -e "$granted/gamescale" ]; then
                printf '%s' "$granted"; return
            fi
        done
    fi

    printf '%s' "$HOME/.local/bin"
}

BINDIR=$(find_bindir)
TARGET="$BINDIR/gamescale"
[ "$DRY" = 1 ] && say "dry run — nothing will be changed"

# ---------------------------------------------------------------------------
# Uninstall
#
# Flatpak's negation flags are a trap here. --nofilesystem, --no-talk-name and
# --unset-env do not remove a grant, they record an explicit denial:
#
#   filesystems=!/home/you/.local/bin;    org.freedesktop.Flatpak=none
#   unset-environment=PATH;               PATH=
#
# and that last pair is destructive — an app's PATH is set in its manifest, so
# unsetting it doesn't restore a default, it drops /app/bin and /app/utils/bin.
# (gamescope and MangoHud survive that: launchers add their Vulkan extension
# directories themselves at startup, independent of PATH.)
#
# --reset is the only clean removal, and it removes EVERYTHING, including
# grants that have nothing to do with gamescale. So reset only when an app's
# overrides contain nothing but ours, and otherwise print exactly what to
# remove and leave it alone.
# ---------------------------------------------------------------------------

if [ "$MODE" = "uninstall" ]; then
    say "removing gamescale ($TARGET)"

    # Before anything else: if a run died and left the display at 1x, this is
    # the last moment the tool that knows how to undo that still exists.
    if [ -x "$TARGET" ] && [ -e "$STATE_DIR/state" ]; then
        say "stale state found — restoring your display first"
        act "$TARGET" --restore || warn "restore failed; check gdctl show"
    fi

    if command -v systemctl >/dev/null 2>&1; then
        removed=""
        for unit in gamescale-reconcile.service gamescale-broker.socket; do
            if [ "$DRY" = 1 ]; then
                act systemctl --user disable --now "$unit"
            else
                systemctl --user disable --now "$unit" >/dev/null 2>&1 || true
            fi
        done
        # The broker's template has no [Install] and is never enabled itself;
        # stopping the socket leaves its running instances, each one a game.
        for unit in gamescale-reconcile.service gamescale-broker.socket \
                    gamescale-broker@.service; do
            path="$HOME/.config/systemd/user/$unit"
            [ -e "$path" ] || continue
            act rm -f "$path"
            removed="$removed $unit"
        done
        if [ -n "$removed" ]; then
            [ "$DRY" = 1 ] || systemctl --user daemon-reload >/dev/null 2>&1 || true
            note "removed$removed"
        fi
    fi

    if ext_remove "$EXT_UUID" "$EXT_DIR"; then
        note "removed the indicator extension"
    fi
    if ext_remove "$EXT_UUID_V1" "$EXT_DIR_V1"; then
        note "removed the v1 indicator extension ($EXT_UUID_V1)"
    fi

    # Clean every known launcher, not just the ones named: you should not have
    # to remember which you granted months ago.
    if command -v flatpak >/dev/null 2>&1; then
        seen=""
        for id in $(known_ids) $APPS; do
            case " $seen " in *" $id "*) continue ;; esac
            seen="$seen $id"
            installed "$id" || continue
            overrides=$(flatpak override --user --show "$id" 2>/dev/null || true)
            [ -n "$overrides" ] || continue

            # Positive evidence that WE granted this app something: an app
            # carrying only the user's own PATH override otherwise read as
            # "nothing but ours" and got --reset.
            ours=0
            case "$overrides" in
                *"$BINDIR:ro"*)        ours=1 ;;
            esac
            case "$overrides" in
                *"$STATE_DIR:create"*) ours=1 ;;
            esac
            # Our PATH edit always ends in the bindir. One that doesn't is the
            # user's, and is foreign no matter what else is here.
            path_is_ours=0
            case "$(printf '%s\n' "$overrides" | sed -n 's/^PATH=//p')" in
                *":$BINDIR") path_is_ours=1; ours=1 ;;
            esac
            [ "$ours" = 1 ] || continue

            foreign=$(printf '%s\n' "$overrides" \
                | grep -v '^\[' \
                | grep -v '^[[:space:]]*$' \
                | grep -v '^filesystems=' \
                | grep -v '^org\.freedesktop\.Flatpak=talk$' || true)
            if [ "$path_is_ours" = 1 ]; then
                foreign=$(printf '%s\n' "$foreign" | grep -v '^PATH=' || true)
            fi
            fs_foreign=$(printf '%s\n' "$overrides" \
                | sed -n 's/^filesystems=//p' | tr ';' '\n' \
                | grep -v '^[[:space:]]*$' \
                | grep -v "^$BINDIR:ro$" \
                | grep -v "^$STATE_DIR:create$" || true)

            if [ -z "$foreign" ] && [ -z "$fs_foreign" ]; then
                act flatpak override --user --reset "$id"
                note "removed $(name_for "$id") overrides"
            else
                warn "$(name_for "$id") has overrides that gamescale did not add:"
                printf '%s\n' "$foreign" "$fs_foreign" | grep -v '^$' | sed 's/^/     /' >&2
                warn "leaving them alone. To remove only gamescale's, edit:"
                warn "  $HOME/.local/share/flatpak/overrides/$id"
                warn "and drop $BINDIR, $STATE_DIR, org.freedesktop.Flatpak and the"
                warn "trailing $BINDIR from PATH. Do NOT use --nofilesystem or"
                warn "--unset-env: they add denials and wipe the app's PATH."
            fi
        done
    fi

    act rm -f "$TARGET"
    note "removed $TARGET"
    act rm -rf "$STATE_DIR"
    note "removed $STATE_DIR"
    echo
    if [ "$DRY" = 1 ]; then
        say "dry run finished — nothing was changed"
    else
        say "gamescale is gone. Remove it from your launch options."
    fi
    exit 0
fi

# ---------------------------------------------------------------------------
# Source. A checkout next to this installer wins, so cloning and running works
# offline and installs exactly what you can see.
# ---------------------------------------------------------------------------

SRC=""
CLEANUP=""
# shellcheck disable=SC2086
trap 'if [ -n "$CLEANUP" ]; then rm -f $CLEANUP; fi' EXIT
trap 'exit 130' INT TERM

# Whichever of the three is here — coreutils, perl's, or openssl. All three
# read stdin so the filename never reaches the output that gets parsed.
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum < "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 < "$1" | cut -d' ' -f1
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 < "$1" | sed 's/^.*= *//'
    else
        return 1
    fi
}

# A checkout wins only when this installer is itself a file in that checkout.
# Piped to sh, $0 is "sh" and dirname is ".", which turned "the checkout next to
# me" into "whatever build happens to be in your current directory" — and
# that path skips the download, the tag, and the checksum entirely. Any
# world-writable cwd was enough to substitute the script.
self_dir=""
if running_from_file; then
    self_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" 2>/dev/null && pwd) || self_dir=""
fi
if [ -n "$self_dir" ] && [ -r "$self_dir/Cargo.toml" ]; then
    # The static build: the launchers run this same file inside their own
    # runtimes, whose glibc is not the host's.
    triple="$(uname -m)-unknown-linux-gnu"
    SRC="$self_dir/target/$triple/release/gamescale"
    [ -r "$SRC" ] || die "no static build in this checkout — run:
   RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --target $triple"
    say "installing from checkout: $SRC"
else
    # One build per architecture, named for it.
    arch=$(uname -m)
    case "$arch" in
        x86_64) ASSET="gamescale-x86_64" ;;
        *) die "releases are built for x86_64, not $arch. Build from a checkout:
   RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --target $arch-unknown-linux-gnu
   ./install.sh" ;;
    esac
    ref="${GAMESCALE_REF:-}"
    if [ -n "$ref" ]; then
        base="https://github.com/$REPO/releases/download/$ref"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi

    command -v curl >/dev/null 2>&1 || die "curl is required to download gamescale"
    SRC=$(mktemp) || die "could not create a temporary file"
    CLEANUP="$SRC"
    say "downloading ${ref:-latest release}"
    curl -fsSL "$base/$ASSET" -o "$SRC" \
        || die "download failed: $base/$ASSET (releases before 3.0.0 ship a script, which this installer does not take)"

    # Verify against the checksums published with the release. Fails closed: a
    # program that grants a sandbox access to your session is not one to
    # install on the strength of "the transfer didn't error".
    if [ "${GAMESCALE_NO_VERIFY:-0}" = "1" ]; then
        warn "skipping checksum verification (GAMESCALE_NO_VERIFY=1)"
    else
        SUMS=$(mktemp) || die "could not create a temporary file"
        CLEANUP="$CLEANUP $SUMS"
        # curl's own 404 line would read like a bug; the message below says
        # what actually happened.
        curl -fsSL "$base/SHA256SUMS" -o "$SUMS" 2>/dev/null || die \
            "no SHA256SUMS published for ${ref:-the latest release} —
   GAMESCALE_NO_VERIFY=1 to install anyway."
        got=$(sha256_of "$SRC") \
            || die "no sha256sum, shasum or openssl to verify the download with"
        if grep -q "^$got  *$ASSET\$" "$SUMS"; then
            say "checksum verified: $got"
        else
            die "CHECKSUM MISMATCH — refusing to install.
   got:      $got
   expected: $(sed -n "s/  *$ASSET\$//p" "$SUMS" | head -n 1)
   Re-run to rule out a corrupt transfer. If it persists, open an issue."
        fi
    fi
fi

# Guard against installing a 404 page or a truncated transfer as an executable.
[ -s "$SRC" ] || die "downloaded file is empty"
[ "$(head -c 4 "$SRC" | od -An -tx1 | tr -d ' \n')" = 7f454c46 ] \
    || die "downloaded file is not a program"
grep -q 'GAMESCALE_SCALE' "$SRC" || die "downloaded file does not look like gamescale"

# ---------------------------------------------------------------------------
# Install
# ---------------------------------------------------------------------------

if [ -d "/usr/share/gnome-shell/extensions/$EXT_UUID" ]; then
    warn "your system already provides gamescale; this home install overrides it
   and stops following its updates — --uninstall goes back to the system copy"
fi

act mkdir -p "$BINDIR" "$STATE_DIR"
act install -m 755 "$SRC" "$TARGET"
note "installed $TARGET"

case ":$PATH:" in
    *":$BINDIR:"*) ;;
    *) warn "$BINDIR is not on your PATH — add it, or invoke gamescale by full path" ;;
esac

# ---------------------------------------------------------------------------
# Launcher grants. Up to four: read the script, share state, reach the host
# session, resolve the bare name. An app with home access already covers the
# first two, so it only needs the last two. --user overrides apply to
# system-installed apps too, so this never needs root.
# ---------------------------------------------------------------------------

app_has_home() {
    flatpak info --show-permissions "$1" 2>/dev/null \
        | sed -n 's/^filesystems=//p' | tr ';' '\n' \
        | grep -qE '^(home|host)$'
}

grant_app() {
    app="$1"

    # Read the app's live sandbox PATH rather than assuming it — every launcher
    # has a different one, and --env=PATH replaces the value outright. Starting
    # from whatever the app ships today is the only way to avoid pinning a
    # stale one, and it keeps re-running idempotent.
    if [ "$DRY" = 1 ]; then
        # Reading it means starting the sandbox, which is a side effect, and
        # --dry-run promises none. Show the documented default instead.
        printf '\033[36m--\033[0m would: read %s sandbox PATH\n' "$(name_for "$app")"
        sandbox_path="/app/bin:/app/utils/bin:/usr/bin"
    else
        # $PATH is deliberately unexpanded here: it is evaluated in the sandbox.
        # shellcheck disable=SC2016
        sandbox_path=$(flatpak run --command=sh "$app" -c 'printf %s "$PATH"' 2>/dev/null) || sandbox_path=""
    fi
    if [ -z "$sandbox_path" ]; then
        sandbox_path="/app/bin:/app/utils/bin:/usr/bin"
        warn "could not read $(name_for "$app")'s sandbox PATH; assuming $sandbox_path"
    fi

    case ":$sandbox_path:" in
        *":$BINDIR:"*) new_path="$sandbox_path" ;;
        *)             new_path="$sandbox_path:$BINDIR" ;;
    esac

    if app_has_home "$app"; then
        act flatpak override --user \
            --talk-name=org.freedesktop.Flatpak \
            --env=PATH="$new_path" \
            "$app" || die "flatpak override failed for $app"
        note "granted $(name_for "$app"): host portal, PATH (already had home access)"
    else
        act flatpak override --user \
            --filesystem="$BINDIR:ro" \
            --filesystem="$STATE_DIR:create" \
            --talk-name=org.freedesktop.Flatpak \
            --env=PATH="$new_path" \
            "$app" || die "flatpak override failed for $app"
        note "granted $(name_for "$app"): $BINDIR (ro), $STATE_DIR (rw), host portal, PATH"
    fi
}

if [ "${GAMESCALE_NO_FLATPAK:-0}" = "1" ]; then
    say "skipping launcher grants (GAMESCALE_NO_FLATPAK=1)"
elif ! command -v flatpak >/dev/null 2>&1; then
    say "no flatpak on this system — skipping launcher grants"
else
    for id in $APPS; do
        if installed "$id"; then
            grant_app "$id"
        else
            say "$(name_for "$id") is not installed — skipping"
        fi
    done

    # Name what else is here, but never grant it unasked.
    others=""
    for id in $(known_ids); do
        case " $APPS " in *" $id "*) continue ;; esac
        installed "$id" && others="$others $(name_for "$id")"
    done
    if [ -n "$others" ]; then
        say "also installed, not granted:$others"
        say "  to include:  ./install.sh --platform$( for p in $PLATFORMS; do printf ' %s' "$p"; done)$others"
    fi
fi

# ---------------------------------------------------------------------------
# Login reconcile unit
# ---------------------------------------------------------------------------

if [ "${GAMESCALE_NO_UNIT:-0}" = "1" ]; then
    say "skipping login reconcile unit (GAMESCALE_NO_UNIT=1)"
elif ! command -v systemctl >/dev/null 2>&1; then
    say "no systemd — skipping login reconcile unit"
else
    if [ "$DRY" = 1 ]; then
        act "$TARGET" --install-unit
    elif "$TARGET" --install-unit >/dev/null 2>&1; then
        say "installed gamescale-reconcile.service and gamescale-broker.socket"
    else
        warn "could not install the login reconcile unit and broker (gamescale --install-unit to retry)"
    fi
fi

# ---------------------------------------------------------------------------
# Top-bar indicator extension. Ordinary files in the user's extension
# directory — no zip, no extensions.gnome.org. Only available from a checkout:
# releases ship a single script, and downloading more unverifiable pieces is
# not worth an icon.
# ---------------------------------------------------------------------------

# A uuid is an identity, not a version: the shell would run v1 and v2 side by
# side, so v1 is removed rather than upgraded — but only where this run installs
# the replacement. Skipping the extension leaves v1 alone and warns, because
# deleting a working indicator and putting nothing back is not an upgrade.
v1_note() {
    [ -d "$EXT_DIR_V1" ] || return 0
    warn "the v1 extension ($EXT_UUID_V1) is still installed and will not be updated.
   Re-run from a checkout to replace it, or --uninstall to remove it."
}

if [ "${GAMESCALE_NO_EXTENSION:-0}" = "1" ]; then
    say "skipping the indicator extension (GAMESCALE_NO_EXTENSION=1)"
    v1_note
elif ! command -v gnome-extensions >/dev/null 2>&1; then
    say "no gnome-extensions command — skipping the indicator extension"
    v1_note
elif [ -z "$self_dir" ] || [ ! -r "$self_dir/extension/metadata.json" ]; then
    say "indicator extension needs a checkout — clone the repo and re-run to get it"
    v1_note
else
    if ext_remove "$EXT_UUID_V1" "$EXT_DIR_V1"; then
        note "removed the v1 indicator extension ($EXT_UUID_V1)"
    fi
    act mkdir -p "$EXT_DIR/icons"
    act install -m 644 "$self_dir/extension/metadata.json" \
                       "$self_dir/extension/extension.js" \
                       "$self_dir/extension/stylesheet.css" "$EXT_DIR/"
    act install -m 644 "$self_dir/extension/icons/gamescale-symbolic.svg" \
                       "$EXT_DIR/icons/"
    if [ "$DRY" = 1 ]; then
        act gnome-extensions enable "$EXT_UUID"
    elif gnome-extensions enable "$EXT_UUID" >/dev/null 2>&1 || ext_list_edit add; then
        say "installed the indicator extension (takes effect at next login)"
    else
        warn "extension installed but could not be enabled — gnome-extensions enable $EXT_UUID"
    fi
fi

# ---------------------------------------------------------------------------
# Verify. Doctor exits non-zero if a check failed; the checkmarks are the report.
# ---------------------------------------------------------------------------

echo
if [ "$DRY" = 1 ]; then
    say "dry run finished — nothing was changed"
else
    "$TARGET" --doctor || true
    echo
    for id in $APPS; do
        case "$id" in
            com.valvesoftware.Steam)
                say "Steam launch options:  gamescale %command%" ;;
            *)
                say "$(name_for "$id"): set gamescale as the wrapper/prefix for your game" ;;
        esac
    done
    say "restart the launchers above for the new permissions to take effect"
fi
