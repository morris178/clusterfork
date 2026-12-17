//! Runs an agent's command so that it can't write to the project.
//!
//! `shell::confining` puts this in front of every shell of a session. The command gets a mount
//! namespace of its own, in which the project's folder is mounted read-only, and so does whatever
//! it starts. What Git ignores can be written as before, and so can everything elsewhere. A
//! namespace can be made without being root only together with one for users, where the person has
//! the same number and nobody else is known.
//!
//! How it is done follows from this:
//! - A folder that is mounted onto itself after the project has become read-only is read-only, too.
//!   So the writable ones are taken from the mount that was there before, by way of a descriptor.
//! - The old working directory still leads to that mount, so it is entered once more by its path.
//! - Files of root look like nobody's, and `ssh` refuses those that its configuration includes. It
//!   gets copies that belong to the person.

use crate::daemon::program;
use crate::relay;
use crate::repo::Repo;
use anyhow::{Context, Result, bail, ensure};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};

/// `cfork confine <root> -- <program> <args>`: becomes that program, with the project read-only.
/// Without that it doesn't run.
pub fn run(root: &Path, command: &[String]) -> Result<ExitCode> {
    let (program, args) = command.split_first().context("no command")?;
    if !relay::is_confined(root) {
        let repo = Repo::find(root)?;
        ensure!(repo.root == root, "{} is not a repository any more", root.display());
        enter(&repo).context("the command did not run, as it could have written to the project")?;
    }
    let e = Command::new(program).args(args).env(relay::CONFINED, root).exec();
    Err(e).with_context(|| format!("cannot start {program}"))
}

/// Whether that works on this computer, found out by trying.
pub fn check(root: &Path) -> Result<()> {
    const TRY: &str = r#"if (: > "$1") 2> /dev/null; then
rm -f "$1"; echo "a command could still write to it" >&2; exit 1
fi
: > "$2" && rm -f "$2""#;
    let repo = Repo::find(root)?;
    // A name that a running daemon leaves alone.
    let probe = format!(".cfork-probe-{}", std::process::id());
    let mut command = Command::new(&program().0);
    command.arg("confine").arg(&repo.root).args(["--", "sh", "-c", TRY, "sh"]);
    command.arg(repo.root.join(&probe)).arg(repo.git.join(&probe)).current_dir(&repo.root);
    let out = command.output().context("starting cfork")?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let text = text.trim();
        bail!("{}", text.strip_prefix("cfork: ").unwrap_or(text));
    }
    Ok(())
}

/// Codex's workspace-write sandbox can't create these under .git. Do it
/// during setup so even the first command can enter its mount namespace.
pub fn prepare_codex(repo: &Repo) -> Result<()> {
    #[cfg(target_os = "linux")]
    linux::ssh_copies(repo).context("copying the settings of ssh for Codex")?;
    #[cfg(not(target_os = "linux"))]
    let _ = repo;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn enter(_repo: &Repo) -> Result<()> {
    bail!("only Linux can show a folder read-only to some programs")
}

#[cfg(target_os = "linux")]
use linux::enter;

#[cfg(target_os = "linux")]
mod linux {
    use crate::ignores::Ignores;
    use crate::relay;
    use crate::repo::Repo;
    use anyhow::{Context, Result, ensure};
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use rustix::io::Errno;
    use rustix::mount::{
        MountPropagationFlags, MoveMountFlags, OpenTreeFlags, mount_bind, mount_change, move_mount,
        open_tree,
    };
    use rustix::thread::{UnshareFlags, unshare_unsafe};
    use std::fs;
    use std::io::ErrorKind;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    const SSH: &str = "/etc/ssh/ssh_config.d";

    /// From here on this process sees the project read-only.
    pub fn enter(repo: &Repo) -> Result<()> {
        let root = &repo.root;
        let here = std::env::current_dir();
        let mut ssh = None;
        // `cfork init` tries this before anything is set up, and may leave nothing behind.
        if repo.initialised() {
            make_target(repo)?;
            ssh = ssh_copies(repo).context("copying the settings of ssh")?;
        }
        let open = writable(repo)?;
        own_namespace()?;
        if let Some(copies) = ssh {
            mount_bind(&copies, SSH).context(SSH)?;
        }
        let folder = || -> Result<OwnedFd> {
            let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
            openat(CWD, root, flags, Mode::empty()).with_context(|| root.display().to_string())
        };
        let copy = OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_RECURSIVE;
        let place = MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH;
        let before = folder()?;
        let whole = open_tree(&before, "", copy | OpenTreeFlags::AT_EMPTY_PATH)
            .context("mounting the project")?;
        make_read_only(&whole).context("making the project read-only")?;
        let onto = place | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH;
        move_mount(&whole, "", &before, "", onto).context("mounting the project read-only")?;
        let now = folder()?;
        for path in &open {
            // It may be gone by now, and is not missed then.
            let gone = |e: &Errno| matches!(*e, Errno::NOENT | Errno::NOTDIR);
            let done = open_tree(&before, path, copy | OpenTreeFlags::AT_SYMLINK_NOFOLLOW)
                .and_then(|tree| move_mount(&tree, "", &now, path, place));
            if let Err(e) = done
                && !gone(&e)
            {
                return Err(e).with_context(|| format!("keeping {} writable", path.display()));
            }
        }
        ensure!(relay::is_confined(root), "{} is still writable", root.display());
        // Also if that is where it is already: what it has is the folder as it was before.
        if !here.is_ok_and(|dir| std::env::set_current_dir(dir).is_ok()) {
            eprintln!("cfork: the current folder is gone; this runs in {}", root.display());
            std::env::set_current_dir(root)?;
        }
        Ok(())
    }

    fn own_namespace() -> Result<()> {
        let user = rustix::process::geteuid().as_raw();
        let group = rustix::process::getegid().as_raw();
        // SAFETY: no table of descriptors is taken apart, and there is only this thread.
        unsafe { unshare_unsafe(UnshareFlags::NEWUSER | UnshareFlags::NEWNS) }
            .context("this system lets nobody but root make user namespaces")?;
        fs::write("/proc/self/setgroups", "deny").context("/proc/self/setgroups")?;
        fs::write("/proc/self/uid_map", format!("{user} {user} 1"))
            .context("/proc/self/uid_map")?;
        fs::write("/proc/self/gid_map", format!("{group} {group} 1"))
            .context("/proc/self/gid_map")?;
        // What is mounted later on the computer is seen here as well, but not the other way round.
        mount_change("/", MountPropagationFlags::DOWNSTREAM | MountPropagationFlags::REC)
            .context("this system lets nobody but root mount anything in a user namespace")
    }

    /// Together with what is mounted below it.
    fn make_read_only(tree: &OwnedFd) -> std::io::Result<()> {
        /// `struct mount_attr` of `linux/mount.h`.
        #[repr(C)]
        struct Attributes {
            set: u64,
            clear: u64,
            propagation: u64,
            namespace: u64,
        }
        const MOUNT_ATTR_RDONLY: u64 = 1;
        let wanted = Attributes { set: MOUNT_ATTR_RDONLY, clear: 0, propagation: 0, namespace: 0 };
        // SAFETY: a live descriptor, an empty path that ends with a zero, and a structure of the
        // size that is given with it, all of which outlive the call.
        let done = unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                tree.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_EMPTY_PATH | libc::AT_RECURSIVE,
                &raw const wanted,
                size_of::<Attributes>(),
            )
        };
        if done == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }

    /// A build could not make this one itself.
    fn make_target(repo: &Repo) -> Result<()> {
        let target = repo.root.join("target");
        if repo.root.join("Cargo.toml").is_file()
            && fs::symlink_metadata(&target).is_err()
            && Ignores::new(&repo.root, &repo.git).here("target", true)
        {
            let made = fs::create_dir(&target);
            // Another command may have been faster.
            made.or_else(|e| if e.kind() == ErrorKind::AlreadyExists { Ok(()) } else { Err(e) })
                .context("making `target`")?;
        }
        Ok(())
    }

    /// A folder with what `ssh` includes, as files of the person's. `None` if there is nothing.
    /// Other commands may be at the same at the same time.
    pub(super) fn ssh_copies(repo: &Repo) -> Result<Option<PathBuf>> {
        let is_one = |path: &Path| path.extension().is_some_and(|e| e == "conf");
        let files = |dir: &Path| -> Vec<PathBuf> {
            let all = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
            all.filter(|p| is_one(p)).collect()
        };
        let dir = repo.state().join("ssh");
        let mut wanted = Vec::new();
        for file in files(Path::new(SSH)) {
            // What the person can't read, `ssh` can't either.
            if let (Some(name), Ok(text)) = (file.file_name(), fs::read(&file)) {
                wanted.push((dir.join(name), text));
            }
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        fs::create_dir_all(&dir)?;
        for (copy, text) in &wanted {
            if fs::read(copy).is_ok_and(|t| t == *text) {
                continue;
            }
            let half = copy.with_extension(format!("{}.half", std::process::id()));
            fs::write(&half, text)?;
            fs::set_permissions(&half, fs::Permissions::from_mode(0o644))?;
            fs::rename(&half, copy)?;
        }
        for old in files(&dir).iter().filter(|f| !wanted.iter().any(|(copy, _)| copy == *f)) {
            let _ = fs::remove_file(old);
        }
        Ok(Some(dir))
    }

    /// What stays writable, from the root: Git's directory, and what is ignored.
    fn writable(repo: &Repo) -> Result<Vec<PathBuf>> {
        let common = fs::read_to_string(repo.git.join("commondir"));
        let common = common.ok().and_then(|to| repo.git.join(to.trim()).canonicalize().ok());
        let mut open: Vec<PathBuf> = Vec::new();
        for dir in common.iter().chain([&repo.git]) {
            // In a linked worktree they are elsewhere, and writable anyway.
            if let Ok(inside) = dir.strip_prefix(&repo.root)
                && !open.iter().any(|o| inside.starts_with(o))
            {
                open.push(inside.into());
            }
        }
        let index = match fs::read(repo.git.join("index")) {
            Err(e) if e.kind() == ErrorKind::NotFound => vec![],
            index => index.context("Git's index")?,
        };
        let listed;
        let tracked = match tracked(&index) {
            Some(tracked) => tracked,
            None => {
                listed = repo.run(&["ls-files", "-z"])?;
                let mut all: Vec<&[u8]> = listed.split(|b| *b == 0).collect();
                all.sort_unstable();
                all
            }
        };
        let ignores = Ignores::new(&repo.root, &repo.git);
        let mut walk = Walk { root: &repo.root, ignores, tracked, open };
        walk.look("");
        Ok(walk.open)
    }

    /// The paths in Git's index, which are in order. Asking Git for them would take longer than
    /// all the rest, and this comes before every command. `None` if it is of a kind that is not
    /// read here: with shortened paths, in two files, or with longer hashes.
    fn tracked(index: &[u8]) -> Option<Vec<&[u8]>> {
        /// Times, numbers, size and hash, before the flags.
        const FIXED: usize = 40 + 20;
        if index.is_empty() {
            return Some(vec![]);
        }
        let number = |at: usize| Some(u32::from_be_bytes(*index.get(at..)?.first_chunk()?));
        if !index.starts_with(b"DIRC") || !matches!(number(4)?, 2 | 3) {
            return None;
        }
        let (mut at, mut out) = (12, Vec::new());
        for _ in 0..number(8)? {
            let flags = u16::from_be_bytes(*index.get(at + FIXED..)?.first_chunk()?);
            let more = if flags & 0x4000 != 0 { 2 } else { 0 };
            let start = at + FIXED + 2 + more;
            let rest = index.get(start..)?;
            let length = memchr::memchr(0, rest)?;
            if usize::from(flags & 0xfff) != length.min(0xfff) {
                return None;
            }
            out.push(&rest[..length]);
            // Filled up to a multiple of eight, with at least one zero.
            at += (start + length - at) / 8 * 8 + 8;
        }
        (!index.get(at..)?.starts_with(b"link")).then_some(out)
    }

    struct Walk<'a> {
        root: &'a Path,
        ignores: Ignores,
        tracked: Vec<&'a [u8]>,
        open: Vec<PathBuf>,
    }

    impl Walk<'_> {
        /// The files and folders in there, and whether they are folders. No links: those could
        /// lead anywhere. What makes a folder a checkout stays as it is.
        fn entries(&self, dir: &str) -> Vec<(String, bool)> {
            let all = fs::read_dir(self.root.join(dir)).into_iter().flatten().flatten();
            let all = all.filter_map(|e| {
                let (name, kind) = (e.file_name().into_string().ok()?, e.file_type().ok()?);
                let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
                (name != ".git" && (kind.is_dir() || kind.is_file()))
                    .then_some((path, kind.is_dir()))
            });
            all.collect()
        }

        fn look(&mut self, dir: &str) {
            for (path, is_dir) in self.entries(dir) {
                if self.ignores.here(&path, is_dir) {
                    self.add(path, is_dir);
                } else if is_dir && !self.root.join(&path).join(".git").exists() {
                    self.look(&path);
                }
            }
        }

        /// What is ignored, but not what Git has all the same.
        fn add(&mut self, path: String, is_dir: bool) {
            if !self.has_tracked(&path, is_dir) {
                self.open.push(path.into());
            } else if is_dir {
                for (path, is_dir) in self.entries(&path) {
                    self.add(path, is_dir);
                }
            }
        }

        fn has_tracked(&self, path: &str, is_dir: bool) -> bool {
            let first = if is_dir { format!("{path}/") } else { path.to_string() };
            let first = first.as_bytes();
            let next = self.tracked.get(self.tracked.partition_point(|t| *t < first));
            next.is_some_and(|t| if is_dir { t.starts_with(first) } else { *t == first })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::Command;

        #[test]
        fn the_index_as_git_lists_it() {
            let dir = tempfile::tempdir().unwrap();
            let git = |args: &[&str]| {
                let mut command = Command::new("git");
                let out = command.arg("-C").arg(dir.path()).args(args).output().unwrap();
                assert!(out.status.success(), "{args:?}: {out:?}");
                out.stdout
            };
            let index = || fs::read(dir.path().join(".git/index")).unwrap();
            git(&["init", "-q", "--object-format=sha1"]);
            // Names of all lengths, for the zeros after them, and one that is not counted.
            fs::create_dir(dir.path().join("d")).unwrap();
            for n in 1..20 {
                fs::write(dir.path().join("d").join("x".repeat(n)), "").unwrap();
            }
            git(&["add", "-A"]);
            // With a second pair of flags.
            fs::write(dir.path().join("later"), "").unwrap();
            git(&["add", "-N", "later"]);
            let hash = String::from_utf8(git(&["rev-parse", ":d/x"])).unwrap();
            let deep = ["y".repeat(200).as_str(); 21].join("/");
            let info = format!("100644,{},{deep}", hash.trim());
            git(&["update-index", "--add", "--cacheinfo", &info]);
            let listed = git(&["ls-files", "-z"]);
            let listed: Vec<&[u8]> = listed.split(|b| *b == 0).filter(|p| !p.is_empty()).collect();
            assert_eq!(listed.len(), 21);
            assert_eq!(tracked(&index()), Some(listed));
            git(&["update-index", "--index-version=4"]);
            assert_eq!(tracked(&index()), None);
            assert_eq!(tracked(b""), Some(vec![]));
            assert_eq!(tracked(b"DIRC"), None);
        }
    }
}
