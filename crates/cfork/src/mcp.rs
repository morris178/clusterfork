//! `cfork mcp`: the same file operations as tools of their own, for harnesses whose built-in
//! tools have no hooks. Speaks MCP over stdio.

use crate::client;
use crate::daemon::{program, replaced};
use crate::relay;
use crate::repo::Repo;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

fn tools() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let tool = |name: &str, about: &str, properties: Value, required: Value| {
        json!({ "name": name, "description": about, "inputSchema": {
            "type": "object", "properties": properties, "required": required } })
    };
    let mut all = vec![
        tool(
            "read",
            "Read a file of the project you share with other agents.",
            json!({
                "path": text("Path in the project"),
                "offset": { "type": "integer", "description": "First line, from 1" },
                "limit": { "type": "integer", "description": "Number of lines" },
            }),
            json!(["path"]),
        ),
        tool(
            "edit",
            "Replace text in a file. Works from the version you read even if others have \
              changed the file since; their changes are kept and merged.",
            json!({
                "path": text("Path in the project"),
                "old_string": text("Text to replace, exactly as you read it"),
                "new_string": text("Text to put there"),
                "replace_all": { "type": "boolean" },
            }),
            json!(["path", "old_string", "new_string"]),
        ),
        tool(
            "write",
            "Write a whole file. Changes others made since you read it are kept.",
            json!({
                "path": text("Path in the project"), "content": text("The new content"),
            }),
            json!(["path", "content"]),
        ),
        tool(
            "status",
            "Who else is working in this project, on what, and open clashes.",
            json!({}),
            json!([]),
        ),
        tool(
            "why",
            "Who wrote a line and what it replaced.",
            json!({ "place": text("path:line") }),
            json!(["place"]),
        ),
        tool(
            "tell",
            "Send a message to another agent.",
            json!({
                "to": text("Its branch name, or `all`"), "text": text("The message"),
            }),
            json!(["to", "text"]),
        ),
    ];
    if relay::ON {
        const ONLY: &str =
            " Shell commands see the project read-only. Use this tool to request a change.";
        for tool in all.iter_mut().filter(|t| t["name"] == "edit" || t["name"] == "write") {
            let about = tool["description"].as_str().unwrap_or_default();
            tool["description"] = format!("{about}{ONLY}").into();
            let input = &mut tool["inputSchema"];
            if input["properties"]["content"].is_object() {
                input["properties"]["executable"] =
                    json!({ "type": "boolean", "description": "Make it executable" });
                continue;
            }
            input["properties"]["edits"] = json!({
                "type": "array",
                "description": "Instead of old_string and new_string: several edits, one after the \
                                other. Either all of them are done or none",
                "items": {
                    "type": "object",
                    "properties": {
                        "old_string": text("Text to replace"),
                        "new_string": text("Text to put there"),
                        "replace_all": { "type": "boolean" },
                    },
                    "required": ["old_string", "new_string"],
                },
            });
            input["required"] = json!(["path"]);
        }
        all.push(tool(
            "delete",
            "Delete a file of the project.",
            json!({ "path": text("Path in the project") }),
            json!(["path"]),
        ));
        all.push(tool(
            "move",
            "Move or rename a file or folder of the project. Its history goes along.",
            json!({
                "from": text("Path in the project"),
                "to": text("The new path, or a folder that is there to put it in"),
            }),
            json!(["from", "to"]),
        ));
    }
    all.into()
}

/// Has the program that was installed in place of this one answer. A session keeps its server for
/// as long as it lasts, and no agent can start that again.
fn by_the_new_one(repo: &Repo, message: &str) -> Result<String> {
    let mut command = Command::new(&program().0);
    command.arg("-C").arg(&repo.root).arg("mcp");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    // Closed after that, so it ends with its answer.
    writeln!(child.stdin.take().context("no input")?, "{message}")?;
    let answer = String::from_utf8(child.wait_with_output()?.stdout)?;
    ensure!(serde_json::from_str::<Value>(&answer).is_ok(), "no answer");
    Ok(answer.trim_end().into())
}

pub fn run(repo: &Repo) -> Result<()> {
    // Where it is and which build, before another one takes its place.
    program();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = message.get("id").filter(|i| !i.is_null()) else { continue };
        if replaced()
            && let Ok(answer) = by_the_new_one(repo, &line)
        {
            writeln!(out, "{answer}")?;
            out.flush()?;
            continue;
        }
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "cfork", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let mut args = params["arguments"].clone();
                if !args.is_object() {
                    args = json!({});
                }
                let meta = &params["_meta"];
                let claude = &meta["claudecode/toolUseId"];
                let codex = relay::ON
                    && !claude.is_string()
                    && ["callId", "threadId", "sessionId"].iter().any(|k| meta[*k].is_string());
                args["call"] = if codex {
                    // A shared server need only have unique call ids within a thread.
                    match (meta["threadId"].as_str(), meta["callId"].as_str()) {
                        (Some(t), Some(c)) if !t.is_empty() && !c.is_empty() => {
                            format!("codex:{t}:{c}").into()
                        }
                        _ => meta["callId"].clone(),
                    }
                } else {
                    claude.clone()
                };
                let name = params["name"].as_str().unwrap_or_default();
                let (text, failed) =
                    if tools().as_array().is_some_and(|t| t.iter().any(|t| t["name"] == name)) {
                        match client::ask_from(repo, name, args, codex.then_some(meta)) {
                            Ok(r) => (r.text, false),
                            Err(e) => (format!("{e:#}"), true),
                        }
                    } else {
                        (format!("no tool {name}"), true)
                    };
                Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": failed }))
            }
            other => Err(format!("unknown method {other}")),
        };
        let answer = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(text) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": text } })
            }
        };
        writeln!(out, "{answer}")?;
        out.flush()?;
    }
    Ok(())
}
