//! From views to Git: trees, commits and exported directories, through temporary indexes.

use crate::core::{mark_origin, share_dependencies};
use crate::model::Model;
use crate::repo::{Repo, output};
use crate::tree::State;
use crate::util;
use anyhow::{Result, anyhow};
use cfork_core::At;
use std::collections::BTreeSet;
use std::path::Path;

/// A path and what a tree has there.
pub type FileNow = (String, Option<State>);

/// What has to change in HEAD to add what `to` has over `from`.
///
/// HEAD normally equals `from`. It does not after a partial commit made by hand, so the changes
/// are merged into what HEAD really has.
pub fn land_files(model: &Model, repo: &Repo, from: &At, to: &At) -> Result<Vec<FileNow>> {
    let (before, after) = (model.files(from), model.files(to));
    let mut paths = model.differing(from, to);
    // Differences in the executable bit alone.
    let head = model.head.as_deref();
    let in_head: std::collections::BTreeMap<String, bool> = match head {
        Some(h) => repo.files(h)?.into_iter().map(|f| (f.path, f.exec)).collect(),
        None => Default::default(),
    };
    for (path, file) in &after {
        let touched = before.get(path) == Some(file)
            && in_head.get(path).is_some_and(|e| *e != model.exec(*file));
        if touched && !paths.contains(path) {
            paths.push(path.clone());
        }
    }
    let mut out = Vec::new();
    for path in paths {
        let base = model.content(from, &path);
        let ours =
            head.filter(|_| in_head.contains_key(&path)).and_then(|h| repo.checked_out(h, &path));
        let theirs = model.content(to, &path);
        let now = match (&base, &ours, &theirs) {
            _ if ours == base => theirs,
            _ if ours == theirs => continue,
            (_, Some(ours), Some(theirs)) => {
                let base = base.as_deref().unwrap_or_default();
                let merged = util::merge3(base, ours, theirs);
                Some(merged.ok_or_else(|| {
                    anyhow!(
                        "{path} was changed in HEAD at the same lines, outside Clusterfork. Commit \
                         this file by hand, with everything that anybody has changed in it: \
                         `git commit -m \"message\" -- {}`",
                        util::quoted(&path)
                    )
                })?)
            }
            _ => theirs,
        };
        let exec = after.get(&path).is_some_and(|&f| model.exec(f));
        out.push((path, now.map(|n| (n, exec))));
    }
    Ok(out)
}

/// Whether `land_files` can't merge this file into what HEAD has, so that it has to be committed by
/// hand.
pub fn clashes_with_head(model: &Model, repo: &Repo, from: &At, to: &At, path: &str) -> bool {
    let ours = model.head.as_deref().and_then(|h| repo.checked_out(h, path));
    let (base, theirs) = (model.content(from, path), model.content(to, path));
    ours != base
        && ours.zip(theirs).is_some_and(|(ours, theirs)| {
            util::merge3(base.as_deref().unwrap_or_default(), &ours, &theirs).is_none()
        })
}

pub fn write_tree(repo: &Repo, head: Option<&str>, files: &[FileNow]) -> Result<String> {
    let index = tempfile::Builder::new().prefix("index-").tempdir_in(repo.state().join("tmp"))?;
    let index = index.path().join("index");
    let git = |args: &[&str], input: Option<&[u8]>| {
        output(repo.command().args(args).env("GIT_INDEX_FILE", &index), input)
    };
    match head {
        Some(head) => git(&["read-tree", head], None)?,
        None => git(&["read-tree", "--empty"], None)?,
    };
    let mut info: Vec<u8> = Vec::new();
    for (path, now) in files {
        match now {
            Some((bytes, exec)) => {
                let oid = git(&["hash-object", "-w", "--stdin", "--path", path], Some(bytes))?;
                let oid = String::from_utf8_lossy(&oid).trim().to_string();
                let mode = if *exec { "100755" } else { "100644" };
                info.extend(format!("{mode} {oid}\t{path}\0").into_bytes());
            }
            None => info.extend(format!("0 {}\t{path}\0", "0".repeat(40)).into_bytes()),
        }
    }
    // Removals first: a file may take the place of a directory.
    git(&["update-index", "-z", "--index-info"], Some(&info))?;
    Ok(String::from_utf8_lossy(&git(&["write-tree"], None)?).trim().into())
}

pub fn commit_tree(repo: &Repo, tree: &str, parent: Option<&str>, message: &str) -> Result<String> {
    let mut args = vec!["commit-tree", tree, "-F", "-"];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let out = output(repo.command().args(args), Some(message.as_bytes()))?;
    Ok(String::from_utf8_lossy(&out).trim().into())
}

/// Makes `dir` hold exactly this tree. What builds left there stays, so the next run is faster.
pub fn export(repo: &Repo, tree: &str, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    mark_origin(repo)?;
    let mut index = dir.as_os_str().to_owned();
    index.push(".index");
    let mut git = repo.command();
    git.env("GIT_INDEX_FILE", &index).arg(format!("--work-tree={}", dir.display()));
    git.arg(format!("--git-dir={}", repo.git.display()));
    // `-C root` comes first, so paths are still given in full.
    output(git.args(["read-tree", "--reset", "-u", tree]), None)?;
    share_dependencies(repo, dir);
    Ok(())
}

/// Moves index entries along with HEAD where nothing was staged, so that staged changes stay
/// staged and nothing else shows up as staged.
pub fn sync_index(repo: &Repo, old: Option<&str>, new: &str) -> Result<()> {
    let entries = |out: Vec<u8>| -> std::collections::BTreeMap<String, (String, String)> {
        let rows = out.split(|&b| b == 0).filter_map(|r| {
            let (info, path) = std::str::from_utf8(r).ok()?.split_once('\t')?;
            let mut info = info.split(' ');
            let (mode, second, third) = (info.next()?, info.next()?, info.next()?);
            // ls-files: mode oid stage; ls-tree: mode type oid.
            let oid = if second == "blob" { third } else { second };
            Some((path.to_string(), (mode.to_string(), oid.to_string())))
        });
        rows.collect()
    };
    let paths = repo.between(old, Some(new))?;
    let staged = entries(repo.run(&["ls-files", "-s", "-z"])?);
    let tree = |commit: Option<&str>| -> Result<_> {
        commit.map_or(Ok(vec![]), |c| repo.run(&["ls-tree", "-r", "-z", c])).map(entries)
    };
    let (old, new) = (tree(old)?, tree(Some(new))?);
    // `git mv a b` stages a's text as b. When b is committed and a is gone, that is done with:
    // left there, the next `git commit` would put the old text back.
    let gone: BTreeSet<_> =
        paths.iter().filter(|p| !new.contains_key(*p)).filter_map(|p| old.get(p)).collect();
    let moved = |p: &String| {
        !old.contains_key(p)
            && new.contains_key(p)
            && staged.get(p).is_some_and(|s| gone.contains(s))
    };
    let mut info = Vec::new();
    for path in paths.iter().filter(|p| staged.get(*p) == old.get(*p) || moved(p)) {
        let zero = ("0".to_string(), "0".repeat(40));
        let (mode, oid) = new.get(path).unwrap_or(&zero);
        info.extend(format!("{mode} {oid}\t{path}\0").into_bytes());
    }
    output(repo.command().args(["update-index", "-z", "--index-info"]), Some(&info))?;
    let _ = output(repo.command().args(["update-index", "-q", "--refresh"]), None);
    Ok(())
}
