# gamescale 3.0: the Rust port

Working notes for the rewrite. Delete this file when 3.0.0 ships.

## What must not change

These are contracts with users, the extension, Pulsar and older copies of
gamescale. The shell suites in `test/` are the spec. They run against the
binary through `GAMESCALE_BIN`.

- CLI: modes, flags, exit codes, and the wording the suites assert on.
- Files in `~/.local/state/gamescale`:
  - `state` (version=2), `run`, `lock` (flock, probed by the extension),
    `games.conf`, `lastrun-*`.
  - The same hardening: writes through a temp file and rename, reads of
    regular files only, the lock opened read-only and created no-clobber.
- The broker:
  - Wire format `gamescale/1`, with verbs, keys, limits and reply words
    unchanged, so a 2.1 client works with a 3.0 broker and the reverse.
  - Unit names, `ExecStart=/usr/bin/gamescale --broker`, the socket path,
    and the `gamescale: broker: start ...` journal line.
- Scales are kept as mutter's exact double, written the way Python's `repr`
  writes it (`1.0`, `1.3333333730697632`).
- Font and cursor compensation use awk's `%.6g` arithmetic, so the values
  match 2.x exactly.

## What changes

- One static binary (x86_64, `crt-static`). No python3 on the host or in the
  sandbox.
- Mutter DisplayConfig is reached over zbus. The keeper is a thread, not a
  background python process.
- **Sandbox fallback.** Without the socket, the sandbox runs
  `flatpak-spawn --host <host path> --broker` and speaks the same protocol
  over its pipes. There is one host code path, and the sandbox never runs host
  commands one by one.
  - Inside a sandbox, `--doctor` and `--status` report only the sandbox's
    side.
  - Inside a sandbox, `--restore` and `--install-unit` refuse, as they
    already do through the broker.

## Test seam

`GAMESCALE_DISPLAY_CMD=<program>` replaces the native display code with an
external program, called the way 2.x called its python program:
`<program> - read|verify|apply|watch ...`. `test/stubs.sh` points it at the
existing stub, so `PY_LOG`, `DETECT_FIXTURE` and `PY_FAIL_RC` keep working.
It exists only in debug builds and builds with the `test-display` feature;
release.yml runs the suites against a static `test-display` build and
publishes one without it, refusing a binary that still names the variable.
The suites also point `DBUS_SESSION_BUS_ADDRESS` at nothing, so a binary
without the seam fails its tests instead of rescaling the real desktop.

The native display logic (snap, pack, hold, transforms, repr) is unit-tested
in `src/display.rs` against a fake bus. Those tests are ports of
`detect_test.py` and `apply_test.py`.

## Order

1. Pure logic: predicates, `%g`, repr, flags, games.conf, state, lastrun,
   the broker request.
2. Files and the lock.
3. Display: the native backend and the external seam.
4. Run path, signals, watchdog, keeper.
5. Broker and client, including the fallback.
6. Status, doctor, set-game, install-unit.
7. Point the suites at the binary. Port the python suites to `cargo test`.
8. install.sh, release workflow, README, CHANGELOG.
9. Mixed versions: 2.1 client against the 3.0 broker, and the reverse.
