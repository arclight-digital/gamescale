//! Run-mode flags, the expansion table, and games.conf entries. Flags and
//! games.conf fill the same `Launch`; any flag at all turns the lookup off.

use crate::util::{is_env_key, warn};

/// The expansion table: the only place a variable name is written down, read
/// by the flag parser, the games.conf parser, --doctor and --status. These
/// names rot (Proton renames variables and flips defaults), and when a row
/// goes stale the user's recovery is `-e CORRECT_NAME=1`, no release needed,
/// which is why the letters are defined as -e aliases rather than features.
pub const LETTER_EXPANDS: &[(char, &str)] = &[
    // GE-Proton and proton-cachyos ship winewayland.drv and honour this; stock
    // Valve Proton ships no wayland driver, so there -w changes nothing.
    ('w', "PROTON_ENABLE_WAYLAND=1"),
    // Inert on stock Proton 11: ntsync is on by default there and only
    // PROTON_NO_NTSYNC exists. Kept as the enabling spelling older Proton and
    // the GE builds take.
    ('n', "PROTON_USE_NTSYNC=1"),
    // MangoHud's own switch, works on every build.
    ('m', "MANGOHUD=1"),
];

pub fn letter_env(letter: char) -> Option<&'static str> {
    LETTER_EXPANDS
        .iter()
        .find(|(l, _)| *l == letter)
        .map(|(_, e)| *e)
}

pub fn is_letter(c: char) -> bool {
    matches!(c, 'w' | 'n' | 'm' | 'x' | 'f')
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvSet {
    pub key: String,
    pub val: String,
    /// The flag or file that asked for it: every export is echoed with it.
    pub src: String,
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub scale: String,
    pub no_scale: bool,
    pub no_font: bool,
    pub no_watch: bool,
    pub no_keep: bool,
    /// Any flag at all, not the individual flags, turns the lookup off.
    pub explicit: bool,
    pub saw_scale_opt: bool,
    pub usage_error: bool,
    pub env: Vec<EnvSet>,
    /// The appid games.conf matched, for `games.conf:<appid>` in the echo.
    pub config_appid: String,
    pub config_entry: String,
}

impl Launch {
    pub fn from_env() -> Launch {
        let on = |k: &str| std::env::var(k).as_deref() == Ok("1");
        Launch {
            scale: std::env::var("GAMESCALE_SCALE").unwrap_or_else(|_| "1".into()),
            no_scale: false,
            no_font: on("GAMESCALE_NO_FONT"),
            no_watch: on("GAMESCALE_NO_WATCH"),
            no_keep: on("GAMESCALE_NO_KEEP"),
            explicit: false,
            saw_scale_opt: false,
            usage_error: false,
            env: Vec::new(),
            config_appid: String::new(),
            config_entry: String::new(),
        }
    }

    /// Records KEY=VAL from SRC. Last writer wins.
    pub fn add_env(&mut self, pair: &str, src: &str) -> bool {
        let key = pair.split('=').next().unwrap_or("");
        if !pair.contains('=') || !is_env_key(key) {
            // A usage error, and usage errors do not fail a game launch.
            warn(format!("not a valid KEY=VAL assignment: {pair}"));
            self.usage_error = true;
            return false;
        }
        let val = &pair[key.len() + 1..];
        if let Some(e) = self.env.iter_mut().find(|e| e.key == key) {
            e.val = val.into();
            e.src = src.into();
        } else {
            self.env.push(EnvSet {
                key: key.into(),
                val: val.into(),
                src: src.into(),
            });
        }
        true
    }

    pub fn apply_letter(&mut self, letter: char, src: &str) {
        match letter {
            'x' => self.no_scale = true,
            'f' => {
                self.no_font = true;
                self.saw_scale_opt = true;
            }
            l => {
                if let Some(pair) = letter_env(l) {
                    self.add_env(pair, src);
                }
            }
        }
    }

    pub fn apply_entry(&mut self, entry: &Entry, src: &str) {
        for l in entry.letters.chars() {
            self.apply_letter(l, src);
        }
        for pair in &entry.pairs {
            self.add_env(pair, src);
        }
    }

    pub fn env_source(&self) -> &'static str {
        if self.explicit {
            "flags"
        } else if !self.config_appid.is_empty() {
            "games.conf"
        } else {
            "none"
        }
    }

    pub fn src_echo(&self, src: &str) -> String {
        if src == "games.conf" {
            format!("games.conf:{}", self.config_appid)
        } else {
            src.into()
        }
    }

    pub fn src_warn(&self, src: &str) -> String {
        if src == "games.conf" {
            format!("games.conf({})", self.config_appid)
        } else {
            src.into()
        }
    }
}

/// How many arguments the flags took, or None for an unknown flag: we can't
/// know whether it takes a value, so we can't know which argument is the game.
pub fn parse_flags(l: &mut Launch, args: &[String]) -> Option<usize> {
    let mut n = 0;
    while n < args.len() {
        let arg = args[n].as_str();
        match arg {
            "--" => return Some(n + 1),
            "--no-scale" => {
                l.no_scale = true;
                l.explicit = true;
            }
            "--no-font" => {
                l.no_font = true;
                l.saw_scale_opt = true;
                l.explicit = true;
            }
            "--scale" => {
                l.saw_scale_opt = true;
                l.explicit = true;
                if n + 1 < args.len() {
                    l.scale = args[n + 1].clone();
                    n += 1;
                } else {
                    warn("--scale needs a value");
                    l.usage_error = true;
                }
            }
            "--env-wayland" | "--env-ntsync" | "--env-mangohud" => {
                let letter = match arg {
                    "--env-wayland" => 'w',
                    "--env-ntsync" => 'n',
                    _ => 'm',
                };
                l.apply_letter(letter, arg);
                l.explicit = true;
            }
            "--env" => {
                l.explicit = true;
                if n + 1 < args.len() {
                    let pair = args[n + 1].clone();
                    l.add_env(&pair, "--env");
                    n += 1;
                } else {
                    warn("--env needs KEY=VAL");
                    l.usage_error = true;
                }
            }
            _ if arg.starts_with("--scale=") => {
                l.scale = arg["--scale=".len()..].into();
                l.saw_scale_opt = true;
                l.explicit = true;
            }
            _ if arg.starts_with("--env=") => {
                l.add_env(&arg["--env=".len()..], "--env");
                l.explicit = true;
            }
            // A long flag we don't know is a typo, not a game.
            _ if arg.starts_with("--") => {
                warn(format!("unknown option: {arg}"));
                warn("try --help");
                return None;
            }
            // A short cluster: -wn is -w -n, and the two value-taking letters
            // take the rest of the cluster or the next argument, so -s1.5,
            // -s 1.5, -ws1.5 and -e FOO=1 all parse. A lone "-" is a command.
            _ if arg.len() > 1 && arg.starts_with('-') => {
                let letters: Vec<char> = arg[1..].chars().collect();
                let mut i = 0;
                while i < letters.len() {
                    let ch = letters[i];
                    l.explicit = true;
                    match ch {
                        's' | 'e' => {
                            let mut value: String = letters[i + 1..].iter().collect();
                            if value.is_empty() {
                                if n + 1 < args.len() {
                                    value = args[n + 1].clone();
                                    n += 1;
                                } else {
                                    warn(format!("-{ch} needs a value"));
                                    l.usage_error = true;
                                    break;
                                }
                            }
                            if ch == 's' {
                                l.scale = value;
                                l.saw_scale_opt = true;
                            } else {
                                l.add_env(&value, "-e");
                            }
                            i = letters.len();
                            continue;
                        }
                        c if is_letter(c) => l.apply_letter(c, &format!("-{c}")),
                        c => {
                            warn(format!("unknown option: -{c}"));
                            warn("try --help");
                            return None;
                        }
                    }
                    i += 1;
                }
            }
            // The first non-flag argument is the command.
            _ => return Some(n),
        }
        n += 1;
    }
    Some(n)
}

/// A games.conf entry, validated as a whole before any of it applies: a line
/// whose third item is bad must not half-apply its first two.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub letters: String,
    pub pairs: Vec<String>,
}

pub fn parse_entry(entry: &str) -> Result<Entry, String> {
    let mut e = Entry::default();
    // `IFS=, read -ra` drops one trailing empty field, so "w," is just "w".
    let mut items: Vec<&str> = entry.split(',').collect();
    if items.last() == Some(&"") {
        items.pop();
    }
    for item in items {
        let item = crate::util::trim(item);
        if item.is_empty() {
            return Err("empty item".into());
        }
        if let Some((key, _)) = item.split_once('=') {
            if !is_env_key(key) {
                return Err(format!("not a valid variable name: {key}"));
            }
            e.pairs.push(item.into());
        } else {
            for ch in item.chars() {
                if !is_letter(ch) {
                    return Err(format!("unknown flag letter: {ch}"));
                }
                e.letters.push(ch);
            }
        }
    }
    if e.letters.is_empty() && e.pairs.is_empty() {
        return Err("empty entry".into());
    }
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> (Launch, Option<usize>) {
        let mut l = Launch::from_env();
        l.scale = "1".into();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let n = parse_flags(&mut l, &args);
        (l, n)
    }

    #[test]
    fn clusters_and_values() {
        let (l, n) = parse(&["-wn", "-s1.5", "game"]);
        assert_eq!(n, Some(2));
        assert_eq!(l.scale, "1.5");
        assert_eq!(l.env.len(), 2);
        let (l, n) = parse(&["-ws", "2", "--", "-x"]);
        assert_eq!((n, l.scale.as_str()), (Some(3), "2"));
        let (l, n) = parse(&["-e", "A=1", "-eB=2", "g"]);
        assert_eq!(n, Some(3));
        assert_eq!(
            l.env.iter().map(|e| e.src.as_str()).collect::<Vec<_>>(),
            ["-e", "-e"]
        );
        let (_, n) = parse(&["-q", "g"]);
        assert_eq!(n, None);
        let (_, n) = parse(&["--nope", "g"]);
        assert_eq!(n, None);
        let (l, n) = parse(&["-", "x"]);
        assert_eq!((n, l.explicit), (Some(0), false));
        let (l, _) = parse(&["-s"]);
        assert!(l.usage_error);
        let (l, _) = parse(&["-e", "1A=2", "g"]);
        assert!(l.usage_error);
    }

    #[test]
    fn last_writer_wins() {
        let (l, _) = parse(&["-m", "-e", "MANGOHUD=0", "g"]);
        assert_eq!(
            l.env,
            vec![EnvSet {
                key: "MANGOHUD".into(),
                val: "0".into(),
                src: "-e".into()
            }]
        );
    }

    #[test]
    fn entries() {
        assert_eq!(parse_entry("wn").unwrap().letters, "wn");
        assert_eq!(
            parse_entry(" w , MANGOHUD=1").unwrap().pairs,
            vec!["MANGOHUD=1"]
        );
        assert_eq!(parse_entry("A=b=c").unwrap().pairs, vec!["A=b=c"]);
        assert_eq!(parse_entry("w,").unwrap().letters, "w");
        assert_eq!(parse_entry("w,,n").unwrap_err(), "empty item");
        assert_eq!(parse_entry("q").unwrap_err(), "unknown flag letter: q");
        assert_eq!(
            parse_entry("1A=2").unwrap_err(),
            "not a valid variable name: 1A"
        );
        assert_eq!(parse_entry("").unwrap_err(), "empty entry");
    }
}
