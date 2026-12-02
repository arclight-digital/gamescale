//! Files in the state directory. Every one of them can be planted by the
//! sandboxed app: a path planted as a symlink must not redirect a write, and a
//! FIFO must not hang a read.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn cstr(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// A fresh file beside `path`, created exclusively at mode 0600, like
/// `mktemp "$path.XXXXXX"` under umask 077.
fn mktemp_beside(path: &Path) -> io::Result<(PathBuf, File)> {
    let mut name = path.as_os_str().to_owned();
    name.push(".XXXXXX");
    let template = cstr(Path::new(&name))?;
    let mut buf = template.into_bytes_with_nul();
    // SAFETY: buf is a NUL-terminated template mkostemp rewrites in place.
    let fd = unsafe { libc::mkostemp(buf.as_mut_ptr().cast(), libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.pop();
    let tmp = PathBuf::from(std::ffi::OsStr::from_bytes(&buf));
    // SAFETY: mkostemp returned a fresh descriptor that nothing else owns.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok((tmp, file))
}

/// Written to a fresh temp file and renamed over the name, which replaces a
/// planted symlink rather than following it. A reader sees the whole old file
/// or the whole new one.
pub fn write_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let (tmp, mut file) = mktemp_beside(path)?;
    let result = file
        .write_all(contents)
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Regular files only: opened without blocking and checked on the open
/// descriptor, so a FIFO planted under the name is refused rather than waited
/// on. A symlink to a regular file is read, as `test -f && cat` did.
pub fn read_file(path: &Path) -> io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `test -f PATH -a -r PATH`
pub fn is_readable_file(path: &Path) -> bool {
    path.metadata().map(|m| m.is_file()).unwrap_or(false) && access(path, libc::R_OK)
}

pub fn access(path: &Path, mode: libc::c_int) -> bool {
    match cstr(path) {
        // SAFETY: a valid NUL-terminated path.
        Ok(c) => unsafe { libc::access(c.as_ptr(), mode) == 0 },
        Err(_) => false,
    }
}

/// The run file's owner, read the way the keeper reads it: never through a
/// symlink, never blocking on a FIFO. Anything else reads as nobody's.
pub fn read_owner(path: &Path) -> Option<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).trim().to_string())
}

/// The lock. Opened read-only, which flock is content with, so a lock planted
/// as a symlink can neither be created through nor written. Replaced only when
/// it is not a plain file: swapping a live lock's inode would let two runs both
/// hold one. A missing one is created by hard link, which fails rather than
/// replace, so two first-ever launches racing here still end up on one inode.
pub fn open_lock(path: &Path) -> io::Result<OwnedFd> {
    let meta = fs::symlink_metadata(path);
    match &meta {
        Ok(m) if !m.file_type().is_file() => {
            let (tmp, _f) = mktemp_beside(path)?;
            if let Err(e) = rename_no_dir(&tmp, path) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (tmp, _f) = mktemp_beside(path)?;
            let _ = fs::hard_link(&tmp, path);
            let _ = fs::remove_file(&tmp);
        }
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(path)?;
    Ok(OwnedFd::from(file))
}

/// `mv -fT`: a directory in the way is an error, not a destination.
fn rename_no_dir(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(io::Error::from(io::ErrorKind::IsADirectory));
    }
    fs::rename(from, to)
}

pub fn try_lock(fd: &OwnedFd) -> bool {
    // SAFETY: flock on a descriptor we own.
    unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// `flock -w SECS -x`, polled: used for the few seconds a launch waits.
pub fn lock_within(fd: &OwnedFd, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if try_lock(fd) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `flock -w SECS -x`, blocking: the watchdog waits hours and should sleep in
/// the kernel, not poll. On a timeout the waiting thread is left behind; the
/// caller exits.
pub fn lock_blocking(fd: &OwnedFd, wait: Duration) -> bool {
    let raw = fd.as_raw_fd();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: the caller keeps the descriptor open until it exits.
        let r = loop {
            let r = unsafe { libc::flock(raw, libc::LOCK_EX) };
            if r == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break r;
            }
        };
        let _ = tx.send(r == 0);
    });
    rx.recv_timeout(wait).unwrap_or(false)
}

/// Clears close-on-exec, for a descriptor a child must inherit.
pub fn set_inheritable(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gamescale-fsx-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn write_replaces_a_planted_symlink() {
        let d = dir("write");
        let target = d.join("victim");
        fs::write(&target, "keep").unwrap();
        symlink(&target, d.join("state")).unwrap();
        write_file(&d.join("state"), b"new").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(fs::symlink_metadata(d.join("state")).unwrap().is_file());
        assert_eq!(
            fs::metadata(d.join("state")).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn read_refuses_a_fifo() {
        let d = dir("fifo");
        let p = d.join("state");
        let c = cstr(&p).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(read_file(&p).is_err());
        assert!(!is_readable_file(&p));
        assert_eq!(read_owner(&p), Some(String::new()));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn owner_never_follows_a_symlink() {
        let d = dir("owner");
        fs::write(d.join("real"), "abc\n").unwrap();
        symlink(d.join("real"), d.join("run")).unwrap();
        assert_eq!(read_owner(&d.join("run")), None);
        assert_eq!(read_owner(&d.join("real")).as_deref(), Some("abc"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn lock_replaces_a_symlink_and_keeps_a_file() {
        let d = dir("lock");
        let target = d.join("victim");
        fs::write(&target, "keep").unwrap();
        symlink(&target, d.join("lock")).unwrap();
        let fd = open_lock(&d.join("lock")).unwrap();
        assert!(try_lock(&fd));
        assert!(fs::symlink_metadata(d.join("lock")).unwrap().is_file());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        let ino = fs::metadata(d.join("lock")).unwrap();
        let fd2 = open_lock(&d.join("lock")).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(d.join("lock")).unwrap().ino(), ino.ino());
        assert!(!try_lock(&fd2));
        drop(fd);
        assert!(lock_within(&fd2, Duration::from_millis(200)));
        fs::remove_dir_all(&d).unwrap();
    }
}
