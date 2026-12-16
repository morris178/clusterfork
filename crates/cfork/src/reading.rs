//! Whether a program waits for something from a terminal. Only Linux tells that, and only who
//! reads whole lines is asked: whoever wants single keys shows that by its settings. Where it can't
//! be found out, the answer is yes, since a program that gets nothing is worse off than somebody
//! who typed ahead.

use crate::system::like_macos;
use std::fs::{File, read_dir, read_link, read_to_string};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Whether somebody in the group in front wants something from the terminal. `last` is who did the
/// last time.
pub fn is_wanted(front: i32, device: u64, last: &mut Option<PathBuf>) -> bool {
    if like_macos() || last.as_ref().is_some_and(|task| waits(task, device) == Some(true)) {
        return true;
    }
    let Ok(all) = read_dir("/proc") else { return true };
    let group = front.to_string();
    let mut found = false;
    for process in all.flatten() {
        if !process.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        let path = process.path();
        let stat = read_to_string(path.join("stat")).unwrap_or_default();
        // The name may have anything in it: "1 (a) b) S 0 1 1 ..".
        let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
        if after.split_whitespace().nth(2) != Some(&group) {
            continue;
        }
        found = true;
        for task in read_dir(path.join("task")).into_iter().flatten().flatten() {
            if waits(&task.path(), device) == Some(true) {
                *last = Some(task.path());
                return true;
            }
        }
    }
    // Those of others may be hidden. But maybe all have ended.
    !found
        && rustix::process::Pid::from_raw(front).is_none_or(|group| {
            rustix::process::test_kill_process_group(group) != Err(rustix::io::Errno::SRCH)
        })
}

/// Nothing if it has ended.
fn waits(task: &Path, device: u64) -> Option<bool> {
    let call = match read_to_string(task.join("syscall")) {
        Ok(call) => call,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && task.exists() => return Some(true),
        // Of another user, such as sudo.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Some(true),
        Err(_) => return None,
    };
    let mut words = call.split_whitespace();
    // Not if it is "running", or waits for memory.
    let Some(number) = words.next().and_then(|n| n.parse::<i64>().ok()).filter(|n| *n >= 0) else {
        return Some(false);
    };
    let args: Vec<u64> = words
        .map_while(|w| u64::from_str_radix(w.trim_start_matches("0x"), 16).ok())
        .take(6)
        .collect();
    let [a, b, ..] = args[..] else { return Some(true) };
    // Its numbers are others.
    if is_32_bit(task) {
        return Some(true);
    }
    let is_it = |fd: u64| {
        let found = std::fs::metadata(task.join("fd").join(fd.to_string()));
        found.is_ok_and(|f| f.rdev() == device || is_own_terminal(f.rdev()))
    };
    Some(match Call::of(number) {
        Call::Reads => is_it(a),
        Call::Sends => is_it(b),
        Call::Polls => polled(task, a, b).is_none_or(|fds| fds.into_iter().any(is_it)),
        Call::Selects => selected(task, a, b).is_none_or(|fds| fds.into_iter().any(is_it)),
        Call::Epolls => epolled(task, a).is_none_or(|fds| fds.into_iter().any(is_it)),
        Call::Unclear => true,
        Call::Other => false,
    })
}

/// `/dev/tty`, which is another name for it there.
fn is_own_terminal(device: u64) -> bool {
    device == 5 << 8
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "only Linux tells"))]
enum Call {
    Reads,
    /// What it reads from comes second.
    Sends,
    Polls,
    Selects,
    Epolls,
    Unclear,
    Other,
}

impl Call {
    #[cfg(target_os = "linux")]
    fn of(number: i64) -> Call {
        #[cfg(target_arch = "x86_64")]
        match number {
            libc::SYS_poll => return Call::Polls,
            libc::SYS_select => return Call::Selects,
            libc::SYS_epoll_wait => return Call::Epolls,
            _ => {}
        }
        match number {
            libc::SYS_read | libc::SYS_readv | libc::SYS_splice => Call::Reads,
            libc::SYS_sendfile => Call::Sends,
            libc::SYS_ppoll => Call::Polls,
            libc::SYS_pselect6 => Call::Selects,
            libc::SYS_epoll_pwait | libc::SYS_epoll_pwait2 => Call::Epolls,
            // Continued after a stop: whatever it did before.
            libc::SYS_io_uring_enter | libc::SYS_restart_syscall => Call::Unclear,
            _ => Call::Other,
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn of(_: i64) -> Call {
        Call::Unclear
    }
}

fn is_32_bit(task: &Path) -> bool {
    let mut start = [0; 5];
    let read = File::open(task.join("exe")).and_then(|f| f.read_exact_at(&mut start, 0));
    read.is_ok() && start[4] == 1 && cfg!(target_pointer_width = "64")
}

fn memory(task: &Path, at: u64, length: u64) -> Option<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(length).ok().filter(|n| *n <= 1 << 16)?];
    File::open(task.join("mem")).ok()?.read_exact_at(&mut bytes, at).ok()?;
    Some(bytes)
}

fn polled(task: &Path, at: u64, count: u64) -> Option<Vec<u64>> {
    if count == 0 {
        return Some(vec![]);
    }
    let all = memory(task, at, count.checked_mul(8)?)?;
    let wanted = all.as_chunks().0.iter().filter_map(|&[a, b, c, d, e, f, _, _]| {
        let fd = i32::from_ne_bytes([a, b, c, d]);
        let events = i16::from_ne_bytes([e, f]);
        (events & (libc::POLLIN | libc::POLLRDNORM) != 0).then(|| u64::try_from(fd).ok())?
    });
    Some(wanted.collect())
}

fn selected(task: &Path, count: u64, at: u64) -> Option<Vec<u64>> {
    if at == 0 || count == 0 {
        return Some(vec![]);
    }
    // In words of eight bytes.
    let set = memory(task, at, count.div_ceil(64).checked_mul(8)?)?;
    let is_in = |fd: &u64| {
        let word: [u8; 8] = set[(fd / 64 * 8) as usize..][..8].try_into().expect("eight");
        u64::from_ne_bytes(word) >> (fd % 64) & 1 == 1
    };
    Some((0..count).filter(is_in).collect())
}

fn epolled(task: &Path, fd: u64) -> Option<Vec<u64>> {
    let link = read_link(task.join("fd").join(fd.to_string())).ok()?;
    if !link.as_os_str().as_encoded_bytes().ends_with(b"[eventpoll]") {
        return None;
    }
    let info = read_to_string(task.join("fdinfo").join(fd.to_string())).ok()?;
    // "tfd:        0 events:       19 data: .."
    let wanted = info.lines().filter_map(|l| {
        let mut words = l.strip_prefix("tfd:")?.split_whitespace();
        let fd = words.next()?.parse().ok()?;
        let events = u32::from_str_radix(words.nth(1)?, 16).ok()?;
        (events & 1 != 0).then_some(fd)
    });
    Some(wanted.collect())
}
