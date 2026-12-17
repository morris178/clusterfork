//! Reads an agent's shell command well enough to say which files it writes and shows.
//!
//! Agents write many files from the shell, several agents at once, and all that Clusterfork sees
//! of it is a file that changed. Which of the running commands was it?

use crate::kinds::{self, Reach};
use crate::relay::CONFINED;
use crate::running::Running;
use crate::util::quoted;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

/// One program of a command line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// Program and arguments without quotes.
    pub words: Vec<String>,
    /// Files the output goes to, and whether it is appended.
    pub outputs: Vec<(String, bool)>,
    /// A here document, and whether it is meant literally.
    pub body: Option<(String, bool)>,
    /// Where it runs.
    pub dir: PathBuf,
    /// Started with `&`.
    pub detached: bool,
    /// For `xargs`: the arguments of what comes before it in the pipe. Names of files come out of
    /// there, as in `grep -rl old src | xargs sed -i s/old/new/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub piped: Vec<String>,
}

/// How strongly a command looks like the author of a change, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Evidence {
    /// It may do anything.
    Unclear,
    /// It goes over the directory, or the whole project.
    Sweep,
    /// A kind of file that such commands write.
    Reach,
    /// Its script names the file.
    Names,
    /// An output path matches, but one component comes from a dynamic loop.
    Pattern,
    /// It writes that file.
    Writes,
    /// Exactly this text is in the command.
    Exact,
}

/// A shell command that may be writing files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shell {
    pub agent: String,
    pub call: String,
    pub command: String,
    /// Only the part the parser lost, never the arguments of earlier readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unparsed: Option<String>,
    pub steps: Vec<Step>,
    pub since: i64,
    pub background: bool,
    /// It has come to its end, so whatever it wrote is complete.
    #[serde(default)]
    pub done: bool,
    /// How to tell whether a command in the background still runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Running>,
    /// Its processes say whose they are.
    #[serde(default)]
    pub signed: bool,
    /// What the shell was given, without the signature, if that is something else: in the private
    /// directory of a hidden branch, or with another hook that changes commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<String>,
    /// It sees the project read-only, so no change in there is its own. Only in the relay build.
    #[serde(default)]
    pub confined: bool,
}

/// A change found on disk, as far as it helps to find its author.
pub struct Change<'a> {
    pub path: &'a str,
    /// `None` if the file is gone.
    pub bytes: Option<&'a [u8]>,
    /// What it was before, unless that is large or no text.
    pub before: &'a str,
    /// Only the format changed.
    pub formatted: bool,
}

const FORMATTERS: &[&str] = &[
    "prettier",
    "black",
    "ruff",
    "isort",
    "rustfmt",
    "gofmt",
    "eslint",
    "biome",
    "dprint",
    "oxfmt",
    "oxlint",
    "stylelint",
];
const FILE_TOOLS: &[&str] =
    &["sed", "perl", "rm", "mv", "cp", "touch", "ln", "truncate", "install", "chmod", "tee"];
const VIEWERS: &[&str] =
    &["cat", "head", "tail", "less", "more", "nl", "bat", "sed", "grep", "rg", "awk", "jq", "tac"];

/// A subagent's commands run with the variables of the agent that started it. This line at the
/// end of one says whose it is. A variable would do the same, but then the command is another one
/// to the rules by which the person has allowed it.
const SIGNED: &str = "\n# cfork agent ";

/// What Claude Code runs in front of every command of a session, if a hook asks for it when the
/// session starts. It makes a variable of the comment, which what the command starts inherits,
/// also when the shell is long gone. Both shells that Claude Code uses know their own command
/// line. The comment counts where `signer` finds it: as a last line. Elsewhere it is something
/// that the command is about, such as what it searches for.
pub const PASSED_ON: &str = r#"CFORK_AGENT=${BASH_EXECUTION_STRING-${ZSH_EXECUTION_STRING-}}
CFORK_AGENT=${CFORK_AGENT##*"
# cfork agent "}
case $CFORK_AGENT in
"${CFORK_AGENT%%[!A-Za-z0-9_-]*}'"*) CFORK_AGENT=${CFORK_AGENT%%[!A-Za-z0-9_-]*} ;;
*) CFORK_AGENT= ;;
esac
export CFORK_AGENT="$CLAUDE_CODE_SESSION_ID/$CFORK_AGENT"
"#;

/// Around what only the relay build puts in front of that, so that it is found again whatever an
/// older one wrote there.
const FROM_HERE: &str = ": 'clusterfork begins'\n";
const TO_HERE: &str = ": 'clusterfork ends'\n";

/// For the relay build, before `PASSED_ON`: has the shell start over with the same command line,
/// but with the project read-only. `signer` finds the signature at each moment, because the text
/// stays the last argument. Once inside, agents find this cfork by its name, and by `cfork-relay`,
/// which `install-relay.sh` puts beside it.
///
/// Not only the variable says whether it is inside: a terminal that was opened from there has it,
/// too. If anything goes wrong the shell ends before it comes to the command.
pub fn confining(root: &str, cfork: &str) -> String {
    let dir = cfork.rsplit_once('/').map_or("", |(dir, _)| dir);
    let [root, cfork, dir] = [root, cfork, dir].map(quoted);
    format!(
        r#"{FROM_HERE}if [ "${{{CONFINED}-}}" != {root} ] || [ -w {root} ]; then
if [ -n "${{ZSH_VERSION-}}" ]; then
exec {cfork} confine {root} -- "${{ZSH_ARGZERO:-zsh}}" -c "$ZSH_EXECUTION_STRING"
else
exec {cfork} confine {root} -- "$BASH" -c "$BASH_EXECUTION_STRING"
fi
exit 126
fi
case $PATH in
{dir}:*) ;;
*) export PATH={dir}:"$PATH" ;;
esac
{TO_HERE}"#
    )
}

/// What runs in front of a session's commands, with `ours` in it exactly once. Nothing else that a
/// cfork has put there stays, and everything that somebody else has.
pub fn in_front(before: &str, ours: &str) -> String {
    let others = |text: &str| {
        let mut text = text.replace(PASSED_ON, "");
        while let Some(start) = text.find(FROM_HERE)
            && let Some(length) = text[start..].find(TO_HERE)
        {
            text.replace_range(start..start + length + TO_HERE.len(), "");
        }
        text
    };
    if let Some((first, rest)) = before.split_once(ours) {
        return format!("{}{ours}{}", others(first), others(rest));
    }
    let first = others(before);
    let end = if first.is_empty() || first.ends_with('\n') { "" } else { "\n" };
    format!("{first}{end}{ours}")
}

/// Programs that start no others, or none of the project's.
const QUIET: &[&str] = &[
    "ls", "cat", "head", "tail", "grep", "rg", "wc", "pwd", "echo", "printf", "sed", "sort",
    "uniq", "cut", "tr", "jq", "stat", "file", "du", "df", "diff", "cmp", "date", "true", "false",
    "test", "[", "sleep", "tree", "basename", "dirname", "realpath", "mkdir", "touch", "cp", "mv",
    "rm", "ln",
];
const QUIET_GIT: &[&str] =
    &["status", "diff", "log", "show", "blame", "ls-files", "rev-parse", "grep"];

/// Whether a command may run `cfork`, if only by way of a script. Those that can't are left as
/// they are: of two hooks that change a command only one gets its way, and some people have one
/// that shortens what `git status` and the like print.
pub fn may_call(command: &str) -> bool {
    let quiet = |s: &Step| match &s.words[..] {
        [] => true,
        [git, what, ..] if git == "git" => QUIET_GIT.contains(&&what[..]),
        [program, ..] => QUIET.contains(&&program[..]),
    };
    ["cfork", "$(", "`", "<(", ">("].iter().any(|sign| command.contains(sign))
        || !parse(command, Path::new("/")).iter().all(quiet)
}

/// `None` if one more line would be no comment, but part of what is there.
pub fn sign(command: &str, id: &str) -> Option<String> {
    let signed = format!("{command}{SIGNED}{id}");
    let continues = command.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1;
    // A here document without its end goes on to the end of the command.
    let last = format!("{}\n", &signed[command.len() + 1..]);
    let steps = parse(&signed, Path::new("/"));
    let inside = steps.iter().any(|s| s.body.as_ref().is_some_and(|b| b.0.ends_with(&last)));
    (!continues && !inside).then_some(signed)
}

/// The command as the agent wrote it, and who signed it. A script that it has written may be
/// about signatures, so only a last line counts.
pub fn signed(command: &str) -> Option<(&str, &str)> {
    let (before, id) = command.rsplit_once(SIGNED)?;
    (signer(command) == Some(id)).then_some((before, id))
}

/// Who signed what a process runs. It is the last line of the command, and so the end of it or
/// of what Claude Code has put in quotes. `ps` may show another character for the line break.
pub fn signer(line: &str) -> Option<&str> {
    let (before, id) = line.rsplit_once(SIGNED.trim_start())?;
    let end = id.find(|c: char| !c.is_ascii_alphanumeric() && !"-_".contains(c));
    let (id, rest) = id.split_at(end.unwrap_or(id.len()));
    let whole = before.ends_with(['\n', '?']) && (rest.is_empty() || rest.starts_with('\''));
    (whole && !id.is_empty()).then_some(id)
}

/// The program that a command is about: the first one that may start others.
pub fn main_program(command: &str) -> Option<String> {
    let steps = parse(command, Path::new("/"));
    let quiet = |s: &&Step| !s.words.is_empty() && !QUIET.contains(&s.program().0);
    let step = steps.iter().find(quiet).or(steps.first())?;
    Some(step.program().0.to_string())
}

/// Whether a process with this command line may be the one that runs a command, whatever quotes
/// the harness has put around it.
pub fn runs(line: &str, command: &str) -> bool {
    let command = letters(command);
    !command.is_empty() && letters(line).contains(&command)
}

/// Whether a shell of Claude Code's was given this command just as it is. It is in quotes there,
/// unless it is a single plain word.
pub fn is_given(line: &str, command: &str) -> bool {
    let quoted = |inner: &str| format!("'{}'", command.replace('\'', inner));
    line.contains(&quoted(r#"'"'"'"#))
        || line.contains(&quoted(r"'\''"))
        || !command.contains(char::is_whitespace) && line.contains(&format!("eval {command} "))
}

/// What quotes don't change.
pub fn letters(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

impl Shell {
    /// Keep a bounded excerpt in each edit, even for long multi-file scripts.
    pub fn detail(&self) -> String {
        self.command.chars().take(4000).collect()
    }

    pub fn evidence(&self, root: &Path, change: &Change) -> Option<Evidence> {
        let found = self.steps.iter().filter_map(|s| s.evidence(root, change)).max();
        // A server that runs on and on is not who changes the sources.
        if self.background || found >= Some(Evidence::Names) {
            return found.filter(|e| *e != Evidence::Unclear);
        }
        if self.unparsed.as_ref().is_some_and(|text| mentions(text, change)) {
            return Some(Evidence::Names);
        }
        found
    }

    /// Whether the new lines of a change stand in a script that it runs.
    pub fn has_lines(&self, lines: &[&str]) -> bool {
        let scripts = self.steps.iter().filter(|s| {
            FILE_TOOLS.contains(&s.program().0)
                || kinds::reach(&s.words.join(" ")) == Reach::Unclear
        });
        let mut code = scripts.flat_map(|s| s.words.iter().chain(s.body.iter().map(|b| &b.0)));
        !self.background && code.any(|c| lines.iter().any(|l| c.contains(l)))
    }

    /// Whether the file has the beginning of a text that the command puts there.
    pub fn is_writing(&self, root: &Path, path: &str, bytes: &[u8]) -> bool {
        self.steps.iter().any(|s| {
            let is_it = |o: &String| s.resolve(root, o).is_some_and(|w| w == path);
            let begun = |b: &str| b.len() > bytes.len() && b.as_bytes().starts_with(bytes);
            s.body.as_ref().is_some_and(|(b, literal)| *literal && begun(b))
                && s.outputs.iter().any(|(o, append)| !append && is_it(o))
        })
    }

    /// Words that may turn up in what the command writes: package names, for the most part.
    pub fn words(&self) -> BTreeSet<&str> {
        let words = self
            .steps
            .iter()
            .filter(|s| kinds::reach(&s.words.join(" ")) != Reach::Nothing)
            .flat_map(|s| s.words.iter().skip(1));
        // `zod@4.1` becomes `"zod": "4.1"`, and `x/text@v0.41.0` becomes `x/text v0.41.0`.
        let words = words.flat_map(|w| w.split('@'));
        words.filter(|w| w.len() > 2 && !w.starts_with('-')).collect()
    }

    /// Files it has probably shown, as with `cat` and `sed -n`.
    pub fn shows(&self, root: &Path) -> BTreeSet<String> {
        let viewers = self.steps.iter().filter(|s| VIEWERS.contains(&s.program().0));
        viewers.flat_map(|s| s.words.iter().skip(1).filter_map(|w| s.resolve(root, w))).collect()
    }

    /// Whether it is known to run, or to have run until a moment ago.
    pub fn is_sure(&self, now: i64) -> bool {
        self.running.as_ref().is_none_or(|r| r.is_sure(now))
    }

    /// Whether it is what `detached` makes.
    pub fn is_left(&self) -> bool {
        self.call.ends_with('&')
    }

    /// What goes on when the command itself is done.
    pub fn detached(&self) -> Option<Shell> {
        let steps: Vec<Step> = self.steps.iter().filter(|s| s.detached).cloned().collect();
        let lines: Vec<String> = steps.iter().map(|s| s.words.join(" ")).collect();
        (!steps.is_empty()).then(|| Shell {
            call: format!("{}&", self.call),
            command: lines.join("\n"),
            steps,
            background: true,
            ..self.clone()
        })
    }
}

impl Change<'_> {
    /// Whether a text is there more often than before.
    fn gained(&self, text: &str) -> bool {
        let Some(now) = self.bytes.and_then(|b| std::str::from_utf8(b).ok()) else { return false };
        now.len() <= 1 << 20 && now.matches(text).count() > self.before.matches(text).count()
    }
}

/// The texts that the `s/old/new/` in the arguments of `sed` or `perl` put into files, as far as
/// they are known: of `\1 and more`, it is ` and more`.
fn inserted(args: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for script in args {
        let mut rest = script.as_str();
        while !rest.is_empty() {
            // An address, such as `12,$` or `/^## /`, goes before it.
            let start = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || ";,$!{}".contains(c)
            });
            let address = start.strip_prefix('/').and_then(|a| part(a, '/')).map(|(_, end)| end);
            if let Some(end) = address {
                rest = end;
                continue;
            }
            let mut inside = start.strip_prefix('s').unwrap_or_default().chars();
            let mark = inside.next().filter(|c| c.is_ascii_punctuation() && !"-_.=\\".contains(*c));
            let both = mark.and_then(|m| {
                // `s{old}{new}`
                let end = match m {
                    '{' => '}',
                    '(' => ')',
                    '[' => ']',
                    '<' => '>',
                    m => m,
                };
                let (_, rest) = part(inside.as_str(), end)?;
                part(if end == m { rest } else { rest.trim_start().strip_prefix(m)? }, end)
            });
            let Some((new, end)) = both else { break };
            found.extend(longest(new));
            // Its flags end with it.
            rest = end.find([';', '\n', '}']).map_or("", |i| &end[i..]);
        }
    }
    found
}

/// Up to the next mark that is not escaped, and what follows it.
fn part(text: &str, mark: char) -> Option<(&str, &str)> {
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            c if c == mark => return Some((&text[..i], &text[i + c.len_utf8()..])),
            _ => {}
        }
    }
    None
}

/// The longest piece of a replacement that stands in it as it is.
fn longest(new: &str) -> Option<String> {
    let mut pieces = vec![String::new()];
    let mut chars = new.chars();
    while let Some(c) = chars.next() {
        let known = match c {
            '&' | '$' => None,
            '\\' => match chars.next() {
                Some('n') => Some('\n'),
                Some('t') => Some('\t'),
                Some(c) if c.is_ascii_alphanumeric() => None,
                c => c,
            },
            c => Some(c),
        };
        match known {
            Some(c) => pieces.last_mut().expect("never empty").push(c),
            None => pieces.push(String::new()),
        }
    }
    pieces.into_iter().filter(|p| p.trim().len() > 2).max_by_key(String::len)
}

/// Opaque shell syntax can hide the entire tail of a script. Check
/// intact path tokens (including $dir/sub/file) and complete text,
/// never empty content or a substring of another word.
fn mentions(script: &str, change: &Change) -> bool {
    let cut = |c: char| c.is_whitespace() || "\"'`;|&<>()=,:".contains(c);
    let path = change.path;
    let named = script.contains(name(path))
        && script.split(cut).any(|w| {
            let w = w.strip_prefix("./").unwrap_or(w);
            w == path
                || w == name(path)
                || w.strip_prefix('$')
                    .and_then(|v| v.split_once('/'))
                    .is_some_and(|(_, tail)| !tail.is_empty() && Path::new(path).ends_with(tail))
        });
    let contains = |bytes: &[u8]| {
        let script = script.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= script.len()
            && memchr::memmem::find_iter(script, bytes).any(|i| {
                let before = i.checked_sub(1).map(|p| script[p]);
                let after = script.get(i + bytes.len());
                matches!(before, None | Some(b'\n')) && (bytes.ends_with(b"\n") || after.is_none())
                    || matches!(before, Some(b'"' | b'\'')) && after == before.as_ref()
            })
    };
    named || change.bytes.is_some_and(contains)
}

/// Whether a script puts paths together: `A + 'ui/menu.ts'`, `f"src/{name}.ts"`, `os.walk`.
fn assembles(script: &str) -> bool {
    const CALLS: &[&str] = &[
        "glob",
        "path.join",
        "path.resolve",
        "os.walk",
        "readdir",
        "listdir",
        "iterdir",
        "Path(",
        "File::Find",
        "ls-files",
    ];
    let cut = |c: char| c.is_whitespace() || "\"'`;|&<>(),=".contains(c);
    let word = |w: &str| w.len() > 1 && w.contains('/') && !w.contains("//") && !w.starts_with('<');
    CALLS.iter().any(|c| script.contains(c))
        || script
            .split(cut)
            .filter(|w| word(w))
            .any(|w| w.ends_with('/') && !w.ends_with("\\/") || w.contains(['{', '%']))
}

/// Whether a script has the end of the path, at least a folder and the name: the rest can be in
/// a variable.
fn has_end_of(script: &str, path: &str) -> bool {
    let cut = |c: char| c.is_whitespace() || "\"'`;|&<>(),=:+}".contains(c);
    script.contains(name(path))
        && script.split(cut).any(|w| {
            let w = w.trim_start_matches(['.', '/']);
            w.contains('/') && Path::new(path).ends_with(w)
        })
}

impl Step {
    /// The program, without `npx` and the like, and its arguments.
    pub fn program(&self) -> (&str, &[String]) {
        let mut rest = &self.words[..];
        while let Some(first) = rest.first() {
            let next = rest.get(1).map_or("", String::as_str);
            let skip = match name(first) {
                "time" | "env" | "sudo" | "exec" | "nohup" | "setsid" | "command" | "npx"
                | "bunx" | "pnpx" | "uvx" => 1,
                "xargs" => {
                    let valued = |w: &str| {
                        matches!(w, "-n" | "-P" | "-I" | "-L" | "-d" | "-s" | "-a" | "-E")
                    };
                    let mut skip = 1;
                    while let Some(w) = rest.get(skip).filter(|w| w.starts_with('-')) {
                        skip += 1 + valued(w) as usize;
                    }
                    skip
                }
                "timeout" | "nice" => 2,
                "pnpm" | "npm" | "yarn" | "bun" if matches!(next, "exec" | "dlx" | "x") => 2,
                "pnpm" | "yarn" if FORMATTERS.contains(&next) => 1,
                "uv" | "poetry" if next == "run" => 2,
                _ => break,
            };
            rest = rest.get(skip..).unwrap_or(&[]);
            // `npx --yes prettier`, `env A=1 x`
            while rest.first().is_some_and(|w| w.starts_with('-') || w.contains('=')) {
                rest = &rest[1..];
            }
        }
        rest.split_first().map_or(("", &[]), |(first, rest)| (name(first), rest))
    }

    /// An argument as a path below the root; "" is the root itself.
    pub fn resolve(&self, root: &Path, word: &str) -> Option<String> {
        if word.is_empty() || word.starts_with('-') && word.len() > 1 {
            return None;
        }
        Some(clean(&self.dir.join(word)).strip_prefix(root).ok()?.to_str()?.to_string())
    }

    /// The script being run, as opposed to a program passed with -c or -e.
    /// Keep the path of a direct invocation (program() gives only its name).
    fn script(&self) -> Option<(&str, &str)> {
        let (program, args) = self.program();
        match program {
            "sh" | "bash" | "zsh" | "node" | "python" | "python3" | "perl" => {
                let file = args.first().filter(|w| !w.starts_with('-'))?;
                Some((program, file))
            }
            _ => {
                let file = self.words.first().filter(|w| w.contains('/'))?;
                Some(("", file))
            }
        }
    }

    /// What `bash -c` is given to run.
    fn command_text(&self) -> Option<&str> {
        let ("sh" | "bash" | "zsh", [flag, text, ..]) = self.program() else { return None };
        matches!(flag.as_str(), "-c" | "-lc" | "-ec" | "-euc").then_some(text)
    }

    /// Text of a file written in this command. No attempt to evaluate
    /// arbitrary printf formats, pipelines or append operations.
    fn script_text(&self) -> Option<&str> {
        match self.program() {
            ("cat", []) | ("tee", _) => {
                self.body.as_ref().and_then(|(s, known)| known.then_some(s.as_str()))
            }
            ("echo", [text]) if !text.starts_with('-') => Some(text),
            ("printf", [fmt, text]) if fmt == "%s" || fmt == "%s\\n" => Some(text),
            _ => None,
        }
    }

    /// A helper launched outside the project or pointed at a URL with
    /// viewport dimensions isn't evidence for an unrelated source edit.
    fn node_helper(&self, root: &Path) -> bool {
        let ("node", [file, args @ ..]) = self.program() else { return false };
        self.body.is_none()
            && self.resolve(root, file).is_none()
            && (!self.dir.starts_with(root)
                || args.windows(3).any(|w| {
                    (w[0].starts_with('/') || w[0].contains("://"))
                        && w[1].parse::<u32>().is_ok()
                        && w[2].parse::<u32>().is_ok()
                }))
    }

    /// A supplied program with literal file paths gives us a narrower
    /// scope than an opaque invocation like `python fix.py`, unless it
    /// also puts paths together.
    fn has_file_literals(&self, root: &Path) -> bool {
        let Some((text, _)) = &self.body else { return false };
        !assembles(text)
            && text.split(['\'', '"', '`']).skip(1).step_by(2).any(|w| {
                w.contains('/')
                    && !w.contains(['*', '?', '$', '{', '\n', ' '])
                    && Path::new(w).extension().is_some()
                    && self.resolve(root, w).is_some()
            })
    }

    fn evidence(&self, root: &Path, change: &Change) -> Option<Evidence> {
        let path = change.path;
        let is_it = |word: &str| self.resolve(root, word).is_some_and(|w| w == path);
        let (program, args) = self.program();
        let tee = args.iter().filter(|a| program == "tee" && is_it(a));
        let append = args.iter().any(|a| a == "-a");
        let outputs = self.outputs.iter().filter(|(o, _)| is_it(o)).map(|(_, append)| *append);
        for append in outputs.chain(tee.map(|_| append)) {
            match (&self.body, change.bytes) {
                // The text is known, so it is this or somebody else's.
                (Some((body, true)), Some(bytes)) if matches!(program, "cat" | "tee") => {
                    let body = body.as_bytes();
                    if bytes == body || append && bytes.ends_with(body) {
                        return Some(Evidence::Exact);
                    }
                    if body.starts_with(bytes) {
                        return Some(Evidence::Writes);
                    }
                }
                _ => return Some(Evidence::Writes),
            }
        }
        // The destination is still useful if its directory is dynamic.
        // Never search the text arguments of an echo, tell, commit, etc.
        if self.outputs.iter().any(|(w, _)| {
            w.contains('$')
                && (mentions(w, change)
                    || program == "cat"
                        && self
                            .body
                            .as_ref()
                            .is_some_and(|(body, _)| change.bytes == Some(body.as_bytes())))
        }) {
            return Some(Evidence::Names);
        }
        // An unknown loop value can match a name, not an arbitrary subtree.
        // Escape the rest (in particular Next.js [route] directories).
        let pattern = |word: &str| {
            if !word.contains('*') {
                return false;
            }
            let Some(w) = self.resolve(root, word) else { return false };
            let pattern = w.split('*').map(globset::escape).collect::<Vec<_>>().join("*");
            globset::GlobBuilder::new(&pattern)
                .literal_separator(true)
                .build()
                .is_ok_and(|g| g.compile_matcher().is_match(path))
        };
        if self.outputs.iter().any(|(o, _)| pattern(o))
            || program == "tee" && args.iter().any(|a| pattern(a))
        {
            return Some(Evidence::Pattern);
        }
        let covers = |word: &str| -> Option<Evidence> {
            let w = self.resolve(root, word)?;
            if w == path {
                return Some(Evidence::Writes);
            }
            let inside = w.is_empty() || path.strip_prefix(&w).is_some_and(|r| r.starts_with('/'));
            let fits = || {
                w.contains(['*', '?', '{', '['])
                    && globset::Glob::new(&w).is_ok_and(|g| g.compile_matcher().is_match(path))
            };
            // `ui/{menu,bar}.ts` spells the files out.
            let spelled = w.contains('{') && !w.contains(['*', '?', '[']);
            match inside {
                true => Some(Evidence::Sweep),
                false if fits() => Some(if spelled { Evidence::Writes } else { Evidence::Sweep }),
                false => None,
            }
        };
        // What `xargs` passes on decides, and not `xargs` itself.
        let line = match self.words.iter().any(|w| name(w) == "xargs") {
            true => format!("{program} {}", args.join(" ")),
            false => self.words.join(" "),
        };
        // Perl with a script is an interpreter, unlike perl -pi on files.
        let perl_script = program == "perl" && (self.body.is_some() || self.script().is_some());
        let reach = if perl_script { Reach::Unclear } else { kinds::reach(&line) };
        let is_formatter = FORMATTERS.contains(&program) || kinds::says(&line, &["format", "fmt"]);
        let found = match reach {
            Reach::Nothing => None,
            Reach::Everything | Reach::Unclear if FILE_TOOLS.contains(&program) && !perl_script => {
                let named = args.iter().filter_map(|a| covers(a)).max();
                let edits = matches!(program, "sed" | "perl").then(|| inserted(args));
                let edits = edits.filter(|e| !e.is_empty());
                let fits = edits.as_ref().map(|e| e.iter().any(|text| change.gained(text)));
                let hidden =
                    args.iter().any(|a| !a.contains(char::is_whitespace) && a.starts_with('$'));
                match (named, fits) {
                    // New text that the command puts there, in a place where it looks.
                    (Some(_), Some(true)) => Some(Evidence::Writes),
                    (Some(found), _) => Some(found),
                    (None, Some(false)) => None,
                    (None, fits) => {
                        let found = self.piped.iter().filter_map(|a| covers(a)).max();
                        match (found, fits) {
                            (Some(_), Some(true)) => Some(Evidence::Writes),
                            // It was only searched, or listed.
                            (Some(found), _) => Some(found.min(Evidence::Names)),
                            (None, Some(true)) if hidden || !self.piped.is_empty() => {
                                Some(Evidence::Names)
                            }
                            (None, _) => None,
                        }
                    }
                }
            }
            Reach::Everything if FORMATTERS.contains(&program) => {
                let named = args.iter().filter(|a| !a.starts_with('-')).count();
                if named == 0 {
                    Some(Evidence::Sweep)
                } else {
                    args.iter().filter_map(|a| covers(a)).max()
                }
            }
            Reach::Everything => Some(Evidence::Sweep),
            Reach::Manifests | Reach::Generated => {
                let named = args.iter().any(|a| is_it(a));
                (named || reach.covers(path)).then_some(Evidence::Reach)
            }
            Reach::Unclear => {
                // `python - <<E`, `node -e '...'`, `./port.sh lib/a.ts`
                let mut code = args.iter().chain(self.body.iter().map(|b| &b.0));
                let cut = |c: char| c.is_whitespace() || "\"'`;|&<>()[]=,:".contains(c);
                if code
                    .any(|c| c.split(cut).any(is_it) || mentions(c, change) || has_end_of(c, path))
                {
                    Some(Evidence::Names)
                } else if self.node_helper(root) || self.has_file_literals(root) {
                    None
                } else {
                    Some(Evidence::Unclear)
                }
            }
        };
        // A formatter is the likely author of a change in format.
        match found {
            // After `cd "$1"` nobody knows which directory that is.
            Some(Evidence::Sweep) if self.dir.to_string_lossy().contains('$') => {
                Some(Evidence::Unclear)
            }
            Some(Evidence::Sweep) if change.formatted && is_formatter => Some(Evidence::Writes),
            found => found,
        }
    }
}

fn shell_script(program: &str, file: &str, text: &str) -> bool {
    if !program.is_empty() {
        return matches!(program, "bash" | "sh" | "zsh");
    }
    // A direct invocation can name the interpreter on its first line.
    if let Some(line) = text.strip_prefix("#!").and_then(|s| s.lines().next()) {
        return line.split_whitespace().any(|w| matches!(name(w), "bash" | "sh" | "zsh"));
    }
    !matches!(file.rsplit('.').next(), Some("py" | "js" | "mjs" | "cjs" | "pl"))
}

fn name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Without `.` and `..`, and without looking at the disk.
pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

// ---- parsing ----

/// The programs of a command line, with where each runs. Replay literal
/// for-loops within the expansion budget. Other branches are visited once.
pub fn parse(command: &str, dir: &Path) -> Vec<Step> {
    Parser::read(command, dir, 1 << 20).out
}

/// What the word that comes next is for.
enum Next {
    Word,
    Output { append: bool },
    Ignored,
}

struct ForLoop {
    start: usize,
    name: String,
    remaining: std::vec::IntoIter<String>,
}

struct Parser {
    unparsed: Option<String>,
    text: Vec<char>,
    at: usize,
    vars: HashMap<String, String>,
    // Repeated x=$x$x assignments can otherwise exhaust the daemon
    // while it holds the shared lock for a pre-tool hook.
    expansion_left: usize,
    dir: PathBuf,
    before: PathBuf,
    stack: Vec<PathBuf>,
    // None marks a while/until nested in a for-loop.
    loops: Vec<Option<ForLoop>>,
    step: Step,
    word: Option<String>,
    /// Arguments of the commands before this one in the same pipe, and with those of the last one.
    pipe: Vec<String>,
    pipe_after: Vec<String>,
    /// Here documents announced on this line: step, end marker, literal, tabs stripped.
    here: Vec<(usize, String, bool, bool)>,
    out: Vec<Step>,
}

impl Parser {
    fn read(command: &str, dir: &Path, expansion_left: usize) -> Self {
        let mut p = Self {
            unparsed: None,
            text: command.chars().collect(),
            at: 0,
            vars: HashMap::new(),
            expansion_left,
            dir: dir.into(),
            before: dir.into(),
            stack: vec![],
            loops: vec![],
            step: Step::default(),
            word: None,
            pipe: vec![],
            pipe_after: vec![],
            here: vec![],
            out: vec![],
        };
        p.run();
        p
    }

    // Use only text supplied in this command. Never open a path from
    // an agent, even when it looks like a script. Expand one level in
    // execution order so later writes and recursive calls stay bounded.
    fn inline_scripts(&mut self) {
        let mut scripts = HashMap::<PathBuf, usize>::new();
        for mut step in std::mem::take(&mut self.out) {
            // `timeout 60 bash -c '...'` is a command line of its own.
            if let Some(text) = step.command_text()
                && text.len() <= self.expansion_left
                && step.outputs.is_empty()
            {
                self.expansion_left -= text.len();
                let child = Self::read(text, &step.dir, self.expansion_left);
                self.expansion_left = child.expansion_left;
                self.unparsed = self.unparsed.take().or(child.unparsed);
                for mut inner in child.out {
                    inner.detached |= step.detached;
                    self.out.push(inner);
                }
                continue;
            }
            if let Some((program, file)) = step.script()
                && let Some(&index) = scripts.get(&clean(&step.dir.join(file)))
                && let Some(text) = self.out[index].script_text()
                && text.len() <= self.expansion_left
            {
                self.expansion_left -= text.len();
                if shell_script(program, file, text) {
                    let child = Self::read(text, &step.dir, self.expansion_left);
                    self.expansion_left = child.expansion_left;
                    self.unparsed = self.unparsed.take().or(child.unparsed);
                    for mut inner in child.out {
                        inner.detached |= step.detached;
                        self.out.push(inner);
                    }
                    // Keep the caller's own redirections, but not a second
                    // opaque bash step competing with the known body.
                    if step.outputs.is_empty() {
                        continue;
                    }
                    step.words.clear();
                } else {
                    step.body = Some((text.into(), true));
                }
            }
            let mut record = |file: &str, append| {
                let dest = clean(&step.dir.join(file));
                if append || step.script_text().is_none() {
                    scripts.remove(&dest);
                } else {
                    scripts.insert(dest, self.out.len());
                }
            };
            for (file, append) in &step.outputs {
                record(file, *append);
            }
            if let ("tee", args) = step.program() {
                let append = args.iter().any(|w| w == "-a" || w == "--append");
                for file in args.iter().filter(|w| !w.starts_with('-')) {
                    record(file, append);
                }
            }
            self.out.push(step);
        }
    }

    /// In `for f in $(grep -rl PATTERN src README); ...` we don't know
    /// the matches. We do know the search can't reach other directories.
    fn loop_values(&mut self, word: String) -> Vec<String> {
        if let Some(cmd) = word.strip_prefix("$(").and_then(|w| w.strip_suffix(')'))
            && cmd.starts_with("grep -")
            && cmd.len() <= self.expansion_left
        {
            // Zero budget prevents recursive expansion in the search.
            self.expansion_left -= cmd.len();
            let search = Self::read(cmd, &self.dir, 0);
            if let Some(first) = search.out.first()
                && let ("grep", [flags, _, roots @ ..]) = first.program()
                && flags.contains('l')
                && flags.chars().all(|c| "-rlREFIwiv".contains(c))
                && !roots.is_empty()
                && roots.iter().all(|r| !r.starts_with('-') && !r.contains('$'))
            {
                return roots.to_vec();
            }
        }
        vec![if word.contains(['$', '*', '?', '[', '`']) { "*".into() } else { word }]
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.text.get(self.at + ahead).copied()
    }

    fn run(&mut self) {
        let mut next = Next::Word;
        loop {
            let Some(c) = self.peek(0) else {
                self.end_word(&mut next);
                self.end_step(false);
                // The last word may have been a 'done' without a newline.
                if self.at < self.text.len() {
                    continue;
                }
                break;
            };
            self.at += 1;
            match c {
                '\\' => match self.peek(0) {
                    Some('\n') => self.at += 1,
                    Some(c) => {
                        self.at += 1;
                        self.push(c);
                    }
                    None => {}
                },
                '\'' | '`' => self.quoted(c),
                '"' => self.double_quoted(),
                '$' => self.variable(),
                '#' if self.word.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                ' ' | '\t' | '\r' => self.end_word(&mut next),
                '\n' => {
                    self.end_word(&mut next);
                    self.end_step(false);
                    self.here_documents();
                }
                ';' => {
                    self.end_word(&mut next);
                    self.end_step(false);
                }
                '|' => {
                    self.end_word(&mut next);
                    self.end_step(false);
                    if self.peek(0) != Some('|') {
                        self.pipe = std::mem::take(&mut self.pipe_after);
                    }
                    if matches!(self.peek(0), Some('|' | '&')) {
                        self.at += 1;
                    }
                }
                '&' if self.peek(0) == Some('>') => {
                    self.end_word(&mut next);
                    self.at += 1;
                    let append = self.peek(0) == Some('>');
                    self.at += append as usize;
                    next = Next::Output { append };
                }
                '&' => {
                    self.end_word(&mut next);
                    let and = self.peek(0) == Some('&');
                    self.at += and as usize;
                    self.end_step(!and);
                }
                '(' => {
                    self.end_word(&mut next);
                    self.end_step(false);
                    self.stack.push(self.dir.clone());
                }
                ')' => {
                    self.end_word(&mut next);
                    self.end_step(false);
                    if let Some(dir) = self.stack.pop() {
                        self.dir = dir;
                    }
                }
                '>' | '<' => next = self.redirect(c, &mut next),
                c => self.push(c),
            }
        }
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    fn quoted(&mut self, quote: char) {
        let start = self.at;
        self.word.get_or_insert_default();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            if c == quote {
                return;
            }
            self.push(c);
        }
        self.unparsed = Some(self.text[start..].iter().collect());
    }

    fn double_quoted(&mut self) {
        let start = self.at;
        self.word.get_or_insert_default();
        while let Some(c) = self.peek(0) {
            self.at += 1;
            match c {
                '"' => return,
                '\\' if self.peek(0).is_some_and(|c| "\"\\$`\n".contains(c)) => {
                    let c = self.peek(0).expect("checked");
                    self.at += 1;
                    if c != '\n' {
                        self.push(c);
                    }
                }
                '$' => self.variable(),
                c => self.push(c),
            }
        }
        self.unparsed.get_or_insert_with(|| self.text[start..].iter().collect());
    }

    /// After a `$`.
    fn variable(&mut self) {
        match self.peek(0) {
            Some('(') => self.substitution(),
            Some('\'') => {}
            Some(c) if c == '{' || c == '_' || c.is_ascii_alphabetic() => {
                let braces = c == '{';
                self.at += braces as usize;
                let mut name = String::new();
                while let Some(c) = self.peek(0).filter(|c| *c == '_' || c.is_ascii_alphanumeric())
                {
                    name.push(c);
                    self.at += 1;
                }
                if braces {
                    while let Some(c) = self.peek(0) {
                        self.at += 1;
                        if c == '}' {
                            break;
                        }
                    }
                }
                let variable = self.vars.get(&name);
                let word = self.word.get_or_insert_default();
                if let Some(value) = variable.filter(|v| v.len() <= self.expansion_left) {
                    self.expansion_left -= value.len();
                    word.push_str(value);
                } else if variable.is_none() && name == "PWD" {
                    word.push_str(&self.dir.to_string_lossy());
                } else if variable.is_none() && name == "HOME" {
                    word.push_str(&std::env::var("HOME").unwrap_or_default());
                } else {
                    word.push('$');
                    word.push_str(&name);
                }
            }
            _ => self.push('$'),
        }
    }

    // Keep $(...) as opaque text. Only unquoted parentheses balance,
    // and a nested substitution inside double quotes has its own quotes.
    fn substitution(&mut self) {
        let start = self.at - 1;
        self.at += 1;
        let mut ends = vec![')'];
        while let (Some(&end), Some(c)) = (ends.last(), self.peek(0)) {
            self.at += 1;
            match c {
                _ if c == end => {
                    ends.pop();
                }
                _ if end == '\'' => {}
                '\\' => self.at += self.peek(0).is_some() as usize,
                '$' if self.peek(0) == Some('(') => {
                    self.at += 1;
                    ends.push(')');
                }
                '(' if end == ')' => ends.push(')'),
                '\'' | '"' | '`' if end == ')' => ends.push(c),
                _ => {}
            }
        }
        if !ends.is_empty() {
            self.unparsed = Some(self.text[start..].iter().collect());
        }
        self.word.get_or_insert_default().extend(&self.text[start..self.at]);
    }

    fn redirect(&mut self, c: char, next: &mut Next) -> Next {
        // `2>` is not a word and a redirection.
        if self.word.as_ref().is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit())) {
            self.word = None;
        }
        self.end_word(next);
        if c == '>' {
            let append = self.peek(0) == Some('>');
            self.at += append as usize;
            return match self.peek(0) {
                Some('&') => {
                    self.at += 1;
                    Next::Ignored
                }
                Some('|') => {
                    self.at += 1;
                    Next::Output { append }
                }
                _ => Next::Output { append },
            };
        }
        if self.peek(0) != Some('<') {
            return Next::Ignored;
        }
        self.at += 1;
        if self.peek(0) == Some('<') {
            self.at += 1;
            return Next::Ignored;
        }
        let tabs = self.peek(0) == Some('-');
        self.at += tabs as usize;
        while self.peek(0) == Some(' ') {
            self.at += 1;
        }
        let (mut end, mut literal) = (String::new(), false);
        while let Some(c) = self.peek(0).filter(|c| !c.is_whitespace() && !";|&<>()".contains(*c)) {
            self.at += 1;
            match c {
                '\'' | '"' | '\\' => literal = true,
                c => end.push(c),
            }
        }
        self.here.push((self.out.len(), end, literal, tabs));
        Next::Word
    }

    fn end_word(&mut self, next: &mut Next) {
        let Some(word) = self.word.take() else { return };
        match std::mem::replace(next, Next::Word) {
            Next::Word => self.step.words.push(word),
            Next::Output { append } if word != "/dev/null" => {
                self.step.outputs.push((word, append))
            }
            _ => {}
        }
    }

    fn end_step(&mut self, detached: bool) {
        let mut step = std::mem::take(&mut self.step);
        const BEFORE: &[&str] =
            &["if", "then", "else", "elif", "do", "while", "until", "{", "}", "!", "done", "fi"];
        let prefix = step.words.iter().take_while(|w| BEFORE.contains(&w.as_str())).count();
        for word in step.words.drain(..prefix) {
            match word.as_str() {
                "while" | "until" => self.loops.push(None),
                "done" => {
                    if let Some(Some(mut item)) = self.loops.pop()
                        && let Some(value) = item.remaining.next()
                    {
                        // Charge repeated source too, including literal heredocs
                        // and loops that reference no variables at all.
                        let cost = (self.at - item.start) * 4 + self.dir.as_os_str().len();
                        if cost <= self.expansion_left {
                            self.expansion_left -= cost;
                            self.at = item.start;
                            self.vars.insert(item.name.clone(), value);
                            self.loops.push(Some(item));
                            return;
                        }
                    }
                }
                _ => {}
            }
        }
        if step.words.first().is_some_and(|w| w == "for") && step.words.len() >= 2 {
            let name = step.words[1].clone();
            let mut values = step
                .words
                .into_iter()
                .skip(3)
                .flat_map(|w| self.loop_values(w))
                .collect::<Vec<_>>()
                .into_iter();
            let first = values.next().unwrap_or_else(|| "*".into());
            self.vars.insert(name.clone(), first);
            self.loops.push(Some(ForLoop { start: self.at, name, remaining: values }));
            return;
        }
        if step.words.first().is_some_and(|w| w == "export") {
            step.words.remove(0);
        }
        let setting = |w: &String| {
            let (name, value) = w.split_once('=')?;
            let is_name = name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric());
            (is_name && !name.is_empty()).then(|| (name.to_string(), value.to_string()))
        };
        while let Some((name, value)) = step.words.first().and_then(setting) {
            self.vars.insert(name, value);
            step.words.remove(0);
        }
        if step.words.first().is_some_and(|w| matches!(w.as_str(), "cd" | "pushd")) {
            let to = match step.words.get(1).map(String::as_str) {
                Some("-") => self.before.clone(),
                Some(to) if to == "~" || to.starts_with("~/") => {
                    let home = std::env::var_os("HOME").unwrap_or_default();
                    clean(&Path::new(&home).join(to[1..].trim_start_matches('/')))
                }
                Some(to) => clean(&self.dir.join(to)),
                None => std::env::var_os("HOME").map_or(self.dir.clone(), PathBuf::from),
            };
            self.before = std::mem::replace(&mut self.dir, to);
            step.words.clear();
        }
        // A step may still get its here document, so it keeps its place.
        let awaited = self.here.iter().any(|h| h.0 == self.out.len());
        if step.words.is_empty() && step.outputs.is_empty() && !awaited {
            return;
        }
        (step.dir, step.detached) = (self.dir.clone(), detached);
        let mut pipe = std::mem::take(&mut self.pipe);
        if step.words.iter().any(|w| name(w) == "xargs") {
            step.piped = pipe.clone();
        }
        let room = 1000usize.saturating_sub(pipe.len());
        let args = step.words.iter().skip(1).filter(|w| !w.starts_with('-'));
        pipe.extend(args.take(room).cloned());
        self.pipe_after = pipe;
        self.out.push(step);
    }

    /// Quotes inside an unquoted heredoc are ordinary text. Only claim
    /// exact content when every expansion is understood.
    fn expand_body(&mut self, body: String) -> (String, bool) {
        if body.contains(['`', '\\']) {
            return (body, false);
        }
        let mut rest = body.as_str();
        let mut out = String::new();
        while let Some((prefix, tail)) = rest.split_once('$') {
            let braced = tail.starts_with('{');
            let tail = tail.strip_prefix('{').unwrap_or(tail);
            let end =
                tail.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(tail.len());
            let (name, suffix) = tail.split_at(end);
            let Some(value) = self.vars.get(name) else { return (body, false) };
            if value == "*"
                || value.len() > self.expansion_left
                || braced && !suffix.starts_with('}')
            {
                return (body, false);
            }
            self.expansion_left -= value.len();
            out.push_str(prefix);
            out.push_str(value);
            rest = &suffix[braced as usize..];
        }
        if out.is_empty() && rest.len() == body.len() {
            return (body, true);
        }
        out.push_str(rest);
        (out, true)
    }

    fn here_documents(&mut self) {
        for (step, end, literal, tabs) in std::mem::take(&mut self.here) {
            let mut body = String::new();
            while self.at < self.text.len() {
                let rest = &self.text[self.at..];
                let len = rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
                let line: String = rest[..len].iter().collect();
                self.at = (self.at + len + 1).min(self.text.len());
                let line = if tabs { line.trim_start_matches('\t') } else { &line };
                if line == end {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            let (body, literal) = if literal { (body, true) } else { self.expand_body(body) };
            if let Some(step) = self.out.get_mut(step) {
                step.body = Some((body, literal));
            }
        }
    }
}

impl Shell {
    pub fn new(agent: &str, call: &str, command: &str, dir: &Path, since: i64) -> Shell {
        // Scripts of megabytes are data.
        let end = (0..=command.len().min(1 << 20)).rev().find(|&i| command.is_char_boundary(i));
        let command = &command[..end.unwrap_or(0)];
        let mut parsed = Parser::read(command, dir, 1 << 20);
        parsed.inline_scripts();
        Shell {
            agent: agent.into(),
            call: call.into(),
            command: command.into(),
            steps: parsed.out,
            unparsed: parsed.unparsed,
            since,
            background: false,
            done: false,
            running: None,
            signed: false,
            given: None,
            confined: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/work/shop";

    fn look(command: &str, path: &str, bytes: &str) -> Option<Evidence> {
        let shell = Shell::new("a", "1", command, Path::new(ROOT), 0);
        let change = Change { path, bytes: Some(bytes.as_bytes()), before: "", formatted: false };
        shell.evidence(Path::new(ROOT), &change)
    }

    /// As it happened here: an agent changed this file and others with a script that had a
    /// signature in its text. What came after that was cut off, and somebody else's archive,
    /// unpacked in a directory that nobody could know, got the edit.
    #[test]
    fn a_script_about_signatures_is_whole() {
        let script = "python3 - <<'E'\np='src/shell.py'\ns='x\n# cfork agent \\'\n\
                      p='src/agents.py'\nopen(p,'w').write(s)\nE";
        assert_eq!(signed(script), None);
        assert_eq!(signed(&sign(script, "a2").unwrap()), Some((script, "a2")));
        assert_eq!(signed("echo '\n# cfork agent a1' b"), None);
        assert_eq!(look(script, "src/agents.py", "new"), Some(Evidence::Names));
        let other = "cat > /tmp/mk.sh <<'E'\ncd \"$1\" && tar xzf a.tgz\nE\n\
                     bash /tmp/mk.sh /tmp/x &";
        assert_eq!(look(other, "src/agents.py", "new"), Some(Evidence::Unclear));
        let shell = Shell::new("a", "1", other, Path::new(ROOT), 0).detached().unwrap();
        let change = Change { path: "src/a", bytes: Some(b"new"), before: "", formatted: false };
        assert_eq!(shell.evidence(Path::new(ROOT), &change), None);
    }

    #[test]
    fn read_only_commands_do_not_claim_saves_because_of_an_argument() {
        for command in ["cat src/format.ts", "git log --format=%s", "rg prettier", "echo --write"] {
            assert_eq!(look(command, "src/other.ts", ""), None, "{command}");
        }
        assert_eq!(look("echo format > f", "f", ""), Some(Evidence::Writes));
        assert_eq!(look("cargo fmt", "src/lib.rs", ""), Some(Evidence::Sweep));
    }

    #[test]
    fn read_only_text_is_not_evidence_even_in_a_mixed_command() {
        let path = "src/users-view.tsx";
        for program in [
            "cfork tell all",
            "cfork status",
            "cfork log",
            "t3 thread send abc",
            "git commit -m",
            "echo",
            "printf '%s'",
        ] {
            let cmd = format!(r#"{program} "edit users-view.tsx --write"; echo ok > report"#);
            assert_eq!(look(&cmd, path, "edit users-view.tsx --write"), None, "{cmd}");
            assert_eq!(look(&cmd, "report", "ok\n"), Some(Evidence::Writes));
            let command = Shell::new("a", "1", &cmd, Path::new(ROOT), 0);
            assert!(!command.words().iter().any(|w| w.contains("users-view")));
        }
        let tell = include_str!("../tests/fixtures/case4-A-tell.sh");
        let python = include_str!("../tests/fixtures/case4-B-python.sh");
        for file in ["users-view", "user-dialogs"] {
            let p = format!("src/app/dashboard/users/{file}.tsx");
            assert_eq!(look(tell, &p, "manual"), None);
            assert_eq!(look(python, &p, "changed"), Some(Evidence::Names));
        }
        assert_eq!(look("printf 'users-view.tsx' > out", path, "users-view.tsx"), None);
        assert_eq!(look("echo 'hi' > $D/users-view.tsx", path, "hi\n"), Some(Evidence::Names));
        let opaque =
            "cfork tell all 'edit users-view.tsx now'; x=$(oops\ncat > $P/info <<E\ntext\nE";
        assert_eq!(look(opaque, path, "by hand"), None);
        assert_eq!(look(opaque, "src/info", "new"), Some(Evidence::Names));
    }

    /// `put` is a function the agent has defined. It must not tie with the real formatter.
    #[test]
    fn what_a_replacement_puts_into_files() {
        let seen = |command: &str, path: &str, before: &str, after: &str| {
            let shell = Shell::new("a", "1", command, Path::new(ROOT), 0);
            let bytes = Some(after.as_bytes());
            shell.evidence(Path::new(ROOT), &Change { path, bytes, before, formatted: false })
        };
        let (old, new) = ("go 1.27.2\n", "go 1.27.5\n");
        let pin = r#"grep -rl "1\.27\.2" go.mod Dockerfile .github docs/ci.md 2>/dev/null | tee /dev/stderr | xargs sed -i 's/1\.27\.2/1.27.5/g; s/go-1-27-2/go-1-27-5/g'"#;
        for path in ["go.mod", "Dockerfile", ".github/workflows/ci.yml", "docs/ci.md"] {
            assert_eq!(seen(pin, path, old, new), Some(Evidence::Writes), "{path}");
            assert_eq!(seen(pin, path, old, "go 1.28\n"), None, "{path}");
        }
        for command in [
            "rg -l 1.27.2 | xargs -0 -n 1 sed -i s/1.27.2/1.27.5/",
            "git ls-files | while read f; do sed -i '3,$s|1.27.2|1.27.5|' \"$f\"; done",
        ] {
            assert_eq!(seen(command, "a.yml", old, new), Some(Evidence::Names), "{command}");
            assert_eq!(seen(command, "a.yml", old, "by hand\n"), None, "{command}");
        }
        for command in [
            "perl -pi -e 's{go 1.27.2}{go 1.27.5}; s/a/b/' *.yml",
            r"sed -i '/^go/s#\(go\) .*#\1 1.27.5#' ci/../a.yml",
            "for f in $(grep -rl 1.27.2 .); do sed -i s/1.27.2/1.27.5/ $f; done",
        ] {
            assert_eq!(seen(command, "a.yml", old, new), Some(Evidence::Writes), "{command}");
        }
        // Only what is in the same pipe, and only what writes.
        assert_eq!(seen("cat a.yml; ls | xargs rm", "a.yml", old, ""), None);
        assert_eq!(seen("ls a.yml || true | xargs rm", "a.yml", old, ""), None);
        assert_eq!(seen("ls a.yml | xargs rm", "a.yml", old, ""), Some(Evidence::Names));
        assert_eq!(seen("ls a.yml | xargs grep 1.27.5", "a.yml", old, new), None);
        assert_eq!(seen("ls a.yml | xargs sed -n 1p", "a.yml", old, new), None);
    }

    #[test]
    fn a_file_called_format_is_no_formatter() {
        let formatted = |command: &str, path: &str| {
            let shell = Shell::new("a", "1", command, Path::new(ROOT), 0);
            shell.evidence(
                Path::new(ROOT),
                &Change { path, bytes: Some(b"x"), before: "", formatted: true },
            )
        };
        let put = "put lib/format.ts <<'E'\nx\nE";
        assert_eq!(formatted(put, "app/page.tsx"), Some(Evidence::Unclear));
        assert_eq!(formatted(put, "lib/format.ts"), Some(Evidence::Names));
        assert_eq!(formatted("pnpm format", "app/page.tsx"), Some(Evidence::Writes));
    }

    #[test]
    fn large_shell_expansions_are_bounded_and_parsing_continues() {
        let command = format!("x=a; {} echo $x; echo ok > file", "x=$x$x; ".repeat(22));
        let steps = parse(&command, Path::new(ROOT));
        assert!(steps[0].words[1].len() <= 1 << 20);
        assert_eq!(steps[1].outputs, [("file".to_string(), false)]);
    }

    #[test]
    fn loop_values_expand_in_paths_and_unquoted_here_documents() {
        let cmd = "P=src/app/x; for s in ui charts shell; do cat > $P/sections/${s}.tsx <<E\nhello $s and ${s}\nE\ndone";
        assert_eq!(
            look(cmd, "src/app/x/sections/ui.tsx", "hello ui and ui\n"),
            Some(Evidence::Exact)
        );
        assert_eq!(look(cmd, "src/app/x/sections/charts.tsx", "hello ui and ui\n"), None);
        assert_eq!(
            look(cmd, "src/app/x/sections/shell.tsx", "hello shell and shell\n"),
            Some(Evidence::Exact)
        );
        let nested =
            "for p in x y; do for s in a b; do cat > $p/$s <<'E'\n$s\nE\ndone; done; echo > tail";
        assert_eq!(look(nested, "y/b", "$s\n"), Some(Evidence::Exact));
        assert_eq!(look(nested, "x/a", "$s\n"), Some(Evidence::Exact));
        assert_eq!(look(nested, "tail", ""), Some(Evidence::Writes));
        for values in ["$(list names)", "*.tsx"] {
            let cmd = format!("for s in {values}; do cat > src/$s.tsx <<E\n$s\nE\ndone");
            let found = look(&cmd, "src/page.tsx", "page\n").unwrap();
            assert!(found > Evidence::Sweep && found < Evidence::Writes);
            assert_eq!(look(&cmd, "else/page.tsx", "page\n"), None);
        }
        let huge = format!(
            "for x in {}; do cat > $x <<E\n{}\nE\ndone; echo > tail",
            "a ".repeat(10000),
            "x".repeat(8192)
        );
        let steps = parse(&huge, Path::new(ROOT));
        assert!(steps.len() < 140);
        assert_eq!(steps.last().unwrap().outputs[0].0, "tail");
    }

    #[test]
    fn who_wrote_it() {
        use Evidence::*;
        let script = "cd /work/shop\nmkdir -p app lib\ncat > lib/a.ts <<'E'\nconst a = `${1}`\nE\n\
                      cat > tsconfig.json <<'E'\n{ \"include\": [\"**/*.ts\"] }\nE\npnpm add zod | tail -3";
        assert_eq!(look(script, "lib/a.ts", "const a = `${1}`\n"), Some(Exact));
        assert_eq!(look(script, "lib/a.ts", "something else\n"), None);
        assert_eq!(look(script, "lib/b.ts", "x"), None);
        assert_eq!(look(script, "lib/a.ts", ""), Some(Writes));
        assert!(Shell::new("a", "1", script, Path::new(ROOT), 0).is_writing(
            Path::new(ROOT),
            "lib/a.ts",
            b"const"
        ));
        assert_eq!(look(script, "package.json", "{}"), Some(Reach));
        assert_eq!(look("S=/work; cat >> $S/shop/a <<E\nx $Y\nE", "a", "x 1\n"), Some(Writes));
        assert_eq!(look("cat >> a <<E\nx\nE", "a", "w\nx\n"), Some(Exact));
        assert_eq!(look("sed -i '' 's/a/b/' src/a.py", "src/a.py", ""), Some(Writes));
        assert_eq!(look("sed -i '' 's/a/b/' src/a.py", "src/b.py", ""), None);
        assert_eq!(look("cd src && sed -i s/a/b/ a.py", "src/a.py", ""), Some(Writes));
        assert_eq!(look("(cd src; true); sed -i s/a/b/ a.py", "src/a.py", ""), None);
        assert_eq!(look("sed -n 1,5p src/a.py; npm test", "src/a.py", ""), None);
        assert_eq!(look("python - <<E\nopen('src/a.py','w')\nE", "src/a.py", ""), Some(Names));
        assert_eq!(look("node -e 'f(\"a.ts\")'", "a.ts", ""), Some(Names));
        assert_eq!(look("./port.sh", "a.ts", ""), Some(Unclear));
        assert_eq!(look("npx prettier --write src/", "src/ui/a.ts", ""), Some(Sweep));
        assert_eq!(look("npx prettier --write src/", "lib/a.ts", ""), None);
        assert_eq!(look("npx prettier --check .", "lib/a.ts", ""), None);
        assert_eq!(
            look("pnpm pkg set x='prettier --write .'; pnpm format", "a.ts", ""),
            Some(Sweep)
        );
        assert_eq!(look("pnpm add x && prettier --write .", "package.json", ""), Some(Reach));
        assert_eq!(look("black src/*.py", "src/a.py", ""), Some(Sweep));
        assert_eq!(look("cargo fmt", "src/a.rs", ""), Some(Sweep));
        assert_eq!(look("for f in a.ts b.ts; do rm $f; done", "c.ts", ""), None);
        assert_eq!(look("cd ../other && rm -rf lib", "lib/a.ts", ""), None);
        assert_eq!(look("echo hi > a.ts 2>&1", "a.ts", "hi\n"), Some(Writes));
        assert_eq!(look("pnpm test > /dev/null 2>&1", "a.ts", ""), None);
        assert_eq!(look("nohup pnpm dev > dev.txt 2>&1 &\nsleep 8", "dev.txt", ""), Some(Writes));
    }

    #[test]
    fn what_stays_and_what_was_shown() {
        let command =
            "cat lib/a.ts ../x; nohup pnpm dev > dev.txt 2>&1 &\nsleep 8; grep -n foo b.ts";
        let shell = Shell::new("a", "1", command, Path::new(ROOT), 0);
        let shown: Vec<String> = shell.shows(Path::new(ROOT)).into_iter().collect();
        assert_eq!(shown, ["b.ts", "foo", "lib/a.ts"]);
        let left = shell.detached().unwrap();
        assert_eq!(left.command, "nohup pnpm dev");
        assert_eq!(left.steps[0].outputs, [("dev.txt".to_string(), false)]);
        assert!(Shell::new("a", "1", "a && b", Path::new(ROOT), 0).detached().is_none());
    }

    #[test]
    fn quoted_parentheses_in_a_substitution_do_not_swallow_later_commands() {
        let cmd = include_str!("../tests/fixtures/misparsed-command.sh");
        let root = Path::new(cmd.split_once(';').unwrap().0.strip_prefix("cd ").unwrap());
        let shell = Shell::new("a", "1", cmd, root, 0);
        let mut docs = cmd.split("<<'E'\n").skip(1);
        for file in ["sample-loaves.ts", "sections/loaves.tsx"] {
            let path = format!("src/app/oven/samples/{file}");
            let body = docs.next().unwrap().split_once("\nE\n").unwrap().0.to_owned() + "\n";
            let change =
                Change { path: &path, bytes: Some(body.as_bytes()), before: "", formatted: false };
            assert_eq!(shell.evidence(root, &change), Some(Evidence::Exact), "{path}");
            assert!(shell.is_writing(root, &path, &body.as_bytes()[..20]));
        }
        let other =
            Change { path: "other.ts", bytes: Some(b"by hand"), before: "", formatted: false };
        assert_eq!(shell.evidence(root, &other), None);

        let nested = r#"echo "$(echo "$(printf ')')" \()"; echo hi > out"#;
        assert_eq!(look(nested, "out", "hi\n"), Some(Evidence::Writes));
    }

    #[test]
    fn raw_script_evidence_is_only_a_fallback() {
        let script = format!("x=$(oops\n{}\ncat > $P/page.ts <<E\nwhole file\nE", "#".repeat(5000));
        assert_eq!(look(&script, "src/page.ts", "computed"), Some(Evidence::Names));
        assert_eq!(look(&script, "src/other.ts", "whole file\n"), Some(Evidence::Names));
        assert_eq!(look(&script, "src/age.ts", "file\n"), None);
        assert_eq!(look(&script, "src/page.tsx", ""), None);
        assert_eq!(look("cat src/page.ts", "src/page.ts", "by hand"), None);
        for broken in ["x='oops", "x=\"oops", "x=`oops"] {
            let cmd = format!("{broken}\ncat > $P/info <<E\ntext\nE");
            assert_eq!(look(&cmd, "src/info", "new"), Some(Evidence::Names));
        }
        assert_eq!(
            look("cat > $out <<EOF\ncomplete\nEOF", "a", "complete\n"),
            Some(Evidence::Names)
        );
        let mut shell = Shell::new("a", "1", &script, Path::new(ROOT), 0);
        shell.background = true;
        let change = Change {
            path: "src/page.ts",
            bytes: Some(b"whole file\n"),
            before: "",
            formatted: false,
        };
        assert_eq!(shell.evidence(Path::new(ROOT), &change), None);
    }

    #[test]
    fn run_heredoc_scripts_in_the_callers_directory() {
        use Evidence::*;
        let rename = include_str!("../tests/fixtures/case3-rename-script.sh");
        assert_eq!(look(rename, "src/app/page.tsx", "<Surface/>"), Some(Writes));
        assert_eq!(look(rename, "src/app/page.tsx", "<Other/>"), Some(Sweep));
        assert_eq!(look(rename, "src/components/ui/surface.tsx", "moved"), Some(Writes));
        assert_eq!(look(rename, "docs/personal.md", "an unrelated edit"), None);
        let write = "S=../scratch; cat > $S/task <<'SCRIPT'\ncd src; cat > result <<'E'\nvalue\nE\nSCRIPT\n";
        assert_eq!(look(write, "src/result", "value\n"), None);
        for run in ["bash $S/task", "sh $S/task", "zsh $S/task", "./../scratch/task"] {
            let cmd = format!("{write}{run}");
            assert_eq!(look(&cmd, "src/result", "value\n"), Some(Exact), "{run}");
            assert_eq!(look(&cmd, "src/result", "by hand\n"), None, "{run}");
            assert_eq!(look(&cmd, "other", "value\n"), None, "{run}");
            // An earlier command may have written the script.
            let opaque = format!("echo hi > report; {run}");
            assert_eq!(look(&opaque, "src/result", "value\n"), Some(Unclear), "{run}");
        }
        let overwritten = format!("{write}echo true > $S/task; bash $S/task");
        assert_eq!(look(&overwritten, "src/result", "value\n"), None);
        for write in [
            "echo 'touch src/result' > task",
            "printf '%s' 'touch src/result' > task",
            "tee task <<'END'\ntouch src/result\nEND",
        ] {
            assert_eq!(look(&format!("{write}\n./task"), "src/result", ""), Some(Writes));
        }
        let recursive = "cat > x <<'E'\n./x\nE\n./x";
        assert_eq!(look(recursive, "some/file", "value\n"), Some(Unclear));
    }

    /// Thirty-one edits of one script once counted as the person's: it named some files in full,
    /// and the others with a variable in front.
    #[test]
    fn a_script_that_puts_paths_together() {
        use Evidence::*;
        let script = |body: &str| format!("python3 - <<'E'\n{body}\nE");
        let mixed = script("C='src/ui/'\nsub('lib/a.ts', [])\nsub(C+'shell/menu.tsx', [])");
        assert_eq!(look(&mixed, "lib/a.ts", "x"), Some(Names));
        assert_eq!(look(&mixed, "src/ui/shell/menu.tsx", "x"), Some(Names));
        assert_eq!(look(&mixed, "src/ui/hell/menu.tsx", "x"), Some(Unclear));
        let route = script("sub('lib/a.ts')\nsub(A+'boards/[id]/page.tsx')");
        assert_eq!(look(&route, "src/app/boards/[id]/page.tsx", "x"), Some(Names));
        for body in [
            "sub('lib/a.ts')\nfor n in ['menu', 'bar']: sub(f'src/{n}.tsx')",
            "sub('lib/a.ts')\nfor n in ['menu', 'bar']: sub('src/' + n + '.tsx')",
            "sub('lib/a.ts')\nfor p in glob.glob('src/*.tsx'): sub(p)",
        ] {
            assert_eq!(look(&script(body), "src/menu.tsx", "x"), Some(Unclear), "{body}");
        }
        // Only text with a slash in it.
        let plain = script("sub('lib/a.ts', [('<b>a</b>', '// 50% of a and/or b')])");
        assert_eq!(look(&plain, "src/menu.tsx", "by hand"), None);
        let sed = "sed -i 's/a/b/' src/ui/{menu,bar}.tsx";
        assert_eq!(look(sed, "src/ui/bar.tsx", "x"), Some(Writes));
        assert_eq!(look(sed, "src/ui/else.tsx", "x"), None);
    }

    /// Both stood beside other agents' edits for minutes and took away their author.
    #[test]
    fn waiting_for_a_commit_writes_nothing() {
        use Evidence::*;
        for cmd in [
            "until git cat-file -e HEAD:src/a.ts 2>/dev/null; do sleep 3; done; git log --oneline | head -4",
            "timeout 1500 bash -c 'until git ls-files --error-unmatch src/a.ts >/dev/null 2>&1; do sleep 5; done'",
            "while ! git merge-base --is-ancestor abc HEAD; do sleep 1; done",
        ] {
            assert_eq!(look(cmd, "src/a.ts", "new"), None, "{cmd}");
            assert_eq!(look(cmd, "src/b.ts", "new"), None, "{cmd}");
        }
        let cmd = "timeout 60 bash -c 'cd src && echo hi > a.ts; ./gen'";
        assert_eq!(look(cmd, "src/a.ts", "hi\n"), Some(Writes));
        assert_eq!(look(cmd, "src/b.ts", "x"), Some(Unclear));
        assert_eq!(look("git checkout -- .", "src/b.ts", "x"), look("git stash", "src/b.ts", "x"));
        assert!(look("git stash", "src/b.ts", "x").is_some());
    }

    #[test]
    fn interpreted_scripts_are_code_only_when_invoked() {
        use Evidence::*;
        for (program, file, body) in [
            ("node", "fix.mjs", "fs.writeFileSync('src/item.ts', text)"),
            ("python", "fix.py", "open('src/item.ts','w').write(text)"),
            ("python3", "fix.py", "open('src/item.ts','w').write(text)"),
            ("perl", "fix.pl", "open(F, '>', 'src/item.ts');"),
        ] {
            let write = format!("cat > ../{file} <<'END'\n{body}\nEND\n");
            let run = format!("{program} ../{file}");
            assert_eq!(look(&write, "src/item.ts", "manual"), None, "{run}");
            assert_eq!(look(&run, "src/item.ts", "new"), Some(Unclear), "{run}");
            let cmd = write + &run;
            assert_eq!(look(&cmd, "src/item.ts", "new"), Some(Names), "{run}");
            assert_eq!(look(&cmd, "docs/personal.md", "manual"), None, "{run}");
        }
    }

    #[test]
    fn a_signature_is_a_comment_or_not_there() {
        for command in [
            "./land.sh",
            "cat <<E | sh\ncfork status\nE",
            "sh <<-'E'\n\tcfork status\n\tE",
            "echo $((1 << 2)); ./land.sh",
            "echo a\\\\",
            "./land.sh # it's done",
            "printf '# cfork agent %s' x | ./land.sh",
        ] {
            let new = sign(command, "a1-b_2").expect(command);
            assert_eq!(signed(&new), Some((command, "a1-b_2")));
            // As a process shows it, with what Claude Code puts around it.
            let line = format!("bash -c {PASSED_ON}: && eval '{new}' < /dev/null && pwd -P");
            assert_eq!(signer(&line), Some("a1-b_2"));
            assert_eq!(signer(&line.replace('\n', "?")), Some("a1-b_2"));
            // While it gets the project read-only.
            let front = format!("{}{PASSED_ON}", confining("/work/my shop", "/opt/cfork"));
            let line = format!("/opt/cfork confine /work/my shop -- {line}");
            let line = line.replace(PASSED_ON, &front);
            assert_eq!(signer(&line), Some("a1-b_2"));
        }
        for command in ["./land.sh \\", "sh <<E", "sh <<E\ncfork status", "sh <<A <<B\nA\nx"] {
            assert_eq!(sign(command, "a1"), None, "{command}");
        }
        assert_eq!(signer(&format!("bash -c {PASSED_ON}: && eval ./land.sh")), None);
    }

    #[test]
    fn what_is_in_front_is_there_once() {
        let of = |root: &str| format!("{}{PASSED_ON}", confining(root, "/opt/it's/cfork"));
        let (old, new) = (of("/work/old"), of("/work/new"));
        assert_eq!(in_front("", &new), new);
        assert_eq!(in_front("export A=1", &new), format!("export A=1\n{new}"));
        let (both, mixed) = (format!("{old}{new}"), format!("{PASSED_ON}{new}"));
        for before in [PASSED_ON, &old, &new, &both, &mixed] {
            let before = format!("export A=1\n{before}export B=2\n");
            let after = in_front(&before, &new);
            assert_eq!(after.matches(FROM_HERE).count(), 1, "{before}");
            assert_eq!(after.matches(PASSED_ON).count(), 1, "{before}");
            assert!(after.contains(&new) && after.starts_with("export A=1\n"), "{before}");
            assert!(after.contains("export B=2\n"), "{before}");
            assert_eq!(in_front(&after, &new), after);
            // With the ordinary cfork again.
            assert_eq!(in_front(&after, PASSED_ON).matches(FROM_HERE).count(), 0, "{before}");
        }
    }

    #[test]
    fn what_may_call_cfork() {
        for command in [
            "cfork status",
            "cfork-relay status",
            "./ls",
            "make",
            "npm run check",
            "git push",
            "git -c x=y status",
            "ls && ./land.sh",
            "if true; then ./land.sh; fi",
            "echo $(./land.sh)",
            "echo \"`./land.sh`\"",
            "diff <(./a.sh) b",
            "find . -exec ./land.sh {} +",
            "ls | xargs -n1 ./land.sh",
            "A=1 nohup ./land.sh &",
            "cat x | sh",
            ". ./land.sh",
            "unknown",
        ] {
            assert!(may_call(command), "{command}");
        }
        for command in ["", "ls -la", "cd src && git diff | head", "A=1; echo $A", "rm -rf out # x"]
        {
            assert!(!may_call(command), "{command}");
        }
    }

    #[test]
    fn odd_input_ends() {
        for c in
            ["cat <<", "cat <<E", "'", "\"$", "$(", "a \\", "> ", "((", "))", "${", "`x", "&", ""]
        {
            parse(c, Path::new("/"));
        }
    }
}
