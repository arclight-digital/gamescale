//! The host half of a run: the lock, the state file, the display, the font and
//! cursor compensation, the watchdog and the keeper, and putting it all back.
//! A run on the host and the broker take the same steps; where a run hands off
//! to the game, the broker answers the sandbox instead.
//!
//! Restoring cannot be owned by anything that dies with the game, so
//! independent layers each suffice: this process restoring when the game
//! exits; a host-side watchdog blocking on an flock the game holds, which the
//! kernel releases however the game dies; and `--restore` at login. A fourth
//! layer, the keeper, runs only while the game does: mutter applies our layout
//! with the TEMPORARY method and puts the old scale back on its own after a
//! suspend/resume or a hotplug, and the keeper re-asserts it.

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::Ctx;
use crate::broker::{Conn, Ended};
use crate::fsx;
use crate::signals;
use crate::state::{Monitor, format_state, parse_state};
use crate::util::{awk_num, fmt_g, log, warn};

pub const IFACE_SCHEMA: &str = "org.gnome.desktop.interface";

pub fn get_setting(key: &str) -> String {
    Command::new("gsettings")
        .args(["get", IFACE_SCHEMA, key])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim_end_matches('\n')
                .replace('\'', "")
        })
        .unwrap_or_default()
}

pub fn set_setting(key: &str, value: &str) -> bool {
    Command::new("gsettings")
        .args(["set", IFACE_SCHEMA, key, value])
        .stdin(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

impl Ctx {
    pub fn detect(&self) -> Option<Vec<Monitor>> {
        let monitors = self.display.read().ok()?;
        if monitors.is_empty() {
            return None;
        }
        for m in &monitors {
            log(format!(
                "mutter: {} @ {} ({},{}) primary={}",
                m.conns,
                m.scale,
                m.x,
                m.y,
                if m.primary { "yes" } else { "no" }
            ));
        }
        Some(monitors)
    }

    pub fn state_exists(&self) -> bool {
        fsx::is_readable_file(&self.paths.state)
    }

    fn state_clear(&self) {
        let _ = std::fs::remove_file(&self.paths.state);
        let _ = std::fs::remove_file(&self.paths.run);
    }

    fn state_write(&self, text: &str, cursor: &str, run: &str, monitors: &[Monitor]) -> bool {
        self.paths.ensure_dir();
        fsx::write_file(&self.paths.run, format!("{run}\n").as_bytes()).is_ok()
            && fsx::write_file(
                &self.paths.state,
                format_state(text, cursor, monitors).as_bytes(),
            )
            .is_ok()
    }

    /// Drops saved monitors that aren't connected any more: an unplugged
    /// display would otherwise make the saved layout unreplayable forever.
    fn restore_survivors(&self, saved: &[Monitor]) -> bool {
        let Some(now) = self.detect() else {
            return false;
        };
        let present: Vec<&str> = now.iter().flat_map(|m| m.conns.split(',')).collect();
        let mut kept = Vec::new();
        for m in saved {
            // Per connector, not per record: a mirrored logical monitor lists
            // several, and a configuration is refused if ANY of them is absent.
            let conns: Vec<&str> = m
                .conns
                .split(',')
                .filter(|c| {
                    let here = present.contains(c);
                    if !here {
                        log(format!("dropping absent {c}"));
                    }
                    here
                })
                .collect();
            if !conns.is_empty() {
                kept.push(Monitor {
                    conns: conns.join(","),
                    ..m.clone()
                });
            }
        }
        if kept.is_empty() {
            return false;
        }
        if !kept.iter().any(|m| m.primary) {
            kept[0].primary = true;
        }
        // Repacked, not replayed: the saved coordinates assumed a monitor that
        // is no longer there, so they no longer tile.
        self.display.apply(&kept, true, false).is_ok()
    }

    /// Idempotent: safe from this process, the watchdog and the login unit, in
    /// any order or all at once.
    pub fn restore_now(&self) -> bool {
        if !self.state_exists() {
            return false;
        }
        let saved = fsx::read_file(&self.paths.state)
            .ok()
            .and_then(|b| parse_state(&b));
        let Some(saved) = saved else {
            warn(format!(
                "state at {} is malformed — refusing to replay it",
                self.paths.state.display()
            ));
            warn("recover by hand in Settings > Displays, or with gdctl if you");
            warn("have it:  gdctl set --logical-monitor --primary \\");
            warn("              --monitor <connector> --scale <scale>");
            return false;
        };
        log(format!(
            "restoring {} monitor(s) (text {}, cursor {})",
            saved.monitors.len(),
            saved.text_scale,
            saved.cursor_size
        ));
        // Before the display moves, not after: the keeper stands down on this
        // file, and a keeper still up when the scale changes reads the restore
        // as drift and undoes it.
        let _ = std::fs::remove_file(&self.paths.run);
        if self.display.apply(&saved.monitors, false, false).is_err() {
            log("saved layout was rejected; retrying with connected monitors only");
            if !self.restore_survivors(&saved.monitors) {
                warn("FAILED to restore display configuration — state kept for retry");
                return false;
            }
        }
        // A partial restore keeps the state: clearing it here would make the
        // compensated font size the next run's "original", compounding per
        // launch.
        let mut failed = false;
        if !saved.text_scale.is_empty() && !set_setting("text-scaling-factor", &saved.text_scale) {
            failed = true;
        }
        if !saved.cursor_size.is_empty() && !set_setting("cursor-size", &saved.cursor_size) {
            failed = true;
        }
        if failed {
            warn("restored scale but not font/cursor — state kept for retry");
            return false;
        }
        self.state_clear();
        true
    }
}

/// What a session was asked for: from the command line on the host, from the
/// request in the broker.
pub struct Ask {
    pub scale: String,
    pub no_font: bool,
    pub no_keep: bool,
    pub no_watch: bool,
}

/// Where the session hands off: the game itself, or the sandbox.
pub enum Side<'a> {
    Run(&'a [String]),
    Broker(Conn),
}

impl Side<'_> {
    /// Give up on scaling but still start the game.
    fn give_up(self, msg: &str) -> ! {
        warn(msg);
        self.hand_off(&format!("no {msg}"))
    }

    /// The game runs unscaled, or unchanged. The broker's "launch unmodified"
    /// is telling the sandbox so; an answered request is not a failed unit.
    fn hand_off(self, answer: &str) -> ! {
        match self {
            Side::Broker(conn) => {
                conn.reply(answer);
                std::process::exit(0)
            }
            Side::Run(argv) => crate::exec_game(argv),
        }
    }
}

fn run_id() -> String {
    // $$ alone repeats: a sandbox's PID namespace restarts low.
    let mut r = [0u16; 2];
    // SAFETY: getrandom fills a local buffer.
    unsafe { libc::getrandom(r.as_mut_ptr().cast(), 4, 0) };
    format!("{}-{}{}", std::process::id(), r[0] % 32768, r[1] % 32768)
}

fn feq(a: &str, b: &str) -> bool {
    (awk_num(a) - awk_num(b)).abs() < 1e-9
}

pub fn run(ctx: &Ctx, ask: &Ask, side: Side) -> ! {
    let run_id = run_id();

    // The lock comes first, before the state file is touched. It is the handle
    // the watchdog waits on and the guard against two runs fighting over one
    // display. The short wait absorbs a previous watchdog's restore. A run on
    // the host passes it to the game; the kernel holds the lock until every
    // process holding it is gone.
    ctx.paths.ensure_dir();
    let lock: OwnedFd = match fsx::open_lock(&ctx.paths.lock) {
        Ok(fd) if fsx::lock_within(&fd, Duration::from_secs(5)) => fd,
        _ => side.give_up(&format!(
            "another gamescale holds {}; launching unmodified rather than taking its display out from under it",
            ctx.paths.lock.display()
        )),
    };

    // Leftover state means something died without restoring. Put it back
    // before detecting, so 1x is never recorded as the "original".
    if ctx.state_exists() {
        warn("state left over from a previous run; restoring before starting");
        // restore_now also fails when the scale came back but the font did
        // not, and then the sizes in gsettings are a previous run's
        // COMPENSATED values, which must not be recorded as originals.
        if !ctx.restore_now() {
            side.give_up("leftover restore failed; not scaling, because the current font and cursor sizes may be a previous run's compensated values");
        }
    }

    let Some(monitors) = ctx.detect() else {
        side.give_up("could not determine monitor/scale")
    };

    // "Already done" means ALL of them: XWayland's factor only drops to 1 once
    // every logical monitor is at 1x.
    if monitors.iter().all(|m| feq(&m.scale, &ask.scale)) {
        log(format!(
            "every monitor already at {}, nothing to do",
            ask.scale
        ));
        drop(lock);
        side.hand_off("ok unchanged");
    }

    let primary = monitors.iter().position(|m| m.primary).unwrap_or(0);
    let orig_scale = monitors[primary].scale.clone();
    let orig_text = Some(get_setting("text-scaling-factor"))
        .filter(|s| !s.is_empty())
        .unwrap_or("1.0".into());
    let orig_cursor = Some(get_setting("cursor-size"))
        .filter(|s| !s.is_empty())
        .unwrap_or("24".into());

    // The one write whose failure would strand you: the display is about to
    // move, and this file is the only record of where it was.
    if !ctx.state_write(&orig_text, &orig_cursor, &run_id, &monitors) {
        side.give_up(&format!(
            "could not write {}; not scaling, because nothing would know how to put your display back",
            ctx.paths.state.display()
        ));
    }

    // The watchdog. The lock is already held, so there is no window in which
    // it could acquire it and restore immediately.
    if !ask.no_watch && ctx.can_watch {
        let started = Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet"])
            .arg(format!("--unit=gamescale-watchdog-{run_id}"))
            .arg(&ctx.host_self)
            .args(["--watchdog", &run_id])
            .stdin(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if started {
            log("watchdog started");
        } else {
            warn("could not start watchdog; falling back to trap-only");
        }
    }

    // From here a TERM restores, as the trap did.
    let sigfd = signals::catch().ok();

    let scaled: Vec<Monitor> = monitors.iter().map(|m| m.with_scale(&ask.scale)).collect();
    if let Err(e) = ctx.display.apply(&scaled, true, false) {
        let why = if e.code == 2 {
            format!(
                "mutter rejected the {}x layout for {} monitor(s); launching unmodified rather than risking your display arrangement",
                ask.scale,
                monitors.len()
            )
        } else {
            format!(
                "could not apply the {}x layout; launching unmodified",
                ask.scale
            )
        };
        warn(&why);
        signals::release();
        ctx.state_clear();
        drop(lock);
        side.hand_off(&format!("no {why}"));
    }

    // Poor man's fractional scaling: the desktop just lost the primary
    // monitor's scale worth of apparent size, so scale text and cursor to
    // match. Title bars and icons won't follow, a GNOME limitation. The
    // arithmetic is awk's, %.6g at every step, so the values match 2.x.
    if !ask.no_font {
        let ratio = fmt_g(awk_num(&orig_scale) / awk_num(&ask.scale), 6);
        let text = fmt_g(awk_num(&orig_text) * awk_num(&ratio), 6);
        // gsettings refuses anything above 3.0 outright.
        let text = if awk_num(&text) > 3.0 {
            "3".to_string()
        } else {
            text
        };
        set_setting("text-scaling-factor", &text);
        let c = awk_num(&fmt_g(awk_num(&orig_cursor) * awk_num(&ratio), 6));
        let cursor = (if c < 0.0 { c - 0.5 } else { c + 0.5 }).trunc() as i64;
        set_setting("cursor-size", &cursor.to_string());
        log(format!("compensated {ratio}x"));
    }

    // The keeper, and the only layer that acts while the game is still
    // running. Started last: everything before this is the layout it holds.
    // It stops when restore clears the run file.
    if !ask.no_keep {
        let scale = ask.scale.clone();
        let run_file = ctx.paths.run.clone();
        let id = run_id.clone();
        let display = crate::display::Display::from_env();
        std::thread::spawn(move || display.watch(&scale, &run_file, &id));
        log("keeper started");
    }

    // Let mutter settle before the game enumerates outputs.
    std::thread::sleep(Duration::from_secs(1));

    match side {
        Side::Broker(mut conn) => {
            let interrupted = |fd: Option<i32>| fd.is_some_and(|fd| !signals::drain(fd).is_empty());
            if interrupted(sigfd) {
                ctx.restore_now();
                std::process::exit(0);
            }
            conn.reply("ok scaled");
            // The game's lifetime is the connection's. The client says stop
            // when the game exits; EOF means it went away without saying,
            // however that happened.
            let ended = match sigfd {
                Some(fd) => conn.wait_stop(fd),
                None => conn.wait_stop(-1),
            };
            signals::release();
            if let Ended::Signal = ended {
                // The session is ending: put the display back and go.
                ctx.restore_now();
                std::process::exit(0);
            }
            // Gone already is restored: a --restore by hand, or the login unit.
            if !ctx.state_exists() || ctx.restore_now() {
                conn.reply("restored");
            } else {
                conn.reply("no restore failed; the state is kept, and gamescale --restore on the host retries it");
            }
            std::process::exit(0)
        }
        Side::Run(argv) => {
            let status = run_game(argv, &lock);
            // The lock is still ours through the restore, so the watchdog
            // only wakes once it is done.
            ctx.restore_now();
            drop(lock);
            std::process::exit(status)
        }
    }
}

/// The game, as a child holding the lock: the watchdog wakes only once every
/// holder is gone. A TERM or INT here waits for the game, as a shell's trap
/// does, and the restore follows.
fn run_game(argv: &[String], lock: &OwnedFd) -> i32 {
    let fd = lock.as_raw_fd();
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    // SAFETY: only fcntl between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            fsx::set_inheritable(fd)?;
            signals::restore_inherited()
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn(format!("{}: {}", argv[0], crate::strerror(&e)));
            return if e.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            };
        }
    };
    crate::wait_status(child.id() as libc::pid_t, None)
}
