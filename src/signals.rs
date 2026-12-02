//! TERM, INT and HUP as something to poll: a handler writes the signal number
//! to a pipe, so a wait on a child or a connection can wake for it.

use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

static WRITE_END: AtomicI32 = AtomicI32::new(-1);
static READ_END: AtomicI32 = AtomicI32::new(-1);

pub const CAUGHT: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

// ---------------------------------------------------------------------------
// What the game inherits. A wrapper must hand the game the signal dispositions
// it was itself started with, as a shell's exec does: a launcher that ignores
// SIGPIPE has games that write to a closed socket and get EPIPE, not killed.
// Rust's runtime sets SIGPIPE to ignored before main, and its spawn resets it
// to the default in every child, so the original is read before either: from
// .init_array, which runs ahead of the runtime's own setup.
// ---------------------------------------------------------------------------

const INHERITABLE: [libc::c_int; 4] = [libc::SIGPIPE, libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
static INHERITED_IGNORED: AtomicU32 = AtomicU32::new(0);

extern "C" fn record_inherited() {
    let mut mask = 0;
    for (i, sig) in INHERITABLE.iter().enumerate() {
        // SAFETY: querying a disposition into a local.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(*sig, std::ptr::null(), &mut old) == 0
                && old.sa_sigaction == libc::SIG_IGN
            {
                mask |= 1 << i;
            }
        }
    }
    INHERITED_IGNORED.store(mask, Ordering::Relaxed);
}

#[used]
#[unsafe(link_section = ".init_array")]
static RECORD_INHERITED: extern "C" fn() = record_inherited;

fn inherited_ignored(sig: libc::c_int) -> bool {
    let mask = INHERITED_IGNORED.load(Ordering::Relaxed);
    INHERITABLE
        .iter()
        .position(|s| *s == sig)
        .is_some_and(|i| mask & (1 << i) != 0)
}

/// For a child between fork and exec: what this process was started with
/// ignored is ignored again. Only sigaction, so it is async-signal-safe.
pub fn restore_inherited() -> io::Result<()> {
    for sig in INHERITABLE {
        if inherited_ignored(sig) {
            set(sig, libc::SIG_IGN)?;
        }
    }
    Ok(())
}

extern "C" fn on_signal(signo: libc::c_int) {
    let fd = WRITE_END.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = signo as u8;
        // SAFETY: write(2) is async-signal-safe; a full pipe just drops it.
        unsafe { libc::write(fd, (&b as *const u8).cast(), 1) };
    }
}

/// Starts catching TERM, INT and HUP. Returns the descriptor to poll.
pub fn catch() -> io::Result<RawFd> {
    let existing = READ_END.load(Ordering::Relaxed);
    if existing < 0 {
        let mut fds = [0; 2];
        // SAFETY: pipe2 fills two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        READ_END.store(fds[0], Ordering::Relaxed);
        WRITE_END.store(fds[1], Ordering::Relaxed);
    }
    // A signal ignored on entry stays ignored, as a shell's trap leaves it.
    for sig in CAUGHT.into_iter().filter(|s| !inherited_ignored(*s)) {
        set(sig, on_signal as extern "C" fn(libc::c_int) as usize)?;
    }
    Ok(READ_END.load(Ordering::Relaxed))
}

/// Back to the default action: what a shell's `trap - INT TERM` does.
pub fn release() {
    for sig in CAUGHT.into_iter().filter(|s| !inherited_ignored(*s)) {
        let _ = set(sig, libc::SIG_DFL);
    }
}

fn set(sig: libc::c_int, handler: usize) -> io::Result<()> {
    // SAFETY: a zeroed sigaction with a handler and no SA_RESTART, so a
    // blocking call returns EINTR rather than sleeping through it.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handler;
        libc::sigemptyset(&mut sa.sa_mask);
        if libc::sigaction(sig, &sa, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn set_default(sig: libc::c_int) {
    let _ = set(sig, libc::SIG_DFL);
}

/// Signals that arrived since the last drain.
pub fn drain(fd: RawFd) -> Vec<libc::c_int> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16];
    loop {
        // SAFETY: reading into a local buffer from our own nonblocking pipe.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        out.extend(buf[..n as usize].iter().map(|b| *b as libc::c_int));
    }
    out
}

/// Waits until one of `fds` is readable (or hung up). Returns which, or None
/// on a timeout. EINTR is retried: the pipe is in the set.
pub fn poll_in(fds: &[RawFd], timeout_ms: i32) -> Option<usize> {
    let mut pfds: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        // SAFETY: pfds is a valid array of pollfd.
        let r = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if r == 0 {
            return None;
        }
        return pfds.iter().position(|p| p.revents != 0);
    }
}
