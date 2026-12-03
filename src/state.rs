//! What lives in the state directory, and the parsers for it. Every file here
//! is untrusted input: the directory is writable by the sandboxed app being
//! launched, and restoring also runs on the host from the login unit. So each
//! format is parsed strictly, never sourced, and fails closed.

use std::path::{Path, PathBuf};

use crate::flags::{Entry, Launch, parse_entry};
use crate::fsx;
use crate::util::{
    is_connector, is_env_key, is_integer, is_number, is_signed_integer, is_token, shell_lines,
    split_comment, trim, warn,
};

pub struct Paths {
    pub dir: PathBuf,
    pub state: PathBuf,
    pub lock: PathBuf,
    /// The run token lives beside the state, not inside it: older copies parse
    /// the state format strictly, so a sibling file is invisible to them.
    pub run: PathBuf,
    pub games: PathBuf,
    pub lastrun_prefix: String,
}

impl Paths {
    pub fn new(home: &Path) -> Paths {
        let dir = home.join(".local/state/gamescale");
        Paths {
            state: dir.join("state"),
            lock: dir.join("lock"),
            run: dir.join("run"),
            games: dir.join("games.conf"),
            lastrun_prefix: format!("{}/lastrun-", dir.display()),
            dir,
        }
    }

    pub fn lastrun(&self, appid: &str) -> PathBuf {
        PathBuf::from(format!(
            "{}{}",
            self.lastrun_prefix,
            if appid.is_empty() { "cmdline" } else { appid }
        ))
    }

    pub fn ensure_dir(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
    }
}

/// One logical monitor, the shape the state file and the display program
/// share: `<connectors>;<scale>;<primary>;<x>;<y>;<transform>`. The scale is
/// kept as text, verbatim, so a fractional scale survives the round trip.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// Comma-separated: a mirrored logical monitor drives several.
    pub conns: String,
    pub scale: String,
    pub primary: bool,
    pub x: String,
    pub y: String,
    pub transform: String,
}

impl Monitor {
    pub fn record(&self) -> String {
        format!(
            "{};{};{};{};{};{}",
            self.conns,
            self.scale,
            if self.primary { "yes" } else { "no" },
            self.x,
            self.y,
            self.transform
        )
    }

    pub fn with_scale(&self, scale: &str) -> Monitor {
        Monitor {
            scale: scale.into(),
            ..self.clone()
        }
    }
}

pub const TRANSFORMS: &[&str] = &[
    "normal",
    "90",
    "180",
    "270",
    "flipped",
    "flipped-90",
    "flipped-180",
    "flipped-270",
];

/// One `monitor=` value. `seen` collects connectors across the whole file: a
/// connector may drive exactly one logical monitor, and a duplicate is a
/// configuration mutter always refuses, so replaying it would retry forever.
fn parse_monitor(value: &str, seen: &mut Vec<String>) -> Option<Monitor> {
    // `IFS=';' read -ra` drops one trailing empty field.
    let mut f: Vec<&str> = value.split(';').collect();
    if f.last() == Some(&"") {
        f.pop();
    }
    if f.len() != 6 {
        return None;
    }
    let mut conns: Vec<&str> = f[0].split(',').collect();
    if conns.last() == Some(&"") {
        conns.pop();
    }
    if conns.is_empty() {
        return None;
    }
    for c in conns {
        if !is_connector(c) || seen.iter().any(|s| s == c) {
            return None;
        }
        seen.push(c.into());
    }
    if !is_number(f[1])
        || !(f[2] == "yes" || f[2] == "no")
        || !is_signed_integer(f[3])
        || !is_signed_integer(f[4])
        || !TRANSFORMS.contains(&f[5])
    {
        return None;
    }
    Some(Monitor {
        conns: f[0].into(),
        scale: f[1].into(),
        primary: f[2] == "yes",
        x: f[3].into(),
        y: f[4].into(),
        transform: f[5].into(),
    })
}

#[derive(Debug, Default, PartialEq)]
pub struct Saved {
    pub monitors: Vec<Monitor>,
    pub text_scale: String,
    pub cursor_size: String,
}

/// The state file. Unknown keys and malformed values fail closed: a state we
/// don't fully understand is one we shouldn't replay onto a display.
pub fn parse_state(blob: &str) -> Option<Saved> {
    let mut saved = Saved::default();
    let mut seen = Vec::new();
    let lines = shell_lines(blob);
    if lines.is_empty() {
        return None;
    }
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        match key {
            "version" if value == "2" => {}
            "monitor" => saved.monitors.push(parse_monitor(value, &mut seen)?),
            "text_scale" if is_number(value) => saved.text_scale = value.into(),
            "cursor_size" if is_integer(value) => saved.cursor_size = value.into(),
            // Written by 1.4.0 only; accepted so its state files still
            // restore. The token lives in a sibling file now.
            "run" if is_token(value) => {}
            _ => return None,
        }
    }
    (!saved.monitors.is_empty()).then_some(saved)
}

pub fn format_state(text_scale: &str, cursor_size: &str, monitors: &[Monitor]) -> String {
    let mut s = format!("version=2\ntext_scale={text_scale}\ncursor_size={cursor_size}\n");
    for m in monitors {
        s.push_str(&format!("monitor={}\n", m.record()));
    }
    s
}

// ---------------------------------------------------------------------------
// games.conf: `<appid> = <item>[, <item>...]`, an item being flag letters
// (wnmxf) or a literal KEY=VAL. A malformed line is warned about by line
// number and skipped. An unknown but well-formed KEY=VAL is NOT malformed:
// that is the escape hatch for variables invented after this release.
// ---------------------------------------------------------------------------

pub struct GameLine {
    pub appid: String,
    pub entry: String,
    pub parsed: Entry,
}

/// Every well-formed line, warning about the rest. One parser for the launch
/// path, --status, --doctor and --set-game.
pub fn games_each(paths: &Path, mut warn_fn: impl FnMut(String)) -> Vec<GameLine> {
    let Ok(blob) = fsx::read_file(paths) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, raw) in shell_lines(&blob).into_iter().enumerate() {
        let n = i + 1;
        let line = trim(split_comment(raw).0);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((appid, entry)) = line.split_once('=') else {
            warn_fn(format!(
                "{}:{n}: no '=' in \"{line}\" — skipping",
                paths.display()
            ));
            continue;
        };
        let (appid, entry) = (trim(appid), trim(entry));
        if !is_integer(appid) {
            warn_fn(format!(
                "{}:{n}: \"{appid}\" is not an appid — skipping",
                paths.display()
            ));
            continue;
        }
        match parse_entry(entry) {
            Ok(parsed) => out.push(GameLine {
                appid: appid.into(),
                entry: entry.into(),
                parsed,
            }),
            Err(e) => warn_fn(format!("{}:{n}: {e} — skipping", paths.display())),
        }
    }
    out
}

/// Fills the launch from games.conf when the command line said nothing.
pub fn resolve_env(l: &mut Launch, games: &Path, appid: &str, quiet: bool) {
    if l.explicit || appid.is_empty() {
        return;
    }
    let lines = games_each(games, |m| {
        if !quiet {
            warn(m)
        }
    });
    for g in lines {
        if g.appid == appid {
            l.config_appid = g.appid.clone();
            l.config_entry = g.entry.clone();
            l.apply_entry(&g.parsed, "games.conf");
        }
    }
}

/// --set-game's rewrite: line-oriented rather than regenerated, so comments,
/// blank lines, alignment and other games' entries survive verbatim, including
/// lines this parser thinks are malformed. None when removing an absent entry.
pub fn set_game(old: &str, appid: &str, entry: Option<&str>, name: Option<&str>) -> Option<String> {
    let mut new = String::new();
    let mut replaced = false;
    for line in shell_lines(old) {
        let bare = trim(split_comment(line).0);
        if let Some((key, _)) = bare.split_once('=')
            && trim(key) == appid
        {
            replaced = true;
            let Some(entry) = entry else { continue };
            // Keep whatever comment was on the line, usually the name.
            let comment = split_comment(line)
                .1
                .map(|c| format!("  #{c}"))
                .unwrap_or_default();
            new.push_str(&format!("{appid} = {entry}{comment}\n"));
            continue;
        }
        new.push_str(line);
        new.push('\n');
    }
    if !replaced {
        let entry = entry?;
        let name = name.map(|n| format!("  # {n}")).unwrap_or_default();
        new.push_str(&format!("{appid} = {entry}{name}\n"));
    }
    Some(new)
}

// ---------------------------------------------------------------------------
// The last-run record, one per appid. Informational only: it exists so
// --status can say what that launch actually exported.
// ---------------------------------------------------------------------------

pub fn format_lastrun(timestamp: &str, l: &Launch) -> String {
    let mut s = format!("timestamp={timestamp}\nsource={}\n", l.env_source());
    for e in &l.env {
        s.push_str(&format!("env={}={}\n", e.key, e.val));
    }
    s
}

pub struct LastRun {
    pub timestamp: String,
    pub source: String,
    pub env: Vec<String>,
}

/// A known key with a malformed value fails; unknown keys are ignored.
pub fn parse_lastrun(blob: &str) -> Option<LastRun> {
    let mut lr = LastRun {
        timestamp: String::new(),
        source: String::new(),
        env: Vec::new(),
    };
    let lines = shell_lines(blob);
    if lines.is_empty() {
        return None;
    }
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        match key {
            "timestamp" => {
                if value.is_empty()
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b"T:Z-".contains(&b))
                {
                    return None;
                }
                lr.timestamp = value.into();
            }
            "source" => {
                if !["flags", "games.conf", "none"].contains(&value) {
                    return None;
                }
                lr.source = value.into();
            }
            "env" => {
                let (k, _) = value.split_once('=')?;
                if !is_env_key(k) {
                    return None;
                }
                lr.env.push(value.into());
            }
            _ => {}
        }
    }
    (!lr.source.is_empty()).then_some(lr)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "version=2\ntext_scale=1.0\ncursor_size=24\n\
        monitor=eDP-1;1.3333333730697632;yes;0;0;normal\n\
        monitor=HDMI-A-1,DP-2;1;no;-1920;0;flipped-90\n";

    #[test]
    fn state_round_trip() {
        let s = parse_state(GOOD).unwrap();
        assert_eq!(s.monitors.len(), 2);
        assert_eq!(
            format_state(&s.text_scale, &s.cursor_size, &s.monitors),
            GOOD
        );
    }

    #[test]
    fn state_fails_closed() {
        for bad in [
            "",
            "version=3\nmonitor=eDP-1;1;yes;0;0;normal",
            "monitor=eDP-1;1;yes;0;0;sideways",
            "monitor=eDP-1;1;maybe;0;0;normal",
            "monitor=eDP 1;1;yes;0;0;normal",
            "monitor=eDP-1;1;yes;0;0;normal\nmonitor=eDP-1;1;no;0;0;normal",
            "monitor=eDP-1;-1;yes;0;0;normal",
            "monitor=eDP-1;1;yes;0;0",
            "monitor=eDP-1;1;yes;0;0;normal\nextra=1",
            "monitor=eDP-1;1;yes;0;0;normal\nnokey",
            "text_scale=1.0",
            "monitor=eDP-1;1;yes;0;0;normal\ncursor_size=24px",
            "monitor=eDP-1;1;yes;0;0;normal\nrun=a b",
        ] {
            assert_eq!(parse_state(bad), None, "{bad:?}");
        }
        assert!(parse_state("monitor=eDP-1;1;yes;0;0;normal\nrun=123-45").is_some());
    }

    #[test]
    fn set_game_keeps_everything_else() {
        let old = "# mine\n620 = w   # Portal 2\n\n  junk line\n1 = x\n";
        assert_eq!(
            set_game(old, "620", Some("m"), None).unwrap(),
            "# mine\n620 = m  # Portal 2\n\n  junk line\n1 = x\n"
        );
        assert_eq!(
            set_game(old, "620", None, None).unwrap(),
            "# mine\n\n  junk line\n1 = x\n"
        );
        assert_eq!(set_game(old, "9", None, None), None);
        assert_eq!(
            set_game("", "9", Some("w"), Some("Game")).unwrap(),
            "9 = w  # Game\n"
        );
    }

    #[test]
    fn lastrun() {
        let lr =
            parse_lastrun("timestamp=2026-01-01T00:00:00Z\nsource=flags\nenv=A=1\nwhat=ever\n")
                .unwrap();
        assert_eq!((lr.source.as_str(), lr.env.len()), ("flags", 1));
        assert!(parse_lastrun("source=other").is_none());
        assert!(parse_lastrun("timestamp=now\nsource=flags").is_none());
        assert!(parse_lastrun("env=1=2\nsource=flags").is_none());
    }
}
