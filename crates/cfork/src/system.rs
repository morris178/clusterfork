//! What macOS does differently, and how to try that on Linux.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Whether to do without what only Linux has: `/proc`, leases, a watch for each directory, file
/// times that `make` compares exactly. True on macOS. On Linux `CFORK_LIKE_MACOS=1` asks for it,
/// so that what is only used there runs in our tests.
pub fn like_macos() -> bool {
    static LIKE: OnceLock<bool> = OnceLock::new();
    *LIKE.get_or_init(|| {
        cfg!(target_os = "macos") || std::env::var_os("CFORK_LIKE_MACOS").is_some_and(|v| v == "1")
    })
}

/// Each person's own folder for temporary files, whatever `TMPDIR` says: Claude Code and others
/// give their commands another one, and those have to find the same daemon.
#[cfg(target_vendor = "apple")]
pub fn temporary() -> PathBuf {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: it writes no more than the length that it is given, and ends it with a zero.
    let n = unsafe {
        libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len())
    };
    let text = buf.get(..n.saturating_sub(1)).and_then(|b| std::str::from_utf8(b).ok());
    match text.map(PathBuf::from) {
        Some(dir) if dir.is_dir() => dir,
        _ => std::env::temp_dir(),
    }
}

#[cfg(not(target_vendor = "apple"))]
pub fn temporary() -> PathBuf {
    std::env::temp_dir()
}
