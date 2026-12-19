//! Finding the repository and talking to Git.

use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Repo {
    pub root: PathBuf,
    /// This checkout's Git directory; in a linked worktree not the main one.
    pub git: PathBuf,
}

pub struct TreeEntry {
    pub path: String,
    pub oid: String,
    pub exec: bool,
}

impl Repo {
    /// Without starting Git, because every hook does this.
    pub fn find(start: &Path) -> Result<Repo> {
        let start = start.canonicalize().with_context(|| start.display().to_string())?;
        for dir in start.ancestors() {
            let dot = dir.join(".git");
            if dot.is_dir() {
                return Ok(Repo { root: dir.into(), git: dot });
            }
            if dot.is_file() {
                let text = std::fs::read_to_string(&dot)?;
                let to = text.trim().strip_prefix("gitdir: ").ok_or_else(|| anyhow!("odd .git"))?;
                return Ok(Repo { root: dir.into(), git: dir.join(to).canonicalize()? });
            }
        }
        bail!("{} is not in a Git repository", start.display())
    }

    pub fn state(&self) -> PathBuf {
        self.git.join("cfork")
    }

    pub fn initialised(&self) -> bool {
        self.state().join("log.db").exists()
    }

    /// Every path in Git's index.
    pub fn tracked(&self) -> Result<BTreeSet<String>> {
        let out = self.run(&["ls-files", "-z"])?;
        let paths = out.split(|&b| b == 0).filter(|s| !s.is_empty());
        Ok(paths.map(|s| String::from_utf8_lossy(s).into_owned()).collect())
    }

    /// Unix socket paths are short, project paths are not, and on macOS neither is the folder for
    /// temporary files.
    pub fn socket(&self) -> PathBuf {
        let hash = crate::util::hash(self.git.as_os_str().as_encoded_bytes());
        let name = format!("{}.sock", &hash[..16]);
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let runtime = runtime.filter(|dir| dir.is_dir()).map(|dir| dir.join("cfork"));
        let own = format!("cfork-{}", rustix::process::getuid().as_raw());
        let places = [crate::system::temporary().join(&own), Path::new("/tmp").join(&own)];
        first_short(runtime.into_iter().chain(places), &name)
    }

    /// Where views other than merged live as real directories. Outside the project, so that no
    /// tool in there finds the project's own configuration or Git directory above it.
    pub fn views(&self) -> PathBuf {
        let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
        let cache = cache.filter(|p| p.is_absolute()).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into())).join(".cache")
        });
        let name = self.root.file_name().unwrap_or(OsStr::new("repo")).to_string_lossy();
        let id = &crate::util::hash(self.git.as_os_str().as_encoded_bytes())[..8];
        cache.join("cfork").join(format!("{name}-{id}"))
    }

    pub fn command(&self) -> Command {
        let mut c = Command::new("git");
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            c.env_remove(var);
        }
        c.arg("-C").arg(&self.root).env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C");
        c
    }

    pub fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Vec<u8>> {
        output(self.command().args(args), None)
    }

    pub fn text<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(args)?).trim().into())
    }

    /// The commit HEAD points to, read from the files where possible.
    pub fn head(&self) -> Result<Option<String>> {
        let text = std::fs::read_to_string(self.git.join("HEAD"))?;
        let text = text.trim();
        let Some(name) = text.strip_prefix("ref: ") else { return Ok(Some(text.into())) };
        let common = match std::fs::read_to_string(self.git.join("commondir")) {
            Ok(to) => self.git.join(to.trim()),
            Err(_) => self.git.clone(),
        };
        if let Ok(id) = std::fs::read_to_string(common.join(name)) {
            return Ok(Some(id.trim().into()));
        }
        let out = self.command().args(["rev-parse", "-q", "--verify", "HEAD"]).output()?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.status.success() && !id.is_empty()).then_some(id))
    }

    /// Regular files of a commit. Symlinks and submodules are left to Git.
    pub fn files(&self, commit: &str) -> Result<Vec<TreeEntry>> {
        let out = self.run(&["ls-tree", "-r", "-z", commit])?;
        let mut files = Vec::new();
        for entry in out.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let Ok(entry) = std::str::from_utf8(entry) else { continue };
            let (info, path) = entry.split_once('\t').ok_or_else(|| anyhow!("ls-tree: {entry}"))?;
            let mut info = info.split(' ');
            let (mode, kind, oid) = (info.next(), info.next(), info.next());
            if let (Some(mode @ ("100644" | "100755")), Some("blob"), Some(oid)) = (mode, kind, oid)
            {
                files.push(TreeEntry {
                    path: path.into(),
                    oid: oid.into(),
                    exec: mode == "100755",
                });
            }
        }
        Ok(files)
    }

    pub fn blobs(&self, oids: &[String]) -> Result<Vec<Vec<u8>>> {
        let input: String = oids.iter().map(|o| format!("{o}\n")).collect();
        let out = output(self.command().args(["cat-file", "--batch"]), Some(input.as_bytes()))?;
        let mut rest = &out[..];
        let mut blobs = Vec::with_capacity(oids.len());
        for oid in oids {
            let end = rest.iter().position(|&b| b == b'\n').context("cat-file ended early")?;
            let header = std::str::from_utf8(&rest[..end])?;
            let size = header.rsplit(' ').next().and_then(|s| s.parse::<usize>().ok());
            let size = size.ok_or_else(|| anyhow!("Git has no object {oid}"))?;
            blobs.push(rest[end + 1..end + 1 + size].to_vec());
            rest = &rest[end + size + 2..];
        }
        Ok(blobs)
    }

    /// A file of a commit as it would be checked out.
    pub fn checked_out(&self, commit: &str, path: &str) -> Option<Vec<u8>> {
        self.run(&["cat-file", "--filters", &format!("{commit}:{path}")]).ok()
    }

    /// Paths that differ between two commits.
    pub fn between(&self, from: Option<&str>, to: Option<&str>) -> Result<Vec<String>> {
        let none = || -> Result<String> {
            let out =
                output(self.command().args(["hash-object", "-t", "tree", "--stdin"]), Some(b""))?;
            Ok(String::from_utf8_lossy(&out).trim().into())
        };
        let from = from.map_or_else(none, |c| Ok(c.into()))?;
        let to = to.map_or_else(none, |c| Ok(c.into()))?;
        let out =
            self.run(&["diff-tree", "-r", "-z", "--name-only", "--no-renames", &from, &to])?;
        let paths = out.split(|&b| b == 0).filter(|p| !p.is_empty());
        Ok(paths.filter_map(|p| String::from_utf8(p.to_vec()).ok()).collect())
    }

    // ---- Git at work ----
    //
    // A reset, checkout, merge or pull takes `index.lock`, writes the files, puts the new index
    // in place and moves HEAD last. However long that takes, what it writes is not the work of a
    // person or an agent.

    pub fn index_locked(&self) -> bool {
        self.git.join("index.lock").exists()
    }

    /// Changes whenever somebody writes the index.
    pub fn index_stamp(&self) -> Option<(i64, i64, u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(self.git.join("index")).ok()?;
        Some((m.mtime(), m.mtime_nsec(), m.ino(), m.size()))
    }

    /// Those of the files that are as the index has them, and not as HEAD has them.
    pub fn staged(&self, paths: &[&str]) -> Result<BTreeSet<String>> {
        let mut command = self.command();
        command.args(["--no-optional-locks", "--literal-pathspecs", "status", "--porcelain=v1"]);
        command.args(["-z", "--no-renames", "--untracked-files=no", "--"]).args(paths);
        let out = output(&mut command, None)?;
        let rows = out.split(|&b| b == 0).filter(|r| r.len() > 3);
        let rows = rows.filter(|r| r[0] != b' ' && r[1] == b' ');
        Ok(rows.filter_map(|r| String::from_utf8(r[3..].to_vec()).ok()).collect())
    }

    /// Whether a Git command is running here that writes files of the project.
    pub fn git_at_work(&self) -> bool {
        // One that only reads takes no lock, and may run for hours. A lock is somebody else's then.
        let running = self.git_commands().map(|r| r.into_iter().filter(|c| !only_reads(c)));
        match running.map(Vec::from_iter) {
            Some(running) if !running.is_empty() => running.iter().any(|c| moves_files(c)),
            // A program with a Git of its own, or no way to tell. A lock that stays was left by
            // a crash. Git has one on the index while it writes files, then on what moves with
            // HEAD. In between are moments without one, which only the list of commands can show.
            running => {
                let young = |at: &Path, age: Duration| {
                    let made = std::fs::metadata(at).and_then(|m| m.modified());
                    made.is_ok_and(|t| t.elapsed().unwrap_or_default() < age)
                };
                let mut locks = ["index.lock", "ORIG_HEAD.lock", "HEAD.lock"].iter();
                locks.any(|l| young(&self.git.join(l), Duration::from_secs(30)))
                    // The folder has the time when a lock came or went.
                    || running.is_none() && young(&self.git, Duration::from_millis(100))
            }
        }
    }

    /// The Git commands that are running in this folder. `None` where that cannot be found out.
    fn git_commands(&self) -> Option<Vec<String>> {
        if crate::system::like_macos() {
            return None;
        }
        std::fs::metadata("/proc/self/comm").ok()?;
        let mut out = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let at = entry.path();
            if !entry.file_name().as_encoded_bytes()[0].is_ascii_digit()
                || std::fs::read(at.join("comm")).ok().as_deref() != Some(b"git\n")
            {
                continue;
            }
            let here = std::fs::read_link(at.join("cwd"));
            if !here.is_ok_and(|d| d.starts_with(&self.root) || d.starts_with(&self.git)) {
                continue;
            }
            let line = std::fs::read(at.join("cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line).into_owned();
            let mut words = line.split('\0').skip(1);
            let mut command = String::new();
            while let Some(word) = words.next() {
                match word {
                    "-C" | "-c" | "--git-dir" | "--work-tree" => {
                        words.next();
                    }
                    word if word.starts_with('-') => {}
                    word => {
                        command = word.into();
                        break;
                    }
                }
            }
            out.push(command);
        }
        Some(out)
    }

    pub fn user(&self) -> String {
        let name = std::env::var("USER").ok().filter(|u| !u.is_empty());
        let name = name.or_else(|| self.text(&["config", "user.name"]).ok());
        name.and_then(|n| crate::util::slug(&n)).unwrap_or_else(|| "human".into())
    }
}

/// The first of these directories where the path of a socket is not too long. With the zero at its
/// end it may have 104 bytes on macOS, and 108 on Linux.
fn first_short(places: impl IntoIterator<Item = PathBuf>, name: &str) -> PathBuf {
    let mut last = PathBuf::new();
    for dir in places {
        last = dir.join(name);
        if last.as_os_str().len() < 104 {
            break;
        }
    }
    last
}

/// Takes none of the locks that tell of Git at work: index, HEAD and ORIG_HEAD.
fn only_reads(command: &str) -> bool {
    const YES: &[&str] = &[
        "",
        "annotate",
        "blame",
        "cat-file",
        "check-attr",
        "check-ignore",
        "config",
        "count-objects",
        "credential",
        "diff-tree",
        "for-each-ref",
        "format-patch",
        "fsck",
        "fsmonitor--daemon",
        "grep",
        "hash-object",
        "help",
        "log",
        "ls-files",
        "ls-remote",
        "ls-tree",
        "merge-base",
        "name-rev",
        "rev-list",
        "rev-parse",
        "shortlog",
        "show",
        "show-ref",
        "var",
        "version",
    ];
    YES.contains(&command)
}

/// Aliases and unknown commands may.
fn moves_files(command: &str) -> bool {
    const NO: &[&str] = &[
        "",
        "add",
        "annotate",
        "blame",
        "branch",
        "bundle",
        "cat-file",
        "check-attr",
        "check-ignore",
        "commit",
        "commit-tree",
        "config",
        "count-objects",
        "credential",
        "describe",
        "diff",
        "diff-files",
        "diff-index",
        "diff-tree",
        "difftool",
        "fetch",
        "for-each-ref",
        "format-patch",
        "fsck",
        "fsmonitor--daemon",
        "gc",
        "grep",
        "hash-object",
        "help",
        "index-pack",
        "init",
        "log",
        "ls-files",
        "ls-remote",
        "ls-tree",
        "maintenance",
        "merge-base",
        "name-rev",
        "notes",
        "pack-objects",
        "push",
        "range-diff",
        "reflog",
        "remote",
        "repack",
        "rev-list",
        "rev-parse",
        "shortlog",
        "show",
        "show-ref",
        "status",
        "symbolic-ref",
        "tag",
        "update-index",
        "update-ref",
        "var",
        "version",
        "write-tree",
    ];
    !NO.contains(&command)
}

pub fn output(command: &mut Command, input: Option<&[u8]>) -> Result<Vec<u8>> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("{command:?}"))?;
    let stdin = child.stdin.take();
    let out = std::thread::scope(|s| {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            s.spawn(move || stdin.write_all(input));
        }
        child.wait_with_output()
    })?;
    if !out.status.success() {
        bail!("{command:?}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_of_a_socket_is_short() {
        let name = "0123456789abcdef.sock";
        let pick = |dirs: &[&str]| first_short(dirs.iter().map(PathBuf::from), name);
        // As a program gets it on a Mac, and one of our tests.
        let mac = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T";
        assert!(pick(&[&format!("{mac}/cfork-501"), "/tmp/cfork-501"]).starts_with(mac));
        let test = format!("/private{mac}/.tmpAbCdEf/home/run/cfork");
        assert_eq!(pick(&[&test, "/tmp/cfork-501"]), Path::new("/tmp/cfork-501").join(name));
        let longest = format!("/{}", "x".repeat(103 - 1 - 1 - name.len()));
        for dir in [longest.clone(), format!("{longest}x")] {
            let at = Path::new(&dir).join(name);
            assert_eq!(pick(&[&dir, "/tmp"]) == at, at.as_os_str().len() == 103);
        }
    }
}
