//! Which paths Clusterfork leaves alone: what Git ignores, plus a few that should never be logged.

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct Ignores {
    root: PathBuf,
    /// Lowest precedence last: `.git/info/exclude`, then the user's global file.
    general: Vec<Gitignore>,
    dirs: HashMap<String, Option<Gitignore>>,
}

/// Directories with dependencies or what a build keeps, never with somebody's work.
pub fn is_store(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "__pycache__"
            | ".venv"
            | ".jj"
            | ".hg"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".turbo"
            | ".vercel"
            | ".pnpm-store"
            | ".parcel-cache"
    )
}

/// Those, and litter that new projects have before they have a `.gitignore`.
fn never(name: &str, is_dir: bool) -> bool {
    if is_dir {
        return is_store(name);
    }
    let temporary = || {
        // Claude Code and others write "name.tmp.<digits>..." and rename it into place.
        let mut parts = name.rsplit(".tmp.");
        let last = parts.next().unwrap_or("");
        parts.next().is_some() && last.starts_with(|c: char| c.is_ascii_digit())
    };
    matches!(name, ".git" | ".DS_Store" | "4913")
        || name.starts_with(".cfork-")
        || name.ends_with('~')
        || name.ends_with(".swp")
        || name.ends_with(".swx")
        || temporary()
}

impl Ignores {
    pub fn new(root: &Path, git: &Path) -> Ignores {
        let mut exclude = GitignoreBuilder::new(root);
        let common = std::fs::read_to_string(git.join("commondir"));
        let common = common.map_or(git.to_path_buf(), |to| git.join(to.trim()));
        exclude.add(common.join("info/exclude"));
        let mut local = GitignoreBuilder::new(root);
        // Hold our own hooks; personal to each checkout.
        for file in crate::init::OWN {
            let _ = local.add_line(None, &format!("/{file}"));
        }
        let _ = local.add_line(None, "/.claude/worktrees/");
        // What nearly every `.gitignore` has, for projects that have none yet. Files that Git
        // tracks and those that a `.gitignore` asks for are not affected.
        let mut usual = GitignoreBuilder::new(root);
        for line in ["*.log", "nohup.out", "*.tsbuildinfo", ".eslintcache", ".env", ".env.local"] {
            let _ = usual.add_line(None, line);
        }
        let general = [local.build(), exclude.build()].into_iter().flatten();
        let general = general.chain([GitignoreBuilder::new(root).build_global().0]);
        let general = general.chain(usual.build().ok()).collect();
        Ignores { root: root.into(), general, dirs: HashMap::new() }
    }

    pub fn refresh(&mut self) {
        self.dirs.clear();
    }

    /// Whether a path below the root, with `/` separators, is ignored itself or by a directory
    /// above it.
    pub fn ignored(&mut self, path: &str, is_dir: bool) -> bool {
        let ends = path.match_indices('/').map(|(i, _)| i).chain([path.len()]);
        let ends: Vec<usize> = ends.collect();
        ends.iter().any(|&end| self.here(&path[..end], is_dir || end < path.len()))
    }

    /// The same, if the directory above is known not to be ignored.
    pub fn here(&mut self, path: &str, is_dir: bool) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        if never(name, is_dir) {
            return true;
        }
        let mut dir = path;
        while !dir.is_empty() {
            dir = dir.rfind('/').map_or("", |i| &dir[..i]);
            if let Some(rules) = self.rules(dir) {
                match rules.matched(path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
        }
        for rules in &self.general {
            match rules.matched(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        // Cargo's target directory and other caches mark themselves.
        is_dir && self.root.join(path).join("CACHEDIR.TAG").exists()
    }

    fn rules(&mut self, dir: &str) -> Option<&Gitignore> {
        if !self.dirs.contains_key(dir) {
            let at = self.root.join(dir);
            let file = at.join(".gitignore");
            let rules = file.is_file().then(|| {
                let mut b = GitignoreBuilder::new(&at);
                b.add(file);
                b.build().ok()
            });
            self.dirs.insert(dir.into(), rules.flatten());
        }
        self.dirs[dir].as_ref()
    }
}
