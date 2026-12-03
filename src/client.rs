//! The sandbox's side of the broker. It sends the one request, and on "ok
//! scaled" runs the game as a child, not in place of itself: when the game
//! exits it says stop and waits for the restore, so the desktop is back before
//! the launcher sees the game end. The connection is also inherited by the
//! game, so a client killed outright leaves the game holding it, and the
//! broker sees EOF only once the game is gone as well.
//!
//! The way to the host is the broker's socket, or, without one,
//! `flatpak-spawn --host gamescale --broker` speaking the same protocol over
//! its pipes.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::fsx;
use crate::signals;
use crate::util::warn;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub enum Via {
    Socket(PathBuf),
    /// flatpak-spawn --host, running this host path.
    Spawn(PathBuf),
}

struct Link {
    /// What the broker reads from; the game inherits it.
    to_broker: OwnedFd,
    from_broker: OwnedFd,
    _spawned: Option<Child>,
}

impl Link {
    fn open(via: &Via) -> io::Result<Link> {
        match via {
            Via::Socket(path) => {
                let s = connect_timeout(path)?;
                let fd = OwnedFd::from(s);
                let dup = fd.try_clone()?;
                Ok(Link {
                    to_broker: fd,
                    from_broker: dup,
                    _spawned: None,
                })
            }
            Via::Spawn(host_self) => {
                let mut child = Command::new("flatpak-spawn")
                    .arg("--host")
                    .arg(host_self)
                    .arg("--broker")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()?;
                let to = OwnedFd::from(child.stdin.take().expect("piped"));
                let from = OwnedFd::from(child.stdout.take().expect("piped"));
                Ok(Link {
                    to_broker: to,
                    from_broker: from,
                    _spawned: Some(child),
                })
            }
        }
    }

    fn send(&self, line: &str) -> io::Result<()> {
        let mut f = std::fs::File::from(self.to_broker.try_clone()?);
        f.write_all(format!("{line}\n").as_bytes())
    }

    fn recv(&self, timeout: Option<Duration>) -> io::Result<String> {
        let fd = self.from_broker.as_raw_fd();
        let mut data = Vec::new();
        while !data.ends_with(b"\n") && data.len() < 512 {
            let ms = timeout.map_or(-1, |t| t.as_millis() as i32);
            if signals::poll_in(&[fd], ms).is_none() {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            let mut chunk = [0u8; 512];
            let mut f = std::mem::ManuallyDrop::new(unsafe {
                use std::os::fd::FromRawFd;
                std::fs::File::from_raw_fd(fd)
            });
            let n = f.read(&mut chunk[..512 - data.len()])?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        Ok(String::from_utf8_lossy(&data).trim().to_string())
    }
}

fn connect_timeout(path: &std::path::Path) -> io::Result<UnixStream> {
    // A unix connect does not wait on a listener that is up; the timeout is
    // for the reply, set on the stream.
    let s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    s.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    Ok(s)
}

/// `gamescale/1 ping`: the broker's answer, or why there was none.
pub fn ping(via: &Via) -> Result<String, String> {
    let link = Link::open(via).map_err(|e| format!("unreachable: {}", crate::strerror(&e)))?;
    link.send("gamescale/1 ping")
        .map_err(|e| format!("unreachable: {}", crate::strerror(&e)))?;
    let reply = link.recv(Some(CONNECT_TIMEOUT)).unwrap_or_default();
    if reply.starts_with("pong ") {
        Ok(reply)
    } else if reply.is_empty() {
        Err("no answer".into())
    } else {
        Err(reply)
    }
}

/// Runs `argv` at the scale `request` asks for. Never returns.
pub fn start(via: &Via, request: &str, argv: &[String]) -> ! {
    let link = match Link::open(via).and_then(|l| l.send(request).map(|_| l)) {
        Ok(l) => l,
        Err(e) => unmodified(
            argv,
            Some(&format!(
                "cannot reach the gamescale broker ({}); launching unmodified",
                crate::strerror(&e)
            )),
        ),
    };
    let reply = link.recv(Some(CONNECT_TIMEOUT)).unwrap_or_default();
    if reply != "ok scaled" {
        drop(link);
        if reply == "ok unchanged" {
            unmodified(argv, None);
        }
        if let Some(why) = reply.strip_prefix("no ") {
            unmodified(argv, Some(why));
        }
        unmodified(argv, Some(&no_answer(via)));
    }

    let sigfd = signals::catch().ok();
    let keep = [link.to_broker.as_raw_fd(), link.from_broker.as_raw_fd()];
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    // SAFETY: only fcntl between fork and exec. Whatever the launcher handed
    // the game, it still gets; Rust's own descriptors are close-on-exec.
    unsafe {
        cmd.pre_exec(move || {
            for fd in keep {
                fsx::set_inheritable(fd)?;
            }
            signals::restore_inherited()
        });
    }
    let status = match cmd.spawn() {
        Ok(child) => crate::wait_status(child.id() as libc::pid_t, sigfd),
        Err(e) => {
            warn(format!("cannot run {}: {}", argv[0], crate::strerror(&e)));
            127
        }
    };

    let answer = link
        .send("stop")
        .and_then(|_| link.recv(Some(RESTORE_TIMEOUT)))
        .unwrap_or_else(|e| format!("no {}", crate::strerror(&e)));
    if answer != "restored" {
        warn(format!(
            "the broker did not confirm the restore ({})",
            if answer.is_empty() {
                "no answer"
            } else {
                &answer
            }
        ));
    }
    drop(link);
    crate::exit_like(status)
}

/// Why nothing answered, and what fixes it. Through flatpak-spawn the usual
/// cause is a launcher without the grant, which is what a launcher should be.
pub fn no_answer(via: &Via) -> String {
    match via {
        Via::Socket(_) => "the gamescale broker gave no answer; launching unmodified".into(),
        Via::Spawn(_) => {
            let sock = crate::util::default_broker_sock();
            format!(
                "no gamescale broker listens at {sock}, and flatpak-spawn could not start one \
                 (that needs --talk-name=org.freedesktop.Flatpak); gamescale --install-unit \
                 on the host adds the broker. Launching unmodified"
            )
        }
    }
}

/// Launch unmodified, with a word about why.
pub fn unmodified(argv: &[String], message: Option<&str>) -> ! {
    if let Some(m) = message {
        warn(m);
    }
    crate::exec_game(argv)
}
