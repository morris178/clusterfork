//! What it takes to judge a run afterwards: how long agents waited, what they were told, which
//! clashes there were and how long they stayed open. Edits are in the log; this is the rest.

use crate::core::{Core, UNATTRIBUTED, UPSTREAM};
use crate::relay::{CFORK, cfork};
use crate::util::{self, plural};
use anyhow::Result;
use cfork_core::{Clash, Event, FileId, Id};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// One thing that happened. The kinds:
/// - `hook`: a hook call. `tool` is the tool or the event, `micros` what the agent waited, start
///   of the process included, `size` the part of it spent in the daemon.
/// - `note`: text given to an agent. `size` in bytes, `detail` the text.
/// - `clash`, `settled`: `detail` is the id; for `clash` `tool` names the winners.
/// - `read`: `tool` is `first`, `changed` or `same`, after what the agent already knew.
/// - `refused`: an edit a tool refused. `detail` says what became of it.
/// - `command`: `cfork <tool>` run by an agent.
/// - `check`: `detail` contains the view, tree, timings and outcome without the command or its output.
/// - `wrong`: the engine did not record what was written.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Measure {
    pub time: i64,
    pub kind: String,
    pub agent: String,
    pub tool: String,
    pub path: String,
    pub micros: i64,
    pub size: i64,
    pub detail: String,
}

impl Measure {
    pub fn new(kind: &str, agent: &str) -> Measure {
        let (kind, agent) = (kind.into(), agent.into());
        Measure { time: util::now_ms(), kind, agent, ..Measure::default() }
    }

    pub fn tool(mut self, tool: &str) -> Measure {
        self.tool = tool.into();
        self
    }

    pub fn path(mut self, path: &str) -> Measure {
        self.path = path.into();
        self
    }

    pub fn size(mut self, size: usize) -> Measure {
        self.size = size as i64;
        self
    }

    pub fn detail(mut self, detail: &str) -> Measure {
        self.detail = detail.into();
        self
    }
}

/// Median, 95% and largest.
fn spread(values: &mut [i64]) -> [i64; 3] {
    values.sort_unstable();
    let at = |share: usize| values.get(values.len().saturating_sub(1) * share / 100).copied();
    [50, 95, 100].map(|s| at(s).unwrap_or(0))
}

fn time(ms: i64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 120_000 {
        format!("{} s", ms / 1000)
    } else if ms < 7_200_000 {
        format!("{} min", ms / 60_000)
    } else {
        format!("{} h {} min", ms / 3_600_000, ms / 60_000 % 60)
    }
}

fn millis(micros: i64) -> String {
    format!("{:.1} ms", micros as f64 / 1000.0)
}

fn bytes(n: i64) -> String {
    if n < 2048 { format!("{n} bytes") } else { format!("{:.1} KB", n as f64 / 1024.0) }
}

#[derive(Default, Serialize)]
struct Row {
    edits: usize,
    files: BTreeSet<u32>,
    refused: usize,
    lost: usize,
    won: usize,
    notes: usize,
    note_bytes: i64,
    reads: usize,
    /// Of files it had read before and that had not changed since.
    needless: usize,
    waited: i64,
}

impl Core {
    pub fn measure(&mut self, m: Measure) {
        self.measures.push(m);
    }

    /// Notes which clashes are new and which are gone.
    pub fn measure_clashes(&mut self, open: &[Clash]) {
        let now: BTreeSet<Id> = open.iter().map(|c| c.loser).collect();
        let who = |core: &Core, id: Id| {
            core.model.edit(id).map_or("base".to_string(), |(e, _)| e.by.author.clone())
        };
        let new: Vec<&Clash> = open.iter().filter(|c| !self.open.contains_key(&c.loser)).collect();
        for c in new {
            let winners: BTreeSet<String> = c.winners.iter().map(|&w| who(self, w)).collect();
            let winners = winners.into_iter().collect::<Vec<_>>().join(", ");
            let m = Measure::new("clash", &who(self, c.loser)).tool(&winners).path(&c.path);
            let m = m.detail(&self.clash_id(c.loser));
            self.measure(m);
        }
        let gone: Vec<Id> = self.open.keys().filter(|l| !now.contains(l)).copied().collect();
        for loser in gone {
            let by = match self.model.event(self.model.pos()) {
                Some((Event::Edit(e), _)) => e.by.author.clone(),
                Some((Event::Yield { by, .. }, _)) => format!("{by}, yielding"),
                Some((Event::Hide { by, .. } | Event::Unhide { by, .. }, _)) => by.clone(),
                _ => String::new(),
            };
            let m = Measure::new("settled", &by).detail(&self.clash_id(loser));
            self.measure(m);
        }
    }

    pub fn report(&mut self, since: i64) -> Result<(String, Value)> {
        self.save();
        let all: Vec<Measure> = self.model.store.measures(since)?;
        let edits = self.model.store.all_events(since)?;
        let of = |kind: &'static str| all.iter().filter(move |m| m.kind == kind);
        let mut rows: BTreeMap<String, Row> = BTreeMap::new();
        let mut hows: BTreeMap<String, usize> = BTreeMap::new();
        let mut times: Vec<i64> = all.iter().map(|m| m.time).collect();
        let mut events = Vec::new();
        let files = self.model.files(&self.model.merged());
        let paths: BTreeMap<FileId, String> = files.into_iter().map(|(p, f)| (f, p)).collect();
        for (label, event, meta) in &edits {
            let Event::Edit(e) = event else { continue };
            times.push(meta.time);
            let row = rows.entry(e.by.author.clone()).or_default();
            row.edits += 1;
            row.files.insert(e.file.0);
            let how = match (&e.by.author[..], &meta.how[..]) {
                (UNATTRIBUTED, _) => "of unclear origin",
                (UPSTREAM | "git", _) | (_, "git") => "by Git",
                (
                    _,
                    "edit" | "write" | "multiedit" | "notebookedit" | "patch" | "mcp" | "request",
                ) => "by edit tools",
                (_, "recovered") => "recovered after a tool refused",
                (_, "shell") => "by shell commands",
                // Mostly what a generator or an install made, and often a lot at once.
                (_, "run") => concat!("by `", cfork!(), " run`"),
                (_, "init") => "already there",
                _ => "by people",
            };
            *hows.entry(how.into()).or_default() += 1;
            // Files are numbered afresh in every log; those of older ones are not looked up.
            let path = self.model.parse_label(label).map(|id| {
                paths.get(&e.file).cloned().unwrap_or_else(|| self.model.path_of_edit(id))
            });
            events.push(json!({
                "id": label, "path": path, "time": meta.time, "author": e.by.author, "branch": e.by.branch,
                "how": meta.how, "call": meta.call, "guess": meta.guess,
            }));
        }
        // Clashes with both their times.
        let mut clashes: Vec<Value> = Vec::new();
        let mut lasted: Vec<i64> = Vec::new();
        let (mut opened, mut still) = (0, 0);
        for c in of("clash") {
            opened += 1;
            let end = of("settled").find(|s| s.detail == c.detail && s.time >= c.time);
            lasted.extend(end.map(|e| e.time - c.time));
            still += usize::from(end.is_none());
            rows.entry(c.agent.clone()).or_default().lost += 1;
            for winner in c.tool.split(", ") {
                rows.entry(winner.into()).or_default().won += 1;
            }
            clashes.push(json!({
                "id": c.detail, "path": c.path, "loser": c.agent, "winners": c.tool,
                "opened": c.time, "settled": end.map(|e| e.time), "by": end.map(|e| &e.agent),
            }));
        }
        let mut sizes: Vec<i64> = Vec::new();
        for n in of("note") {
            let row = rows.entry(n.agent.clone()).or_default();
            (row.notes, row.note_bytes) = (row.notes + 1, row.note_bytes + n.size);
            sizes.push(n.size);
        }
        let mut waits: Vec<i64> = Vec::new();
        for h in of("hook") {
            rows.entry(h.agent.clone()).or_default().waited += h.micros;
            waits.push(h.micros);
        }
        for r in of("read") {
            let row = rows.entry(r.agent.clone()).or_default();
            row.reads += 1;
            row.needless += usize::from(r.tool == "same");
        }
        for r in of("refused") {
            rows.entry(r.agent.clone()).or_default().refused += 1;
        }
        rows.remove("base");
        // Sessions have a provisional name until their first prompt.
        rows.retain(|_, r| r.edits + r.notes + r.reads + r.refused + r.lost + r.won > 0);
        let length = times.iter().max().unwrap_or(&0) - times.iter().min().unwrap_or(&0);
        let agents: BTreeSet<&String> =
            of("hook").map(|h| &h.agent).filter(|a| rows.contains_key(*a)).collect();

        let mut out = format!("{}, {}\n", time(length), plural(agents.len(), "agent"));
        let total: usize = hows.values().sum();
        let mut by: Vec<(&String, &usize)> = hows.iter().collect();
        by.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let by: Vec<String> = by.iter().map(|(how, n)| format!("{n} {how}")).collect();
        let mut line = |name: &str, text: String| out.push_str(&format!("{name:<10}{text}\n"));
        line("edits", format!("{total}: {}", by.join(", ")));
        let wrong = of("wrong").count();
        if wrong > 0 {
            line("", format!("{wrong} NOT recorded as written; see `{CFORK} report --json`"));
        }
        let lost_refusals = of("refused").filter(|r| r.detail == "no copy fits").count();
        let refused = of("refused").count();
        line("refused", format!("{refused} edits by the tool, {lost_refusals} of them for good"));
        let [mid, _, most] = spread(&mut lasted);
        let mut text = format!("{opened} opened");
        if !lasted.is_empty() {
            text.push_str(&format!(
                ", {} settled after {} (median), {} (longest)",
                lasted.len(),
                time(mid),
                time(most)
            ));
        }
        if still > 0 {
            text.push_str(&format!(", {still} still open"));
        }
        line("clashes", text);
        let [mid, _, most] = spread(&mut sizes);
        line(
            "notes",
            format!(
                "{}, {} in all, {} (median), {} (largest)",
                sizes.len(),
                bytes(sizes.iter().sum()),
                bytes(mid),
                bytes(most)
            ),
        );
        let tells = of("command").filter(|c| c.tool == "tell").count();
        let whys = of("command").filter(|c| c.tool == "why").count();
        let why = plural(whys, &format!("`{CFORK} why`"));
        line("asked", format!("{}, {why}", plural(tells, "message")));
        let reads = of("read").count();
        let again = |what: &'static str| of("read").filter(move |r| r.tool == what).count();
        line(
            "reads",
            format!(
                "{reads}, {} of a file read before that had changed, {} where nothing was new",
                again("changed"),
                again("same")
            ),
        );
        let [mid, high, most] = spread(&mut waits);
        line(
            "waiting",
            format!(
                "{} hook calls, {} (median), {} (95%), {} (longest), {} in all",
                waits.len(),
                millis(mid),
                millis(high),
                millis(most),
                time(waits.iter().sum::<i64>() / 1000)
            ),
        );
        let checks: Vec<Value> = of("check")
            .filter_map(|m| {
                let mut item: Value = serde_json::from_str(&m.detail).ok()?;
                item["by"] = json!(m.agent);
                item["finished"] = m.time.into();
                Some(item)
            })
            .collect();
        if !checks.is_empty() {
            let sum = |name: &str| time(checks.iter().filter_map(|m| m[name].as_i64()).sum());
            let saved = checks
                .iter()
                .filter(|m| m["result"] == "joined" || m["result"] == "reused")
                .count();
            let stale = checks.iter().filter(|m| m["result"] == "superseded").count();
            line(
                "checks",
                format!(
                    "{} attempts, {} queued, {} setup, {} running, {saved} shared results, {stale} superseded",
                    checks.len(),
                    sum("queue_ms"),
                    sum("setup_ms"),
                    sum("run_ms")
                ),
            );
        }
        let width = rows.keys().map(String::len).max().unwrap_or(0).max(5);
        out.push_str(&format!(
            "\n{:width$}  edits  files  refused  lost/won  notes         reads  needless  waited\n",
            ""
        ));
        for (name, r) in &rows {
            out.push_str(&format!(
                "{name:width$}  {:>5}  {:>5}  {:>7}  {:>8}  {:<12}  {:>5}  {:>8}  {}\n",
                r.edits,
                r.files.len(),
                r.refused,
                format!("{}/{}", r.lost, r.won),
                format!("{}, {}", r.notes, bytes(r.note_bytes).replace(" bytes", " B")),
                r.reads,
                r.needless,
                time(r.waited / 1000),
            ));
        }
        if still > 0 {
            out.push_str("\nopen clashes:\n");
            for c in clashes.iter().filter(|c| c["settled"].is_null()) {
                let field = |n: &str| c[n].as_str().unwrap_or_default().to_string();
                out.push_str(&format!(
                    "  {} {}: {} lost to {}\n",
                    field("id"),
                    field("path"),
                    field("loser"),
                    field("winners")
                ));
            }
        }
        let data = json!({
            "length": length, "agents": rows, "clashes": clashes, "edits": events,
            "measures": all, "checks": checks,
        });
        Ok((out, data))
    }
}
