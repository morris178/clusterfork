//! Fast local feedback only. Build the reverse graph from the immutable Git
//! tree in the CLI, outside the daemon lock and independent of later edits.
use crate::code::{self, Kind};
use crate::follow::{Files, Found, Project};
use crate::{kinds, landing, repo::Repo};
use anyhow::{Context, Result};
use cfork_core::FileId;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

pub fn suggest(repo: &Repo, mut args: Value) -> Result<ExitCode> {
    args["inspect"] = true.into();
    let plan = landing::prepare(repo, "check_prepare", &args)?;
    for path in select(repo, &plan.data, true)? {
        println!("{path}");
    }
    Ok(ExitCode::SUCCESS)
}

fn js(path: &str) -> bool {
    code::kind(path) == Some(Kind::Js)
}

fn broad(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    !js(path)
        || path.ends_with(".d.ts")
        || name.contains(".config.")
        || matches!(
            name.split('.').next(),
            Some(
                "setup"
                    | "globalSetup"
                    | "setupTests"
                    | "teardown"
                    | "instrumentation"
                    | "middleware"
            )
        )
        || path.split('/').any(|p| {
            matches!(
                p,
                "prisma" | "migrations" | "fixtures" | "__mocks__" | "generated" | "testing"
            )
        })
}

/// Return literal argv elements. An empty list means run the whole command.
pub fn select(repo: &Repo, plan: &Value, suggest: bool) -> Result<Vec<String>> {
    let full = |reason: &str| {
        if suggest {
            eprintln!(
                "cfork: no safe selection ({reason}). Pick focused tests for your changes and leave the full suite for final validation."
            );
        } else {
            eprintln!("cfork: running the full suite ({reason})");
        }
        Vec::new()
    };
    if plan["incomplete"] == true {
        return Ok(full("unread files"));
    }
    let changed: BTreeSet<String> = serde_json::from_value(plan["changes"].clone())?;
    if changed.is_empty() || changed.iter().any(|p| broad(p)) {
        return Ok(full("no isolated JS/TS changes"));
    }
    let tree = plan["tree"].as_str().context("missing check tree")?;
    let entries = repo.files(tree)?;
    let files: Files =
        entries.iter().enumerate().map(|(i, f)| (f.path.clone(), FileId(i as u32))).collect();
    if changed.iter().any(|p| !files.contains_key(p)) {
        return Ok(full("a file was removed or moved"));
    }
    let inputs =
        entries.iter().filter(|f| js(&f.path) || f.path.ends_with(".json")).collect::<Vec<_>>();
    let mut text = BTreeMap::new();
    for batch in inputs.chunks(128) {
        let oids = batch.iter().map(|f| f.oid.clone()).collect::<Vec<_>>();
        for (f, data) in batch.iter().zip(repo.blobs(&oids)?) {
            let Ok(source) = String::from_utf8(data) else {
                return Ok(full("unreadable source"));
            };
            text.insert(f.path.clone(), source);
        }
    }
    let project = Project::new(files, Box::new(|p| text.get(p).cloned()));
    let mut reverse: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut uncertain = BTreeSet::new();
    for (path, source) in text.iter().filter(|(p, _)| js(p)) {
        for import in &project.scan(path).imports {
            match project.resolve(path, import) {
                Found::Here(place) => {
                    for from in project.files_at(&place) {
                        reverse.entry(from).or_default().insert(path.clone());
                    }
                }
                Found::Elsewhere if !import.from.starts_with('.') => {}
                _ => {
                    uncertain.insert(path.clone());
                }
            }
        }
        let tokens = code::tokens(path, source);
        if tokens.windows(3).any(|w| {
            (w[0].is_name("require") || w[0].is_name("import"))
                && w[1].is("(")
                && w[2].what != code::What::Text
        }) {
            uncertain.insert(path.clone());
        }
    }
    let tests =
        text.keys().filter(|p| js(p) && kinds::is_test(p)).cloned().collect::<BTreeSet<_>>();
    let reach = |mut seen: BTreeSet<String>| {
        let mut todo = seen.iter().cloned().collect::<Vec<_>>();
        while let Some(file) = todo.pop() {
            for other in reverse.get(&file).into_iter().flatten() {
                if seen.insert(other.clone()) {
                    todo.push(other.clone());
                }
            }
        }
        seen
    };
    if !reach(uncertain).is_disjoint(&tests) {
        return Ok(full("unresolved imports in the test graph"));
    }
    // An uncovered change must not be hidden by a different, covered one.
    let mut chosen = BTreeSet::new();
    for path in changed {
        let dependents = reach(BTreeSet::from([path]));
        if dependents.is_disjoint(&tests) {
            return Ok(full("a change has no known test"));
        }
        chosen.extend(dependents.intersection(&tests).cloned());
    }
    eprintln!(
        "cfork: {} affected test files on {tree}. This is a focused check only",
        chosen.len()
    );
    Ok(chosen.into_iter().map(|p| format!("./{p}")).collect())
}
