//! --status and --doctor, and resolving a game's name for them.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::client::{self, Via};
use crate::flags::{LETTER_EXPANDS, Launch};
use crate::fsx;
use crate::session::get_setting;
use crate::state::{self, games_each};
use crate::util::{is_integer, on_path};
use crate::{Ctx, VERSION};

// ---------------------------------------------------------------------------
// Game names, a nicety and never a requirement. appmanifest_<appid>.acf is
// Valve's and is opened read-only; failure to resolve a name is silent.
// ---------------------------------------------------------------------------

/// The 4th field of `"`-separated text, on the first line starting with
/// `prefix`: what `awk -F'"' '/^prefix/ { print $4 }'` would print.
fn vdf_values(text: &str, prefix: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.starts_with(prefix))
        .filter_map(|l| l.split('"').nth(3).map(String::from))
        .collect()
}

/// The steamapps directories to look in: the Flatpak path, the native path,
/// and whatever libraryfolders.vdf names.
fn steamapps_dirs(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in [
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
    ] {
        out.push(base.join("steamapps"));
        if let Ok(text) = fsx::read_file(&base.join("steamapps/libraryfolders.vdf")) {
            for dir in vdf_values(&text, "\t\t\"path\"") {
                if !dir.is_empty() {
                    out.push(PathBuf::from(dir).join("steamapps"));
                }
            }
        }
    }
    out
}

pub fn game_name(home: &Path, appid: &str) -> Option<String> {
    if !is_integer(appid) {
        return None;
    }
    steamapps_dirs(home).into_iter().find_map(|dir| {
        let text = fsx::read_file(&dir.join(format!("appmanifest_{appid}.acf"))).ok()?;
        vdf_values(&text, "\t\"name\"")
            .into_iter()
            .next()
            .filter(|n| !n.is_empty())
    })
}

fn via_label(via: &Via) -> &'static str {
    match via {
        Via::Socket(_) => "broker",
        Via::Spawn(_) => "flatpak-spawn",
    }
}

// ---------------------------------------------------------------------------
// --status
// ---------------------------------------------------------------------------

pub fn status(ctx: &Ctx, launch: &mut Launch, appid_arg: &str) -> ! {
    let mut rc = 0;
    if !appid_arg.is_empty() && !is_integer(appid_arg) {
        crate::util::warn(format!("--status takes an appid, not \"{appid_arg}\""));
        std::process::exit(2);
    }
    println!("version:      {VERSION}");
    println!(
        "sandboxed:    {}",
        if ctx.in_flatpak { "yes" } else { "no" }
    );
    if let Some(via) = &ctx.via {
        match client::ping(via) {
            Ok(pong) => println!(
                "host access:  {} (gamescale {})",
                via_label(via),
                &pong[5..]
            ),
            Err(why) => {
                println!("host access:  {} NOT ANSWERING ({why})", via_label(via));
                rc = 1;
            }
        }
        println!("state dir:    {}", ctx.paths.dir.display());
        println!("display:      checked on the host (gamescale --status outside the sandbox)");
    } else if !ctx.missing.is_empty() {
        println!("host access:  MISSING {}", ctx.missing.join(" "));
        std::process::exit(1);
    } else {
        println!("host access:  ok");
        println!(
            "watchdog:     {}",
            if ctx.can_watch {
                "available"
            } else {
                "UNAVAILABLE"
            }
        );
        println!("state dir:    {}", ctx.paths.dir.display());
        match ctx.detect() {
            Some(monitors) => {
                for m in monitors {
                    println!(
                        "monitor:      {:<12} scale {:<20} {}{}",
                        m.conns,
                        m.scale,
                        format_args!("at ({},{})", m.x, m.y),
                        if m.primary { " primary" } else { "" }
                    );
                }
            }
            None => {
                println!("monitor:      DETECTION FAILED");
                rc = 1;
            }
        }
        println!("text scaling: {}", get_setting("text-scaling-factor"));
        println!("cursor size:  {}", get_setting("cursor-size"));
    }
    if ctx.state_exists() {
        println!("stale state:  yes — run --restore");
    }

    if fsx::access(&ctx.paths.games, libc::R_OK) {
        println!();
        println!("games.conf:   {}", ctx.paths.games.display());
        for g in games_each(&ctx.paths.games, crate::util::warn) {
            let name = game_name(&ctx.home, &g.appid).unwrap_or_else(|| "-".into());
            println!("  {:<10} {:<32} {}", g.appid, name, g.entry);
        }
    }

    // The per-game view: what this appid would get, and what it got last time.
    let view = if appid_arg.is_empty() {
        std::env::var("SteamAppId").unwrap_or_default()
    } else {
        appid_arg.into()
    };
    if !view.is_empty() {
        // Second parse of the same file; the table above already reported its
        // complaints by line number, so they are silenced here.
        state::resolve_env(launch, &ctx.paths.games, &view, true);
        println!();
        println!(
            "game:         {view} {}",
            game_name(&ctx.home, &view).unwrap_or_else(|| "(name not resolved)".into())
        );
        println!(
            "entry:        {}",
            if launch.config_entry.is_empty() {
                "none"
            } else {
                &launch.config_entry
            }
        );
        println!(
            "no-scale:     {}",
            if launch.no_scale {
                "yes — env only"
            } else {
                "no"
            }
        );
        println!(
            "no-font:      {}",
            if launch.no_font { "yes" } else { "no" }
        );
        if launch.env.is_empty() {
            println!("exports:      none");
        } else {
            for e in &launch.env {
                println!(
                    "export:       {}={} ({})",
                    e.key,
                    e.val,
                    launch.src_echo(&e.src)
                );
            }
        }
        let file = ctx.paths.lastrun(&view);
        match fsx::read_file(&file)
            .ok()
            .and_then(|b| state::parse_lastrun(&b))
        {
            Some(lr) => {
                println!("last run:     {} (from {})", lr.timestamp, lr.source);
                for pair in lr.env {
                    println!("last export:  {pair}");
                }
            }
            None if file.exists() => {
                println!("last run:     record present but not understood — ignoring it")
            }
            None => println!("last run:     no record"),
        }
    }
    std::process::exit(rc)
}

// ---------------------------------------------------------------------------
// --doctor
// ---------------------------------------------------------------------------

struct Doc {
    bad: usize,
}

impl Doc {
    fn ok(&self, s: &str) {
        println!("  \x1b[32m✓\x1b[0m {s}");
    }
    fn bad(&mut self, s: &str) {
        println!("  \x1b[31m✗\x1b[0m {s}");
        self.bad += 1;
    }
    /// A second line about the SAME failure; must not touch the count.
    fn more(&self, s: &str) {
        println!("    {s}");
    }
    /// Worth knowing but not a broken install; never touches the count.
    fn huh(&self, s: &str) {
        println!("  \x1b[33m!\x1b[0m {s}");
    }
}

fn host_ok(path: &Path) -> bool {
    path.exists()
}

fn uname_r() -> String {
    Command::new("uname")
        .arg("-r")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn doctor(ctx: &Ctx) -> ! {
    let mut d = Doc { bad: 0 };
    println!("gamescale {VERSION} doctor");
    println!();

    match &ctx.via {
        Some(Via::Socket(_)) => {
            d.ok("running sandboxed, reaching the host through the gamescale broker")
        }
        Some(Via::Spawn(_)) => {
            d.ok("running sandboxed, reaching the host through flatpak-spawn");
            d.huh(&format!(
                "no gamescale broker at {}; using flatpak-spawn,",
                ctx.broker_sock.display()
            ));
            d.more("which needs --talk-name=org.freedesktop.Flatpak: the launcher can run");
            d.more("anything on the host. gamescale --install-unit on the host adds the broker");
        }
        None => d.ok("running on the host"),
    }

    if let Some(via) = &ctx.via {
        let what = via_label(via);
        match client::ping(via) {
            Ok(pong) if pong == format!("pong {VERSION}") => {
                d.ok(&format!("{what} answers (gamescale {})", &pong[5..]))
            }
            // Not a failure: the protocol is versioned, and an OS image's
            // broker and a home copy on the sandbox PATH can differ a while.
            Ok(pong) => d.huh(&format!(
                "{what} runs gamescale {}, this is {VERSION}",
                &pong[5..]
            )),
            Err(why) => {
                d.bad(&format!("{what} not answering ({why})"));
                match via {
                    Via::Socket(p) => d.more(&format!(
                        "at {}; on the host: systemctl --user restart gamescale-broker.socket",
                        p.display()
                    )),
                    Via::Spawn(_) => {
                        d.more("no broker socket, and flatpak-spawn could not start one: it needs");
                        d.more(
                            "--talk-name=org.freedesktop.Flatpak. Better: gamescale --install-unit",
                        );
                        d.more("on the host adds the broker, and the launcher needs no grant");
                    }
                }
            }
        }
    } else if ctx.missing.is_empty() {
        d.ok("gsettings reachable");
    } else {
        d.bad(&format!("missing: {}", ctx.missing.join(" ")));
    }

    ctx.paths.ensure_dir();
    let probe = ctx.paths.dir.join(".probe");
    if std::fs::write(&probe, "").is_ok() && std::fs::remove_file(&probe).is_ok() {
        d.ok(&format!("state dir writable: {}", ctx.paths.dir.display()));
    } else {
        d.bad(&format!(
            "state dir NOT writable: {}  →  needs --filesystem=...:create",
            ctx.paths.dir.display()
        ));
    }
    if ctx.via.is_none() {
        if ctx.can_watch {
            d.ok("watchdog available (systemd-run)");
        } else {
            d.bad("watchdog unavailable — fewer restore layers");
        }
    }

    // On the host: is there a broker for the launchers to use? Never a
    // failure, since a host-only setup does not need one.
    if !ctx.in_flatpak {
        use std::os::unix::fs::FileTypeExt;
        let is_sock = ctx
            .broker_sock
            .metadata()
            .map(|m| m.file_type().is_socket())
            .unwrap_or(false);
        if !is_sock {
            d.huh("no broker for Flatpak launchers (gamescale --install-unit adds it)");
        } else {
            match client::ping(&Via::Socket(ctx.broker_sock.clone())) {
                Ok(p) if p == format!("pong {VERSION}") => {
                    d.ok("broker listening for Flatpak launchers")
                }
                Ok(p) => {
                    d.huh(&format!(
                        "the broker runs gamescale {}, this is {VERSION}",
                        &p[5..]
                    ));
                    d.more("its unit points at another copy: systemctl --user cat gamescale-broker@.service");
                }
                Err(why) => {
                    d.bad(&format!("broker socket present but not answering ({why})"));
                    d.more("systemctl --user restart gamescale-broker.socket");
                }
            }
        }
    }

    // Bare-name invocation rides on an --env=PATH override, which REPLACES
    // the sandbox PATH: a Steam update adding a directory would be dropped.
    if ctx.in_flatpak {
        let name = std::env::args().next().unwrap_or_default();
        let name = name.rsplit('/').next().unwrap_or("gamescale");
        let on = on_path(name).and_then(|p| std::fs::canonicalize(p).ok());
        if on.as_deref() == Some(ctx.self_path.as_path()) {
            d.ok("on the sandbox PATH — 'gamescale %command%' works");
        } else {
            let dir = ctx
                .self_path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            d.bad(&format!(
                "{dir} not on sandbox PATH  →  needs --env=PATH=...:$HOME/.local/bin"
            ));
        }
        let path = std::env::var("PATH").unwrap_or_default();
        for dir in ["/app/bin", "/app/utils/bin", "/usr/bin"] {
            if !path.split(':').any(|p| p == dir) {
                d.bad(&format!(
                    "sandbox PATH lost {dir} — stale --env=PATH override, re-apply it"
                ));
            }
        }
    }

    if ctx.via.is_some() {
        d.huh("the display, mutter and the extension are checked on the host:");
        d.more("run gamescale --doctor in a terminal outside the sandbox");
    } else if let Some(monitors) = ctx.detect() {
        for m in &monitors {
            d.ok(&format!(
                "detected {} @ {}{}",
                m.conns,
                m.scale,
                if m.primary { " (primary)" } else { "" }
            ));
        }
        // Ask mutter whether the configuration this would apply is
        // acceptable: the only check that exercises the arithmetic.
        let scale = std::env::var("GAMESCALE_SCALE").unwrap_or_else(|_| "1".into());
        let records: Vec<_> = monitors.iter().map(|m| m.with_scale(&scale)).collect();
        if ctx.display.apply(&records, true, true).is_ok() {
            d.ok(&format!(
                "the {scale}x layout for {} monitor(s) verifies",
                monitors.len()
            ));
        } else {
            d.bad(&format!(
                "mutter rejects the {scale}x layout for {} monitor(s)",
                monitors.len()
            ));
            d.more("games will launch unmodified rather than risk your layout");
        }
    } else {
        d.bad("detection failed");
    }

    if ctx.state_exists() {
        d.bad("stale state present — run --restore");
    } else {
        d.ok("no stale state");
    }

    // ntsync: -n exports PROTON_USE_NTSYNC=1 whatever the kernel thinks, and
    // Proton then ignores it in silence.
    let ntsync = PathBuf::from(
        std::env::var("GAMESCALE_NTSYNC_DEV").unwrap_or_else(|_| "/dev/ntsync".into()),
    );
    let kver = uname_r();
    let mut parts = kver.split('.');
    let kmaj = parts.next().unwrap_or("");
    let kmin = parts.next().unwrap_or("");
    if !host_ok(&ntsync) {
        d.huh(&format!(
            "{} absent — -n exports the variable, Proton ignores it",
            ntsync.display()
        ));
        d.more("needs a kernel with ntsync built and the module loaded");
    } else if !is_integer(kmaj) || !is_integer(kmin) {
        d.huh(&format!(
            "{} present; could not read a kernel version to check",
            ntsync.display()
        ));
    } else if kmaj.parse::<u32>().unwrap_or(0) < 6
        || (kmaj == "6" && kmin.parse::<u32>().unwrap_or(0) < 14)
    {
        d.huh(&format!(
            "{} present but kernel {kver} is below 6.14",
            ntsync.display()
        ));
        d.more("the pre-6.14 interface is not the one Proton uses");
    } else {
        // "The kernel side is fine", not "-n works": on stock Proton the
        // variable -n sets is read by nothing.
        d.ok(&format!(
            "ntsync usable by the kernel ({}, kernel {kver})",
            ntsync.display()
        ));
    }
    // wayland: winewayland falls back to XWayland silently.
    d.huh("-w cannot be checked from here: Proton falls back to XWayland silently");
    d.more("and a wayland game has the SAME resolution problem");
    d.more("confirm with: flatpak run --command=xlsclients com.valvesoftware.Steam");
    println!("    shorthand expansions (aliases of -e; see --help):");
    for (letter, expands) in LETTER_EXPANDS {
        println!("      -{letter}  {expands}");
    }
    d.more("on stock Valve Proton -w and -n are inert; if a letter does nothing,");
    d.more("use -e with the name your build documents");

    // games.conf, through the same parser the launch path uses.
    if fsx::access(&ctx.paths.games, libc::R_OK) {
        let mut warnings = Vec::new();
        let seen = games_each(&ctx.paths.games, |w| warnings.push(w)).len();
        if !warnings.is_empty() {
            d.bad("games.conf has lines that will be skipped:");
            for w in warnings {
                d.more(&w);
            }
        } else {
            d.ok(&format!(
                "games.conf parses ({seen} entr{})",
                if seen == 1 { "y" } else { "ies" }
            ));
        }
    } else {
        d.ok("no games.conf (per-game defaults unused)");
    }

    // Never a failure: restoring works without the extension, and doctor's
    // exit status gates the installer.
    let ext_root = std::env::var_os("GAMESCALE_EXT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.home.join(".local/share/gnome-shell/extensions"));
    let sys_root = std::env::var_os("GAMESCALE_SYS_EXT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/share/gnome-shell/extensions".into());
    let uuid = "gamescale@arclight.digital";
    let uuid_v1 = "gamescale@proto-cool.github.io";
    let home_ext = ext_root.join(uuid).is_dir();
    let sys_ext = sys_root.join(uuid).is_dir();
    if ctx.via.is_some() {
        // The shell's extensions are not visible from the sandbox.
    } else if home_ext || sys_ext {
        // "The list says no" and "there was no list" are different facts.
        let listed = Command::new("gsettings")
            .args(["get", "org.gnome.shell", "enabled-extensions"])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        match listed {
            None => {
                d.huh("indicator extension installed; cannot tell whether it is enabled");
                d.more("no org.gnome.shell schema reachable from here");
            }
            Some(l) if l.contains(&format!("'{uuid}'")) => {
                d.ok("indicator extension installed and enabled")
            }
            Some(_) => {
                d.huh("indicator extension installed but not enabled");
                d.more(&format!(
                    "gnome-extensions enable {uuid}  (takes effect at next login)"
                ));
            }
        }
    } else {
        d.huh("no indicator extension (optional; install.sh from a checkout adds it)");
    }
    if ctx.via.is_none() && home_ext && sys_ext {
        d.huh("a home install is overriding the one your system provides");
        d.more("install.sh --uninstall removes it and goes back to the system copy");
    }
    if ctx.via.is_none() && ext_root.join(uuid_v1).is_dir() {
        d.huh("the v1 extension is still installed and will not be updated");
        d.more("it draws a second indicator against the same state file");
        d.more("re-run install.sh from a checkout to replace it, or remove it with:");
        d.more(&format!("  rm -rf {}", ext_root.join(uuid_v1).display()));
    }

    if d.bad > 0 {
        println!();
        if ctx.self_path.starts_with(&ctx.home) {
            println!(
                "  {} check(s) failed. The installer is idempotent — re-running it",
                d.bad
            );
            println!("  fixes everything above except a stale state file:");
            println!(
                "    curl -fsSL https://github.com/arclight-digital/gamescale/releases/latest/download/install.sh | sh"
            );
        } else {
            println!(
                "  {} check(s) failed. This gamescale came with your system,",
                d.bad
            );
            println!("  so a home install would only hide it — report these to its packager.");
        }
        std::process::exit(1);
    }
    std::process::exit(0)
}
