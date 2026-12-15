//! `cfork mcp`: the same file operations as tools of their own, for harnesses whose built-in
//! tools have no hooks. Speaks MCP over stdio.

use crate::client;
use crate::repo::Repo;
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

fn tools() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let tool = |name: &str, about: &str, properties: Value, required: Value| {
        json!({ "name": name, "description": about, "inputSchema": {
            "type": "object", "properties": properties, "required": required } })
    };
    json!([
        tool(
            "read",
            "Read a file of the project you share with other agents.",
            json!({
                "path": text("Path in the project"),
                "offset": { "type": "integer", "description": "First line, from 1" },
                "limit": { "type": "integer", "description": "Number of lines" },
            }),
            json!(["path"])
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
            json!(["path", "old_string", "new_string"])
        ),
        tool(
            "write",
            "Write a whole file. Changes others made since you read it are kept.",
            json!({
                "path": text("Path in the project"), "content": text("The new content"),
            }),
            json!(["path", "content"])
        ),
        tool(
            "status",
            "Who else is working in this project, on what, and open clashes.",
            json!({}),
            json!([])
        ),
        tool(
            "why",
            "Who wrote a line and what it replaced.",
            json!({ "place": text("path:line") }),
            json!(["place"])
        ),
        tool(
            "tell",
            "Send a message to another agent.",
            json!({
                "to": text("Its branch name, or `all`"), "text": text("The message"),
            }),
            json!(["to", "text"])
        ),
    ])
}

pub fn run(repo: &Repo) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(message) = serde_json::from_str::<Value>(&line?) else { continue };
        let Some(id) = message.get("id").filter(|i| !i.is_null()) else { continue };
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
                args["call"] = params["_meta"]["claudecode/toolUseId"].clone();
                let name = params["name"].as_str().unwrap_or_default();
                let (text, failed) =
                    if tools().as_array().is_some_and(|t| t.iter().any(|t| t["name"] == name)) {
                        match client::ask(repo, name, args) {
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
