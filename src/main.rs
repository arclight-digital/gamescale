//! gamescale: run a game at 1x monitor scale, compensating font and cursor
//! size, and put everything back however the game ends. See help.txt.

mod broker;
mod client;
mod display;
mod flags;
mod fsx;
mod report;
mod session;
mod signals;
mod state;
mod util;

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use client::Via;
use display::Display;
use flags::Launch;
use state::Paths;
use util::{is_integer, is_number, log, on_path, warn};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Everything a mode needs to know about where it runs.
pub struct Ctx {
    pub paths: Paths,
    pub display: Display,
    pub home: PathBuf,
    /// This binary, resolved.
    pub self_path: PathBuf,
    /// What the host calls this binary. A launcher granted host-os sees the
    /// host's /usr under /run/host and can run a system copy from there, a
    /// path that does not exist on the host.
    pub host_self: PathBuf,
    pub in_flatpak: bool,
    pub via: Option<Via>,
    pub broker_sock: PathBuf,
    pub can_watch: bool,
    pub missing: Vec<&'static str>,
}

fn env_path(key: &str, default: impl Into<PathBuf>) -> PathBuf {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default.into())
}

pub fn strerror(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        // SAFETY: strerror returns a valid string for any errno.
        Some(n) => unsafe { std::ffi::CStr::from_ptr(libc::strerror(n)) }
            .to_string_lossy()
            .into_owned(),
        None => e.to_string(),
    }
}

/// `exec "$@"`: the game in place of this process.
pub fn exec_game(argv: &[String]) -> ! {
    if argv.is_empty() {
        std::process::exit(1);
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    // SAFETY: only sigaction between fork and exec.
    unsafe {
        cmd.pre_exec(signals::restore_inherited);
    }
    let e = cmd.exec();
    warn(format!("cannot run {}: {}", argv[0], strerror(&e)));
    std::process::exit(if e.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

/// Waits for a child. With a signal descriptor, caught signals are forwarded
/// to it; without, they are only absorbed (the restore follows the game
/// either way). Returns the exit code, or minus the signal that killed it.
pub fn wait_status(pid: libc::pid_t, forward: Option<i32>) -> i32 {
    let mut status = 0;
    loop {
        // SAFETY: waiting on our own child.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            break;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return 127;
        }
        if let Some(fd) = forward {
            for sig in signals::drain(fd) {
                // SAFETY: signalling our own child.
                unsafe { libc::kill(pid, sig) };
            }
        }
    }
    if libc::WIFSIGNALED(status) {
        -libc::WTERMSIG(status)
    } else {
        libc::WEXITSTATUS(status)
    }
}

/// Ends the way the game did: its exit code, or its signal re-raised.
pub fn exit_like(status: i32) -> ! {
    if status < 0 {
        signals::set_default(-status);
        // SAFETY: re-raising the game's signal on ourselves.
        unsafe { libc::kill(libc::getpid(), -status) };
        std::process::exit(128 - status);
    }
    std::process::exit(status)
}

fn unit_text(lines: &[String]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// The broker's two units. --install-unit writes them with this copy's path;
/// the release ships the same text with /usr/bin/gamescale, for an OS image to
/// put in /usr/lib/systemd/user. The suites hold the two equal.
///
/// Accept=yes starts one gamescale-broker@ instance per connection, with the
/// connection as its stdin and stdout, so each game gets a broker of its own
/// that ends with it. The socket sits in the state directory because a
/// launcher granted that directory can already reach it: no new permission.
pub fn broker_unit(name: &str, exec: &Path) -> Option<String> {
    let lines: Vec<String> = match name {
        "gamescale-broker.socket" => [
            "[Unit]",
            "Description=gamescale broker for sandboxed launchers",
            "Documentation=https://github.com/arclight-digital/gamescale",
            "",
            "[Socket]",
            "ListenStream=%h/.local/state/gamescale/broker.sock",
            "SocketMode=0600",
            "DirectoryMode=0700",
            "RemoveOnStop=yes",
            "Accept=yes",
            "MaxConnections=8",
            "",
            "[Install]",
            "WantedBy=sockets.target",
        ]
        .map(String::from)
        .to_vec(),
        "gamescale-broker@.service" => vec![
            "[Unit]".into(),
            "Description=gamescale broker for one sandboxed game".into(),
            "Documentation=https://github.com/arclight-digital/gamescale".into(),
            "CollectMode=inactive-or-failed".into(),
            String::new(),
            "[Service]".into(),
            format!("ExecStart={} --broker", exec.display()),
            "StandardInput=socket".into(),
            "StandardOutput=socket".into(),
            "StandardError=journal".into(),
            "NoNewPrivileges=yes".into(),
        ],
        _ => return None,
    };
    Some(unit_text(&lines))
}

fn reconcile_unit(exec: &Path) -> String {
    unit_text(&[
        "[Unit]".into(),
        "Description=Restore display scale left over by gamescale".into(),
        "After=graphical-session.target".into(),
        "PartOf=graphical-session.target".into(),
        String::new(),
        "[Service]".into(),
        "Type=oneshot".into(),
        format!("ExecStart={} --restore", exec.display()),
        "SuccessExitStatus=0 1".into(),
        String::new(),
        "[Install]".into(),
        "WantedBy=graphical-session.target".into(),
    ])
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Run,
    Status,
    Restore,
    Watchdog,
    Broker,
    Doctor,
    Install,
    SetGame,
}

fn main() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a: OsString| a.to_string_lossy().into_owned())
        .collect();
    let mut rest: &[String] = &args;

    // The reporting modes write to stdout for people and pipes, and end
    // quietly when the reader goes away (`--status | head`), as any command
    // line tool does. The rest keep SIGPIPE ignored: the broker must outlive a
    // sandbox that hangs up, and a game gets what the launcher gave us.
    if matches!(
        rest.first().map(String::as_str),
        Some("--status" | "--doctor" | "--set-game" | "--restore" | "--install-unit")
            | Some("--version" | "-V" | "--help" | "-h")
    ) {
        signals::set_default(libc::SIGPIPE);
    }

    // Mode parsing first: bail-out behaviour depends on whether there's a
    // game to hand off to, so nothing below may exit before we know the mode.
    let mut mode = Mode::Run;
    let mut status_appid = String::new();
    let mut set_game = (String::new(), String::new());
    fn take(r: &mut &[String]) -> String {
        let v = r.first().cloned().unwrap_or_default();
        if !r.is_empty() {
            *r = &r[1..];
        }
        v
    }
    match rest.first().map(String::as_str) {
        Some("--status") => {
            mode = Mode::Status;
            rest = &rest[1..];
            if !rest.is_empty() {
                status_appid = take(&mut rest);
            }
        }
        Some("--restore") => (mode, rest) = (Mode::Restore, &rest[1..]),
        Some("--watchdog") => (mode, rest) = (Mode::Watchdog, &rest[1..]),
        Some("--broker") => (mode, rest) = (Mode::Broker, &rest[1..]),
        Some("--doctor") => (mode, rest) = (Mode::Doctor, &rest[1..]),
        Some("--install-unit") => (mode, rest) = (Mode::Install, &rest[1..]),
        Some("--set-game") => {
            mode = Mode::SetGame;
            rest = &rest[1..];
            set_game.0 = take(&mut rest);
            set_game.1 = take(&mut rest);
        }
        // Answered before any dependency check, so it works on a broken install.
        Some("--version" | "-V") => {
            println!("gamescale {VERSION}");
            return;
        }
        Some("--help" | "-h") => {
            print!("{}", include_str!("help.txt"));
            return;
        }
        _ => {}
    }
    // `--set-game 620 w MANGOHUD=1` (comma forgotten) must not quietly write
    // `620 = w`.
    if mode != Mode::Run && mode != Mode::Watchdog && !rest.is_empty() {
        warn(format!("unexpected argument: {}", rest[0]));
        std::process::exit(2);
    }

    let mut launch = Launch::from_env();
    let mut argv: Vec<String> = Vec::new();
    if mode == Mode::Run {
        // An unknown flag is unrecoverable: we can't know whether it takes a
        // value, so we can't know which of the remaining arguments is the game.
        let Some(n) = flags::parse_flags(&mut launch, rest) else {
            std::process::exit(2)
        };
        argv = rest[n..].to_vec();
        // Every other flag error still launches the game: a typo in a launch
        // options box must not be the reason a title won't start.
        if launch.usage_error {
            warn("usage error; launching unmodified");
            if !argv.is_empty() {
                exec_game(&argv);
            }
            std::process::exit(2);
        }
        if launch.no_scale && launch.saw_scale_opt {
            warn("-x is env-only, so -s/-f configure a scale change that will not");
            warn("happen; proceeding env-only");
        }
    }

    if mode == Mode::Broker {
        broker_mode();
    }

    let ctx = context(mode, &argv);

    // Restoring and installing act on the session, which a sandbox is given no
    // way to do.
    if ctx.in_flatpak && (mode == Mode::Restore || mode == Mode::Install) {
        warn(format!(
            "{} runs on the host;",
            if mode == Mode::Install {
                "--install-unit"
            } else {
                "--restore"
            }
        ));
        warn("open a terminal outside the sandbox and run it there");
        std::process::exit(1);
    }

    match mode {
        Mode::Install => install_unit(&ctx),
        Mode::SetGame => set_game_mode(&ctx, &set_game.0, &set_game.1),
        Mode::Restore => restore_mode(&ctx),
        Mode::Watchdog => watchdog_mode(&ctx, rest.first().map(String::as_str).unwrap_or("")),
        Mode::Doctor => report::doctor(&ctx),
        Mode::Status => report::status(&ctx, &mut launch, &status_appid),
        Mode::Run => run_mode(&ctx, launch, &argv),
        Mode::Broker => unreachable!(),
    }
}

fn context(mode: Mode, argv: &[String]) -> Ctx {
    let home = env_path("HOME", "/");
    let self_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gamescale"));
    // Overridable purely so tests can drive the sandboxed branch.
    let flatpak_info = env_path("GAMESCALE_FLATPAK_INFO", "/.flatpak-info");
    // $HOME is the same path inside a Flatpak as on the host, and so is the
    // state directory, so one value names the socket from both sides.
    let broker_sock = env_path(
        "GAMESCALE_BROKER_SOCK",
        home.join(".local/state/gamescale/broker.sock"),
    );
    let in_flatpak = mode != Mode::Broker && flatpak_info.is_file();
    let host_root = env_path("GAMESCALE_HOST_ROOT", "/run/host");
    let host_self = match self_path.strip_prefix(&host_root) {
        Ok(rel) if in_flatpak && rel.starts_with("usr") => Path::new("/").join(rel),
        _ => self_path.clone(),
    };

    let mut via = None;
    if in_flatpak {
        use std::os::unix::fs::FileTypeExt;
        // The socket first: flatpak-spawn is in every runtime whether or not
        // the app may use it, so finding the binary decides nothing.
        if broker_sock
            .metadata()
            .map(|m| m.file_type().is_socket())
            .unwrap_or(false)
        {
            via = Some(Via::Socket(broker_sock.clone()));
        } else if on_path("flatpak-spawn").is_some() {
            via = Some(Via::Spawn(host_self.clone()));
        } else {
            warn(format!(
                "inside flatpak but flatpak-spawn is missing and no gamescale broker listens at {}",
                broker_sock.display()
            ));
            if mode == Mode::Run && !argv.is_empty() {
                exec_game(argv);
            }
            std::process::exit(1);
        }
    }

    // gsettings carries the font and cursor compensation; systemd-run starts
    // the watchdog. Inside a sandbox these are the host's to check.
    let mut missing = Vec::new();
    let mut can_watch = true;
    if !in_flatpak {
        if on_path("gsettings").is_none() {
            missing.push("gsettings");
        }
        can_watch = on_path("systemd-run").is_some();
    }

    Ctx {
        paths: Paths::new(&home),
        display: Display::from_env(),
        home,
        self_path,
        host_self,
        in_flatpak,
        via,
        broker_sock,
        can_watch,
        missing,
    }
}

/// `gamescale --broker`: one connection, from systemd's socket or from
/// flatpak-spawn, on stdin and stdout. Always on the host.
fn broker_mode() -> ! {
    let mut conn = match broker::Conn::take_stdio() {
        Ok(c) => c,
        Err(e) => {
            warn(format!("broker: {}", strerror(&e)));
            std::process::exit(1);
        }
    };
    fn refuse(conn: &broker::Conn, why: &str) -> ! {
        warn(format!("broker: {why}"));
        conn.reply(&format!("no {why}"));
        std::process::exit(0)
    }
    let Some(line) = conn.read_request() else {
        refuse(&conn, "bad request")
    };
    let ask = match broker::parse_request(&line) {
        Err(why) => refuse(&conn, why),
        Ok(broker::Request::Ping) => {
            conn.reply(&format!("pong {VERSION}"));
            std::process::exit(0);
        }
        Ok(broker::Request::Start {
            scale,
            no_font,
            no_keep,
            no_watch,
            app,
        }) => {
            warn(format!(
                "broker: start at {scale}x{}",
                app.map(|a| format!(" for app {a}")).unwrap_or_default()
            ));
            session::Ask {
                scale,
                no_font,
                no_keep,
                no_watch,
            }
        }
    };
    let ctx = context(Mode::Broker, &[]);
    if !ctx.missing.is_empty() {
        let why = format!("cannot find {}", ctx.missing.join(" "));
        warn(&why);
        conn.reply(&format!("no {why}"));
        std::process::exit(0);
    }
    session::run(&ctx, &ask, session::Side::Broker(conn))
}

fn run_mode(ctx: &Ctx, mut launch: Launch, argv: &[String]) -> ! {
    if argv.is_empty() {
        warn("no command given");
        std::process::exit(2);
    }
    // The environment, resolved and exported before anything touches the
    // display: an env-only launch needs no gsettings and no mutter, so it
    // must not be refused for lacking them.
    let appid = std::env::var("SteamAppId").unwrap_or_default();
    state::resolve_env(&mut launch, &ctx.paths.games, &appid, false);
    export_env(&launch);
    if !launch.env.is_empty() {
        let record = state::format_lastrun(&util::utc_timestamp(), &launch);
        let _ = fsx::write_file(&ctx.paths.lastrun(&appid), record.as_bytes());
    }

    // -x: export, exec, touch nothing else, including the lock. An -x launch
    // is not an owner of the display, so the one-game-at-a-time rule must not
    // apply to it in either direction.
    if launch.no_scale {
        log("env-only (-x): not touching the display");
        exec_game(argv);
    }

    let bad_scale = !is_number(&launch.scale) || launch.scale.trim_matches(['0', '.']).is_empty();
    let bad_scale_msg = format!("scale must be a positive number, not '{}'", launch.scale);

    // The sandbox's half: flags, games.conf, the exports and the last-run
    // record happened here; everything else happens on the host, which
    // detects and records the display itself.
    if let Some(via) = &ctx.via {
        if bad_scale {
            client::unmodified(argv, Some(&bad_scale_msg));
        }
        let mut request = format!(
            "{} start scale={} font={} keep={} watch={}",
            broker::PROTOCOL,
            launch.scale,
            u8::from(!launch.no_font),
            u8::from(!launch.no_keep),
            u8::from(!launch.no_watch)
        );
        if is_integer(&appid) && appid.len() <= 12 {
            request.push_str(&format!(" app={appid}"));
        }
        client::start(via, &request, argv);
    }

    if !ctx.missing.is_empty() {
        client::unmodified(
            argv,
            Some(&format!("cannot find {}", ctx.missing.join(" "))),
        );
    }
    if bad_scale {
        client::unmodified(argv, Some(&bad_scale_msg));
    }
    let ask = session::Ask {
        scale: launch.scale.clone(),
        no_font: launch.no_font,
        no_keep: launch.no_keep,
        no_watch: launch.no_watch,
    };
    session::run(ctx, &ask, session::Side::Run(argv))
}

/// Every export is echoed, one line each, naming its source: with three
/// config surfaces, "I set a flag and nothing happened" is otherwise
/// unanswerable after the fact.
fn export_env(l: &Launch) {
    for e in &l.env {
        // Agreement is not conflict: warn only when the value changes.
        if let Some(old) = std::env::var_os(&e.key) {
            let old = old.to_string_lossy();
            if old != e.val {
                warn(format!(
                    "{} overrides inherited {}={} -> {}",
                    l.src_warn(&e.src),
                    e.key,
                    old,
                    e.val
                ));
            }
        }
        warn(format!(
            "exporting {}={} ({})",
            e.key,
            e.val,
            l.src_echo(&e.src)
        ));
        // SAFETY: single-threaded here; nothing else reads the environment.
        unsafe { std::env::set_var(&e.key, &e.val) };
    }
}

fn install_unit(ctx: &Ctx) -> ! {
    let dir = ctx.home.join(".config/systemd/user");
    let _ = std::fs::create_dir_all(&dir);
    let mut ok = std::fs::write(
        dir.join("gamescale-reconcile.service"),
        reconcile_unit(&ctx.host_self),
    )
    .is_ok();
    for unit in ["gamescale-broker.socket", "gamescale-broker@.service"] {
        let text = broker_unit(unit, &ctx.host_self).expect("known unit");
        ok &= std::fs::write(dir.join(unit), text).is_ok();
    }
    if !ok {
        warn(format!("could not write the units into {}", dir.display()));
        std::process::exit(1);
    }
    let systemctl = |args: &[&str]| {
        let _ = Command::new("systemctl").arg("--user").args(args).status();
    };
    systemctl(&["daemon-reload"]);
    systemctl(&["enable", "gamescale-reconcile.service"]);
    // --now: a launcher started before the next login can use it already.
    systemctl(&["enable", "--now", "gamescale-broker.socket"]);
    println!("installed and enabled gamescale-reconcile.service and gamescale-broker.socket");
    std::process::exit(0)
}

/// --set-game, the only writer of games.conf. It validates with the parser
/// the launch path uses.
fn set_game_mode(ctx: &Ctx, appid: &str, entry: &str) -> ! {
    if !is_integer(appid) {
        warn("usage: gamescale --set-game <appid> <entry|->");
        warn("e.g.   gamescale --set-game 1817070 wn");
        std::process::exit(2);
    }
    if entry.is_empty() {
        warn("usage: gamescale --set-game <appid> <entry|->");
        warn("'-' removes the entry");
        std::process::exit(2);
    }
    let removing = entry == "-";
    if !removing && let Err(e) = flags::parse_entry(entry) {
        warn(e);
        warn("entries are flag letters (wnmxf) and KEY=VAL, comma separated");
        std::process::exit(2);
    }
    ctx.paths.ensure_dir();
    let old = fsx::read_file(&ctx.paths.games).unwrap_or_default();
    let exists = state::set_game(&old, appid, None, None).is_some();
    if removing && !exists {
        warn(format!("no entry for {appid}"));
        std::process::exit(1);
    }
    // A name is looked up only for a new line: a replaced one keeps its own.
    let name = if removing || exists {
        None
    } else {
        report::game_name(&ctx.home, appid)
    };
    let new = state::set_game(&old, appid, (!removing).then_some(entry), name.as_deref())
        .unwrap_or_default();
    if fsx::write_file(&ctx.paths.games, new.as_bytes()).is_err() {
        warn(format!("could not write {}", ctx.paths.games.display()));
        std::process::exit(1);
    }
    if removing {
        println!("removed {appid} from {}", ctx.paths.games.display());
    } else {
        println!("{appid} = {entry}");
    }
    std::process::exit(0)
}

fn restore_mode(ctx: &Ctx) -> ! {
    if !ctx.state_exists() {
        // Only to a person: the login unit finds nothing most logins.
        // SAFETY: isatty on stderr.
        if unsafe { libc::isatty(2) } == 1 {
            warn(format!(
                "no saved state at {} — nothing to restore.",
                ctx.paths.state.display()
            ));
            warn("If your display is still wrong, set it in Settings > Displays;");
            warn("gamescale has no record of what it was.");
        }
        std::process::exit(1);
    }
    if ctx.restore_now() {
        println!("restored");
        std::process::exit(0);
    }
    std::process::exit(1)
}

/// The watchdog runs ON THE HOST (systemd started it). It blocks on the lock
/// the game holds; the kernel drops that lock when the game dies, however it
/// dies.
fn watchdog_mode(ctx: &Ctx, run: &str) -> ! {
    // 12h ceiling. On reaching it the watchdog gives up WITHOUT restoring: a
    // game still holding the lock is a game still running.
    let timeout: u64 = std::env::var("GAMESCALE_WATCHDOG_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(43_200);
    log(format!(
        "watchdog for run {} waiting on {}",
        if run.is_empty() { "unknown" } else { run },
        ctx.paths.lock.display()
    ));
    let Ok(lock) = fsx::open_lock(&ctx.paths.lock) else {
        std::process::exit(1)
    };
    if !fsx::lock_blocking(&lock, Duration::from_secs(timeout)) {
        warn(format!(
            "watchdog gave up after {timeout}s with the game still"
        ));
        warn("running; leaving the display and the state file alone");
        std::process::exit(1);
    }
    // No grace period: the run holds the lock through its own restore.
    if ctx.state_exists() {
        // The next run can win the freed lock first and write its own state;
        // act only on state this watchdog was started for.
        let owner = fsx::read_file(&ctx.paths.run).unwrap_or_default();
        let owner = owner.trim_end_matches('\n');
        if !run.is_empty() && !owner.is_empty() && owner != run {
            log(format!(
                "state belongs to run {owner}, not {run}; leaving it alone"
            ));
            std::process::exit(0);
        }
        warn("game exited without restoring; watchdog cleaning up");
        ctx.restore_now();
    } else {
        log("state already cleared, nothing to do");
    }
    std::process::exit(0)
}
