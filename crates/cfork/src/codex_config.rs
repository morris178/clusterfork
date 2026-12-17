//! The relay's additions to .codex/config.toml. Both builds can take them back.
use anyhow::Result;
use toml_edit::{DocumentMut, Item, TableLike};

pub const FILE: &str = ".codex/config.toml";
const POLICY: &str = "shell_environment_policy";
const SERVERS: &str = "mcp_servers";

fn parse(text: &str) -> Result<DocumentMut> {
    // Don't quote a line from the person's settings in a diagnostic.
    text.parse().map_err(|_| anyhow::anyhow!("cannot read {FILE} as TOML, left alone"))
}

/// Remove only values we added that still have our values. Leave any new siblings,
/// comments and tables that were there before, including empty ones.
pub fn remove(now: &str, before: &str, after: &str) -> Result<String> {
    // The settings we add are strings or lists of strings. A TOML formatter
    // may change their quotes or spaces without making them the user's values.
    fn same(a: &Item, b: &Item) -> bool {
        if let (Some(a), Some(b)) = (a.as_array(), b.as_array()) {
            return a.iter().map(|v| v.as_str()).eq(b.iter().map(|v| v.as_str()));
        }
        a.is_str() && a.as_str() == b.as_str()
    }

    fn subtract(now: &mut dyn TableLike, before: Option<&dyn TableLike>, after: &dyn TableLike) {
        for (key, installed) in after.iter() {
            let old = before.and_then(|t| t.get(key));
            let Some(current) = now.get_mut(key) else { continue };
            let remove = match (current.as_table_like_mut(), installed.as_table_like()) {
                (Some(table), Some(ours)) => {
                    subtract(table, old.and_then(Item::as_table_like), ours);
                    old.is_none() && table.is_empty()
                }
                _ => old.is_none() && same(current, installed),
            };
            if remove {
                now.remove(key);
            }
        }
    }
    let mut doc = parse(now)?;
    let (old, installed) = (parse(before)?, parse(after)?);
    for name in [POLICY, SERVERS] {
        let old = old.get(name);
        if let Some(table) = doc.get_mut(name).and_then(Item::as_table_like_mut)
            && let Some(ours) = installed.get(name).and_then(Item::as_table_like)
        {
            subtract(table, old.and_then(Item::as_table_like), ours);
            if old.is_none() && table.is_empty() {
                doc.remove(name);
            }
        }
    }
    Ok(doc.to_string())
}

#[cfg(feature = "relay")]
pub use install::*;

#[cfg(feature = "relay")]
mod install {
    use super::*;
    use crate::{repo::Repo, shell};
    use anyhow::{Context, ensure};
    use std::path::PathBuf;
    use toml_edit::{Array, Table, value};

    pub fn script(repo: &Repo) -> PathBuf {
        repo.state().join("codex.bash")
    }

    fn text(path: &std::path::Path) -> Result<&str> {
        path.to_str().context("the path for Codex is not UTF-8")
    }

    pub fn lock(repo: &Repo) -> Result<String> {
        Ok(shell::confining(text(&repo.root)?, text(&std::env::current_exe()?)?))
    }

    fn table<'a>(parent: &'a mut dyn TableLike, name: &str) -> Result<&'a mut dyn TableLike> {
        if !parent.contains_key(name) {
            let mut table = Table::new();
            table.set_implicit(true);
            parent.insert(name, Item::Table(table));
        }
        parent
            .get_mut(name)
            .and_then(Item::as_table_like_mut)
            .with_context(|| format!("{name} in {FILE} must be a table"))
    }

    fn bash_env(doc: &DocumentMut) -> Option<&Item> {
        doc.get(POLICY)?.get("set")?.get("BASH_ENV")
    }

    /// A project setting would also replace the person's startup file.
    pub fn check_existing(repo: &Repo) -> Result<()> {
        use std::{env, fs, io::ErrorKind};
        ensure!(
            !repo.root.join(".codex").is_symlink() && !repo.root.join(FILE).is_symlink(),
            "{FILE} must be a local file, not a symlink. Use `cfork-relay init --no-codex` to leave it alone."
        );
        ensure!(
            env::var_os("BASH_ENV").is_none_or(|v| v.is_empty()),
            "BASH_ENV is already set in your environment. Resolve it first or use `cfork-relay init --no-codex`."
        );
        let home = env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::home_dir().map(|h| h.join(".codex")));
        if let Some(home) = home {
            let config = home.join("config.toml");
            let doc = match fs::read_to_string(&config) {
                Ok(s) => s.parse::<DocumentMut>().map_err(|_| {
                    anyhow::anyhow!("cannot check {} for BASH_ENV", config.display())
                })?,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e).with_context(|| config.display().to_string()),
            };
            ensure!(
                bash_env(&doc).is_none(),
                "{} already sets BASH_ENV. Resolve it first or use `cfork-relay init --no-codex`.",
                config.display()
            );
        }
        Ok(())
    }

    pub fn add(repo: &Repo, old: &str) -> Result<String> {
        let mut doc = parse(old)?;
        ensure!(
            bash_env(&doc).is_none(),
            "{FILE} already sets BASH_ENV. Remove it or use `cfork-relay init --no-codex`. Nothing was replaced."
        );
        let path = script(repo);
        let path = text(&path)?;
        // Bash expands the value on startup, including command substitutions.
        ensure!(!path.contains(['$', '`', '\\']), "Bash would expand the path of BASH_ENV: {path}");
        let policy = table(doc.as_table_mut(), POLICY)?;
        table(policy, "set")?.insert("BASH_ENV", value(path));
        let servers = table(doc.as_table_mut(), SERVERS)?;
        ensure!(
            !servers.contains_key("cfork"),
            "{FILE} already defines mcp_servers.cfork. Rename it or use `cfork-relay init --no-codex`."
        );
        let server = table(servers, "cfork")?;
        server.insert("command", value(text(&std::env::current_exe()?)?));
        server.insert("args", value(["mcp"].into_iter().collect::<Array>()));
        // Codex filters the environment of MCP servers. Without this they
        // look for the socket in /tmp while the hooks use /run/user/<uid>.
        let env = ["XDG_RUNTIME_DIR", "XDG_CACHE_HOME"].into_iter().collect::<Array>();
        server.insert("env_vars", value(env));
        server.insert("default_tools_approval_mode", value("approve"));
        let installed = doc.to_string();
        ensure!(
            bash_env(&parse(&installed)?).and_then(Item::as_str) == Some(path),
            "cannot set BASH_ENV in {FILE}, left alone"
        );
        Ok(installed)
    }

    /// The hook also checks what Bash was told to load. Bash silently skips a missing file.
    pub fn check_lock(repo: &Repo) -> Result<DocumentMut> {
        const REPAIR: &str = "Codex's BASH_ENV lock is missing or changed. Run `cfork-relay init --codex` and restart Codex.";
        let doc = parse(&std::fs::read_to_string(repo.root.join(FILE)).context(REPAIR)?)?;
        let env = bash_env(&doc).and_then(Item::as_str);
        let path = script(repo);
        ensure!(
            env == Some(text(&path)?) && std::fs::read_to_string(path).ok() == Some(lock(repo)?),
            REPAIR
        );
        Ok(doc)
    }

    pub fn check(repo: &Repo) -> Result<()> {
        let doc = check_lock(repo)?;
        let server = doc.get(SERVERS).and_then(|t| t.get("cfork"));
        let command = server.and_then(|s| s.get("command")).and_then(Item::as_str);
        let args = server.and_then(|s| s.get("args")).and_then(Item::as_array);
        let env = server.and_then(|s| s.get("env_vars")).and_then(Item::as_array);
        ensure!(
            server.and_then(|s| s.get("enabled")).and_then(Item::as_bool) != Some(false)
                && env.is_some_and(|a| a.iter().any(|v| v.as_str() == Some("XDG_RUNTIME_DIR")))
                && command == Some(text(&std::env::current_exe()?)?)
                && args.is_some_and(
                    |a| a.len() == 1 && a.get(0).and_then(|v| v.as_str()) == Some("mcp")
                ),
            "Codex's cfork MCP server is missing or changed in {FILE}. Run `cfork-relay init --codex` and restart Codex."
        );
        Ok(())
    }
}
