//! Small shared pieces: the shape checks every input goes through, logging,
//! and the two number formats the state file and gsettings depend on.

use std::time::{SystemTime, UNIX_EPOCH};

/// A line on stderr. Never fails: a launcher that closed its log pipe must not
/// be the reason a game doesn't start.
pub fn warn(msg: impl AsRef<str>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "gamescale: {}", msg.as_ref());
}

pub fn debug_enabled() -> bool {
    std::env::var("GAMESCALE_DEBUG").as_deref() == Ok("1")
}

pub fn log(msg: impl AsRef<str>) {
    if debug_enabled() {
        warn(msg);
    }
}

fn all(s: &str, f: impl Fn(u8) -> bool) -> bool {
    !s.is_empty() && s.bytes().all(f)
}

/// `^[0-9]+(\.[0-9]+)?$`
pub fn is_number(s: &str) -> bool {
    match s.split_once('.') {
        None => all(s, |b| b.is_ascii_digit()),
        Some((a, b)) => all(a, |c| c.is_ascii_digit()) && all(b, |c| c.is_ascii_digit()),
    }
}

/// `^[0-9]+$`
pub fn is_integer(s: &str) -> bool {
    all(s, |b| b.is_ascii_digit())
}

/// `^-?[0-9]+$`
pub fn is_signed_integer(s: &str) -> bool {
    is_integer(s.strip_prefix('-').unwrap_or(s))
}

/// `^[0-9A-Za-z-]+$`
pub fn is_token(s: &str) -> bool {
    all(s, |b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `^[A-Za-z0-9]+([-_][A-Za-z0-9]+)*$`: eDP-1, DP-2 and HDMI-A-1, and nothing
/// carrying whitespace, quotes or metacharacters.
pub fn is_connector(s: &str) -> bool {
    !s.is_empty()
        && s.split(['-', '_'])
            .all(|part| all(part, |b| b.is_ascii_alphanumeric()))
}

/// A POSIX variable name. The value is passed through byte for byte, but the
/// name is exported, so it has to be a name.
pub fn is_env_key(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Strips what bash's `[:space:]` matches from both ends.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Cuts a line at the first whitespace followed by `#`: a `#` starts a
/// comment only at the start of a line or after whitespace, so a value may
/// still contain one. Returns (before, the comment text after the `#`).
pub fn split_comment(line: &str) -> (&str, Option<&str>) {
    let mut prev_space = false;
    for (i, c) in line.char_indices() {
        if c == '#' && prev_space {
            // The whitespace character is one byte: every [:space:] is ASCII.
            return (&line[..i - 1], Some(&line[i + 1..]));
        }
        prev_space = is_space(c);
    }
    (line, None)
}

/// Lines the way `while IFS= read -r line; done <<<"$(cat file)"` sees them:
/// trailing newlines dropped, nothing at all for an empty file.
pub fn shell_lines(blob: &str) -> Vec<&str> {
    let blob = blob.trim_end_matches('\n');
    if blob.is_empty() {
        Vec::new()
    } else {
        blob.split('\n').collect()
    }
}

/// awk's numeric conversion of a string: the longest leading number, else 0.
pub fn awk_num(s: &str) -> f64 {
    let s = s.trim_start_matches(is_space);
    let bytes = s.as_bytes();
    let mut end = 0;
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if digits {
        end = i;
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
                j += 1;
            }
            let start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                end = j;
            }
        }
    }
    s[..end].parse().unwrap_or(0.0)
}

/// C's `%.<prec>g`, which is what awk printed every derived number with.
pub fn fmt_g(x: f64, prec: usize) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let p = prec.max(1);
    let sci = format!("{:.*e}", p - 1, x);
    let (mantissa, exp) = sci.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("exponent");
    if exp < -4 || exp >= p as i32 {
        let m = strip_zeros(mantissa);
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{m}e{sign}{:02}", exp.abs())
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        strip_zeros(&format!("{:.*}", decimals, x)).to_string()
    }
}

fn strip_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// Python's `repr` of a float: the shortest text that reads back as the same
/// double, with `.0` on whole numbers. State files written by 2.x hold scales
/// in this form, and restoring replays them verbatim.
pub fn py_repr(x: f64) -> String {
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let abs = x.abs();
    if abs != 0.0 && !(1e-4..1e16).contains(&abs) {
        // Python switches to exponent form here: 1e-05, 1e+16.
        let s = format!("{x:e}");
        let (m, e) = s.split_once('e').expect("exponent");
        let e: i32 = e.parse().expect("exponent");
        let sign = if e < 0 { '-' } else { '+' };
        return format!("{m}e{sign}{:02}", e.abs());
    }
    let s = format!("{x}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ`
pub fn utc_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Where the broker listens, as the sandbox and the host both name it.
pub fn default_broker_sock() -> String {
    std::env::var("GAMESCALE_BROKER_SOCK").unwrap_or_else(|_| {
        format!(
            "{}/.local/state/gamescale/broker.sock",
            std::env::var("HOME").unwrap_or_default()
        )
    })
}

/// Whether `cmd` resolves on PATH, the way `command -v` would find a program.
pub fn on_path(cmd: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if cmd.contains('/') {
        let p = std::path::PathBuf::from(cmd);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(cmd))
        .find(|p| {
            p.metadata()
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert!(is_number("1") && is_number("1.25") && is_number("007.5"));
        assert!(!is_number("") && !is_number("1.") && !is_number(".5") && !is_number("-1"));
        assert!(!is_number("1e3") && !is_number("1.2.3") && !is_number(" 1"));
        assert!(is_connector("eDP-1") && is_connector("HDMI-A-1") && is_connector("DP_1"));
        assert!(!is_connector("-DP") && !is_connector("DP--1") && !is_connector("a b"));
        assert!(!is_connector("") && !is_connector("DP-"));
        assert!(is_env_key("_A1") && !is_env_key("1A") && !is_env_key("A-B"));
        assert!(is_token("123-456") && !is_token("12 3") && !is_token(""));
    }

    #[test]
    fn g_format_matches_awk() {
        assert_eq!(fmt_g(1.3333333730697632, 6), "1.33333");
        assert_eq!(fmt_g(1.0, 6), "1");
        assert_eq!(fmt_g(32.0, 6), "32");
        assert_eq!(fmt_g(31.99999, 6), "32");
        assert_eq!(fmt_g(0.5, 6), "0.5");
        assert_eq!(fmt_g(1234567.0, 6), "1.23457e+06");
        assert_eq!(fmt_g(0.0001234, 6), "0.0001234");
        assert_eq!(fmt_g(0.00001234, 6), "1.234e-05");
        assert_eq!(fmt_g(2.6666666, 6), "2.66667");
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(py_repr(1.0), "1.0");
        assert_eq!(py_repr(2.0), "2.0");
        assert_eq!(py_repr(1.3333333730697632), "1.3333333730697632");
        assert_eq!(py_repr(1.5), "1.5");
        assert_eq!(py_repr(0.1), "0.1");
    }

    #[test]
    fn awk_numbers() {
        assert_eq!(awk_num("1.5"), 1.5);
        assert_eq!(awk_num(" 2x"), 2.0);
        assert_eq!(awk_num("abc"), 0.0);
        assert_eq!(awk_num("1e2"), 100.0);
    }

    #[test]
    fn comments() {
        assert_eq!(
            split_comment("620 = w  # Game"),
            ("620 = w ", Some(" Game"))
        );
        assert_eq!(split_comment("620 = A=x#y"), ("620 = A=x#y", None));
        assert_eq!(split_comment("# all"), ("# all", None));
        assert_eq!(shell_lines("a\nb\n\n"), vec!["a", "b"]);
        assert!(shell_lines("\n\n").is_empty());
    }

    #[test]
    fn timestamp_shape() {
        let t = utc_timestamp();
        assert_eq!(t.len(), 20);
        assert!(t.ends_with('Z') && t.as_bytes()[10] == b'T');
    }
}
