//! The relay build, `--features relay`: an agent can't change the project itself, it asks cfork to.
//!
//! In the ordinary build agents write files and Clusterfork finds out whose change it was, for
//! shell commands from what the command looks like. Here there is nothing to find out. Claude
//! Code's own edit tools are refused, its commands see the project read-only (`confine.rs`), and
//! what changes a file is a request (`request.rs`) that says whose it is. So whatever else
//! changes on disk is the person's.
//!
//! Only what both builds need is in this file.

use rustix::fs::{StatVfsMountFlags, statvfs};
use std::path::Path;

/// `CFORK` as a literal, for consts: `concat!("run `", cfork!(), " land`")`.
#[cfg(feature = "relay")]
macro_rules! cfork {
    () => {
        "cfork-relay"
    };
}
#[cfg(not(feature = "relay"))]
macro_rules! cfork {
    () => {
        "cfork"
    };
}
pub(crate) use cfork;

macro_rules! how {
    () => {
        concat!(
            "Ask ",
            cfork!(),
            " for every change: the tools `mcp__cfork__edit`, `mcp__cfork__write`, \
             `mcp__cfork__delete` and `mcp__cfork__move`, or in a shell `",
            cfork!(),
            " edit`, `",
            cfork!(),
            " write`, `",
            cfork!(),
            " rm` and `",
            cfork!(),
            " mv` (`--help` says how). For a command that changes files, such as a formatter, a \
             code generator or an install: `",
            cfork!(),
            " run -- <command>`. It runs on a copy, and what it changed there is taken over as \
             yours."
        )
    };
}

/// Whether this is that build.
pub const ON: bool = cfg!(feature = "relay");

/// What agents and the person type to run this build in a project that is set up with it. For every
/// text that names a command: `format!("run `{CFORK} land`")`.
pub const CFORK: &str = cfork!();

/// What a command that runs Clusterfork may call it. Both work for agents in a project of the relay
/// build, and some have the other name from an older note or their own instructions.
pub const NAMES: [&str; 2] = ["cfork", "cfork-relay"];

/// Whether a command line has one of these commands of Clusterfork in it.
pub fn calls(command: &str, which: &[&str]) -> bool {
    let has = |name: &&str| which.iter().any(|w| command.contains(&format!("{name} {w}")));
    NAMES.iter().any(has)
}

/// Whether a hook for Claude Code is ours, of either build.
pub fn is_hook(command: &str) -> bool {
    let ours = |n: &&str| {
        command.ends_with(&format!("{n} hook")) || command.ends_with(&format!("{n}' hook"))
    };
    NAMES.iter().any(ours)
}

pub const VERSION: &str =
    if ON { concat!(env!("CARGO_PKG_VERSION"), "-relay") } else { env!("CARGO_PKG_VERSION") };

/// The root of the project that a command sees read-only. Set by `cfork confine`.
pub const CONFINED: &str = "CFORK_CONFINED";

/// Whether this process sees that project read-only, as a command of an agent does. The variable
/// is inherited in ways in which this is not, so it proves nothing.
pub fn is_confined(root: &Path) -> bool {
    ON && statvfs(root).is_ok_and(|s| s.f_flag.contains(StatVfsMountFlags::RDONLY))
}

/// The same with the reason, for an agent that has not tried yet.
pub const ONLY_BY_ASKING: &str = concat!(
    "Your own file tools and your commands can't change files of this project, so that each change \
     has its right author. ",
    how!()
);

/// How an agent changes a file. For every text that tells it so.
pub const HOW: &str = how!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_names_are_known() {
        for command in ["cfork check -- make", "cd a && cfork-relay check --mine -- make"] {
            assert!(calls(command, &["land", "check"]), "{command}");
            assert!(!calls(command, &["run"]), "{command}");
        }
        for hook in ["/a/cfork hook", "'/a b/cfork' hook", "/a/cfork-relay hook"] {
            assert!(is_hook(hook), "{hook}");
        }
        assert!(!is_hook("/a/other hook") && !is_hook("cfork status"));
    }

    #[test]
    fn texts_name_this_build() {
        for text in [HOW, ONLY_BY_ASKING] {
            assert!(text.contains(&format!("`{CFORK} edit`")), "{text}");
            assert_eq!(text.contains("`cfork "), !ON, "{text}");
        }
    }
}
