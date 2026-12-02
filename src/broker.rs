//! The broker's side of the wire. One request line, read before anything else
//! can write to the connection. Every field is checked against a fixed shape
//! and only the validated scale goes anywhere near the display; the reply is
//! one of a few fixed words. The broker runs in your session on behalf of a
//! sandbox, so it must never become a way to run something.
//!
//!   gamescale/1 ping                     pong <version>
//!   gamescale/1 start scale=<n> [font=0|1] [keep=0|1] [watch=0|1] [app=<id>]
//!                                        ok scaled     held until stop or EOF
//!                                        ok unchanged  nothing to hold
//!                                        no <reason>   launch unmodified
//!   stop                                 restored, or no <reason>
//!
//! font, keep and watch are the sandbox's -f, GAMESCALE_NO_KEEP and
//! GAMESCALE_NO_WATCH; app is the Steam appid, for the journal only.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use crate::signals;
use crate::util::{awk_num, is_integer, is_number};

pub const PROTOCOL: &str = "gamescale/1";
const REQUEST_MAX: usize = 256;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CHUNK: usize = 64;

#[derive(Debug, PartialEq)]
pub enum Request {
    Ping,
    Start {
        scale: String,
        no_font: bool,
        no_keep: bool,
        no_watch: bool,
        app: Option<String>,
    },
}

/// Words the way `read -ra` splits them with the default IFS.
fn words(line: &str) -> Vec<&str> {
    line.split([' ', '\t', '\n'])
        .filter(|w| !w.is_empty())
        .collect()
}

/// The reason is what the sandbox is told, after "no ".
pub fn parse_request(line: &str) -> Result<Request, &'static str> {
    let w = words(line);
    if w.first() != Some(&PROTOCOL) {
        return Err("unsupported protocol");
    }
    match w.get(1) {
        Some(&"ping") if w.len() == 2 => return Ok(Request::Ping),
        Some(&"start") => {}
        _ => return Err("bad request"),
    }
    let (mut scale, mut no_font, mut no_keep, mut no_watch, mut app) =
        (None, false, false, false, None);
    let mut seen: Vec<&str> = Vec::new();
    for word in &w[2..] {
        let Some((key, value)) = word.split_once('=') else {
            return Err("bad request");
        };
        if seen.contains(&key) {
            return Err("bad request");
        }
        seen.push(key);
        let switch = || match value {
            "0" => Ok(true),
            "1" => Ok(false),
            _ => Err("bad request"),
        };
        match key {
            "scale" => {
                if !is_number(value) {
                    return Err("bad scale");
                }
                scale = Some(value.to_string());
            }
            "font" => no_font = switch()?,
            "keep" => no_keep = switch()?,
            "watch" => no_watch = switch()?,
            "app" => {
                if !is_integer(value) || value.len() > 12 {
                    return Err("bad request");
                }
                app = Some(value.to_string());
            }
            _ => return Err("bad request"),
        }
    }
    // mutter tops out at 4; anything past it is not a scale but a typo.
    let scale = scale.ok_or("bad scale")?;
    let s = awk_num(&scale);
    if !(s > 0.0 && s <= 4.0) {
        return Err("bad scale");
    }
    Ok(Request::Start {
        scale,
        no_font,
        no_keep,
        no_watch,
        app,
    })
}

/// Fixed words, but a reason can carry a path: nothing unprintable goes back.
pub fn sanitize(msg: &str) -> String {
    msg.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The connection: a socket systemd handed over as stdin and stdout, or the
/// pipes flatpak-spawn connected.
pub struct Conn {
    input: OwnedFd,
    output: OwnedFd,
    buf: Vec<u8>,
    eof: bool,
}

pub enum Ended {
    Stop,
    Eof,
    Signal,
}

impl Conn {
    /// Moves the connection off 0 and 1, and points those at /dev/null and
    /// stderr, so no stray write, ours or a child's, can reach the sandbox.
    pub fn take_stdio() -> io::Result<Conn> {
        // SAFETY: duplicating and replacing our own standard descriptors.
        unsafe {
            let input = libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3);
            let output = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
            if input < 0 || output < 0 {
                return Err(io::Error::last_os_error());
            }
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            if null >= 0 {
                libc::dup2(null, 0);
                libc::close(null);
            }
            libc::dup2(2, 1);
            Ok(Conn::from_fds(
                OwnedFd::from_raw_fd(input),
                OwnedFd::from_raw_fd(output),
            ))
        }
    }

    pub fn from_fds(input: OwnedFd, output: OwnedFd) -> Conn {
        Conn {
            input,
            output,
            buf: Vec::new(),
            eof: false,
        }
    }

    /// One read, waiting at most `timeout` (None: forever) and waking for a
    /// caught signal. Ok(false) on EOF or timeout.
    fn fill(
        &mut self,
        deadline: Option<Instant>,
        sigfd: Option<RawFd>,
    ) -> io::Result<Option<bool>> {
        if self.eof {
            return Ok(Some(false));
        }
        let mut fds = vec![self.input.as_raw_fd()];
        if let Some(s) = sigfd {
            fds.push(s);
        }
        let timeout = match deadline {
            Some(d) => d
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(i32::MAX as u128) as i32,
            None => -1,
        };
        match signals::poll_in(&fds, timeout) {
            None => return Ok(Some(false)),
            Some(1) => return Ok(None),
            Some(_) => {}
        }
        let mut chunk = [0u8; 512];
        // SAFETY: reading into a local buffer from a descriptor we own.
        let n = unsafe {
            libc::read(
                self.input.as_raw_fd(),
                chunk.as_mut_ptr().cast(),
                chunk.len(),
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted || e.kind() == io::ErrorKind::WouldBlock {
                return Ok(Some(true));
            }
            self.eof = true;
            return Ok(Some(false));
        }
        if n == 0 {
            self.eof = true;
            return Ok(Some(false));
        }
        self.buf.extend_from_slice(&chunk[..n as usize]);
        Ok(Some(true))
    }

    /// The request: one line of fewer than 256 bytes within 10 seconds, or
    /// nothing at all.
    pub fn read_request(&mut self) -> Option<String> {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                if i >= REQUEST_MAX {
                    return None;
                }
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return String::from_utf8(line[..i].to_vec()).ok();
            }
            if self.buf.len() >= REQUEST_MAX {
                return None;
            }
            match self.fill(Some(deadline), None) {
                Ok(Some(true)) => {}
                _ => return None,
            }
        }
    }

    /// Until the sandbox says stop, the connection closes, or a signal comes.
    /// Anything else on the line is ignored, a bounded chunk at a time.
    pub fn wait_stop(&mut self, sigfd: RawFd) -> Ended {
        loop {
            let nl = self.buf.iter().position(|b| *b == b'\n');
            let take = match nl {
                Some(i) if i < CHUNK => Some((i, i + 1)),
                _ if self.buf.len() >= CHUNK => Some((CHUNK, CHUNK)),
                _ => None,
            };
            if let Some((len, consume)) = take {
                let chunk: Vec<u8> = self.buf.drain(..consume).collect();
                if &chunk[..len] == b"stop" {
                    return Ended::Stop;
                }
                continue;
            }
            match self.fill(None, Some(sigfd)) {
                Ok(Some(true)) => {}
                Ok(None) => return Ended::Signal,
                _ => return Ended::Eof,
            }
        }
    }

    /// A reply line. A sandbox that hung up already is not an error.
    pub fn reply(&self, msg: &str) {
        let line = format!("{}\n", sanitize(msg));
        let mut off = 0;
        let bytes = line.as_bytes();
        while off < bytes.len() {
            // SAFETY: writing from a local buffer to a descriptor we own.
            let n = unsafe {
                libc::write(
                    self.output.as_raw_fd(),
                    bytes[off..].as_ptr().cast(),
                    bytes.len() - off,
                )
            };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            off += n as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(s: &str) -> Request {
        parse_request(s).unwrap()
    }

    #[test]
    fn good_requests() {
        assert_eq!(start("gamescale/1 ping"), Request::Ping);
        assert_eq!(
            start("gamescale/1 start scale=1.5 font=0 keep=1 watch=0 app=620"),
            Request::Start {
                scale: "1.5".into(),
                no_font: true,
                no_keep: false,
                no_watch: true,
                app: Some("620".into())
            }
        );
        assert!(matches!(
            start("  gamescale/1\tstart   scale=4 "),
            Request::Start { .. }
        ));
    }

    #[test]
    fn hostile_requests() {
        for (r, why) in [
            ("", "unsupported protocol"),
            ("gamescale/2 ping", "unsupported protocol"),
            ("gamescale/1", "bad request"),
            ("gamescale/1 ping extra", "bad request"),
            ("gamescale/1 run /bin/sh", "bad request"),
            ("gamescale/1 start", "bad scale"),
            ("gamescale/1 start scale=0", "bad scale"),
            ("gamescale/1 start scale=4.01", "bad scale"),
            ("gamescale/1 start scale=-1", "bad scale"),
            ("gamescale/1 start scale=1e1", "bad scale"),
            ("gamescale/1 start scale=$(id)", "bad scale"),
            ("gamescale/1 start scale=1 scale=2", "bad request"),
            ("gamescale/1 start scale=1 font=2", "bad request"),
            ("gamescale/1 start scale=1 keep=yes", "bad request"),
            ("gamescale/1 start scale=1 watch=", "bad request"),
            ("gamescale/1 start scale=1 app=1234567890123", "bad request"),
            ("gamescale/1 start scale=1 app=12a", "bad request"),
            ("gamescale/1 start scale=1 exec=sh", "bad request"),
            ("gamescale/1 start scale=1 font", "bad request"),
        ] {
            assert_eq!(parse_request(r), Err(why), "{r:?}");
        }
    }

    #[test]
    fn sanitized() {
        assert_eq!(sanitize("no a\x1b[31mb\nc"), "no a [31mb c");
    }
}
