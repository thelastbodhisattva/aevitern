use crate::codemode::CodemodeEngine;
use evitern_core::{EviternError, Result};
use serde_json::{Value, json};
use std::path::Path;

/// Quote- and escape-aware shell segment splitter (handles `\|`, `\;`, `\&`, `'...'`, `"..."`).
pub fn split_shell_segments(cmd: &str, split_parens: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in cmd.chars() {
        if escaped {
            cur.push('\\');
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
            continue;
        }
        let is_sep = !in_single
            && !in_double
            && (matches!(ch, ';' | '|' | '&' | '\n' | '\r')
                || (split_parens && matches!(ch, '(' | ')' | '`')));
        if is_sep {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        } else {
            cur.push(ch);
        }
    }
    if escaped {
        cur.push('\\');
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Single-pass `git status --porcelain -z` delta check for fast post-mutation path discovery.
pub fn git_status_changed_paths(root: &Path) -> Option<Vec<String>> {
    if !root.join(".git").exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain", "-z", "--untracked-files=normal"])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut paths = Vec::new();
    let mut it = out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(entry) = it.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let raw_path = &entry[3..];
        if let Ok(p) = std::str::from_utf8(raw_path) {
            paths.push(p.replace('\\', "/"));
        }
        // Renames/copies in `-z` format emit a second NUL-terminated source path.
        if matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C') {
            let _ = it.next();
        }
    }
    Some(paths)
}

fn fn_schema(name: &str, desc: &str, props: Value, req: &[&str]) -> Value {
    let mut params = json!({"type": "object", "properties": props});
    if !req.is_empty() {
        params["required"] = json!(req);
    }
    json!({"type": "function", "function": {"name": name, "description": desc, "parameters": params}})
}

/// Returns OpenAI/Anthropic-compatible JSON tool definitions for the 9 first-class native
/// parallel wire tools, plus optional `call_mcp` and `codemode`.
pub fn native_wire_tool_schemas(include_mcp: bool, include_codemode: bool) -> Vec<Value> {
    let mut tools = vec![
        fn_schema(
            "read_files",
            "Read one or more files (optionally with line ranges and line-anchor hashes).",
            json!({"paths": {"type": "array", "items": {"type": "string"}}, "path": {"type": "string"}, "start_line": {"type": "integer"}, "end_line": {"type": "integer"}, "anchored": {"type": "boolean"}, "max_bytes_per_file": {"type": "integer"}}),
            &[],
        ),
        fn_schema(
            "grep",
            "Search workspace files with regex or literal queries.",
            json!({"queries": {"type": "array", "items": {"type": "string"}}, "query": {"type": "string"}, "pattern": {"type": "string"}, "patterns": {"type": "array", "items": {"type": "string"}}, "dir": {"type": "string"}, "glob": {"type": "string"}, "context_lines": {"type": "integer"}, "max_hits_per_query": {"type": "integer"}, "max_matches": {"type": "integer"}}),
            &[],
        ),
        fn_schema(
            "glob",
            "List workspace files matching an optional directory and glob pattern.",
            json!({"dir": {"type": "string"}, "glob": {"type": "string"}, "pattern": {"type": "string"}}),
            &[],
        ),
        fn_schema(
            "tx_patch",
            "Atomically apply one or more anchored/block edits across files with CAS rollback.",
            json!({"edits": {"type": "array", "items": {"type": "object"}}, "op": {"type": "string", "enum": ["create", "modify", "delete", "rename"]}, "path": {"type": "string"}, "from": {"type": "string"}, "content": {"type": "string"}, "symbol": {"type": "string"}, "search": {"type": "string"}, "replace": {"type": "string"}, "start": {"type": "string"}, "end": {"type": "string"}, "verify": {"type": "boolean"}, "skip_syntax_check": {"type": "boolean"}}),
            &[],
        ),
        fn_schema(
            "lsp",
            "Query language server (definition, references, hover_type, diagnostics).",
            json!({"action": {"type": "string", "enum": ["definition", "references", "hover_type", "diagnostics"]}, "path": {"type": "string"}, "line": {"type": "integer"}, "col": {"type": "integer"}, "limit": {"type": "integer"}}),
            &["action", "path"],
        ),
        fn_schema(
            "repo_map",
            "Query ranked symbol/file map of the repository.",
            json!({"query": {"type": "string"}, "limit": {"type": "integer"}}),
            &[],
        ),
        fn_schema(
            "run_cmd",
            "Execute a shell command in the workspace.",
            json!({"cmd": {"type": "string"}, "timeout_s": {"type": "integer"}}),
            &["cmd"],
        ),
        fn_schema(
            "spawn_agent",
            "Spawn isolated subagent(s) with fresh context and fold concise digest back.",
            json!({"requests": {"type": "array", "items": {"type": "object"}}, "max_turns": {"type": "integer"}}),
            &["requests"],
        ),
        fn_schema(
            "recall_history",
            "Recall verbatim historical turns from the durable SQLite session archive.",
            json!({"query": {"type": "string"}, "from_id": {"type": "integer"}, "to_id": {"type": "integer"}, "limit": {"type": "integer"}}),
            &[],
        ),
    ];
    if include_mcp {
        tools.push(fn_schema("call_mcp", "Invoke a configured MCP server tool.",
            json!({"server": {"type": "string"}, "name": {"type": "string"}, "tool": {"type": "string"}, "args": {"type": "object"}}), &[]));
    }
    if include_codemode {
        tools.push(fn_schema(
            "codemode",
            "Execute a sandboxed JavaScript pipeline composing tools.* and lsp.* in one turn.",
            json!({"code": {"type": "string"}}),
            &["code"],
        ));
    }
    tools
}

pub(crate) fn normalize_wire_tool(name: &str, args: &Value) -> Option<(&'static str, Value)> {
    match name {
        "read_files" => Some((
            if args.get("paths").is_some() {
                "read_files_batch"
            } else {
                "read_file"
            },
            args.clone(),
        )),
        "grep" => {
            if args.get("queries").is_some() || args.get("patterns").is_some() {
                Some(("grep_batch", args.clone()))
            } else if let Some(q) = args
                .get("query")
                .or_else(|| args.get("pattern"))
                .and_then(Value::as_str)
            {
                let mut m = args.as_object().cloned().unwrap_or_default();
                m.insert("queries".into(), json!([q]));
                Some(("grep_batch", Value::Object(m)))
            } else {
                Some(("grep_batch", args.clone()))
            }
        }
        "glob" => Some(("list_files", args.clone())),
        "tx_patch" => Some((
            if args.get("edits").is_some() {
                "tx_patch"
            } else if args.get("op").is_some() || args.get("symbol").is_some() {
                return Some(("tx_patch", json!({"edits": [args]})));
            } else if args.get("start").is_some() || args.get("start_anchor").is_some() {
                "edit_anchored"
            } else {
                "edit_block"
            },
            args.clone(),
        )),
        "lsp" => {
            let op = match args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("diagnostics")
            {
                "definition" => "lsp_definition",
                "references" => "lsp_references",
                "hover_type" => "lsp_hover_type",
                _ => "lsp_diagnostics",
            };
            Some((op, args.clone()))
        }
        "spawn_agent" => Some(("spawn_swarm", args.clone())),
        "recall_history" => Some(("recall_history", args.clone())),
        _ => None,
    }
}

/// Dispatches a native parallel wire tool call onto the shared hardened `HostCtx` primitives.
pub fn dispatch_native_wire_tool(
    engine: &CodemodeEngine,
    name: &str,
    args: &Value,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<Value> {
    if name == "codemode" {
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| EviternError::Config("codemode requires `code` string".into()))?;
        return Ok(serde_json::to_value(
            engine.eval_with_cancel(code, cancel)?,
        )?);
    }
    let (op, mapped) = normalize_wire_tool(name, args).unwrap_or((name, args.clone()));
    engine.dispatch_host_op(op, &mapped, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_shell_segments_respects_quotes_and_escaped_pipes() {
        let segs = split_shell_segments(r#"grep 'foo\|bar' a.txt | wc -l; echo "a;b|c""#, true);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].trim(), r#"grep 'foo\|bar' a.txt"#);
        assert_eq!(segs[1].trim(), "wc -l");
        assert_eq!(segs[2].trim(), r#"echo "a;b|c""#);
    }

    #[test]
    fn native_wire_tool_schemas_include_core_nine_and_optional_tools() {
        let base = native_wire_tool_schemas(false, false);
        assert_eq!(base.len(), 9);
        assert!(
            base.iter()
                .any(|t| t["function"]["name"] == "recall_history")
        );
        let full = native_wire_tool_schemas(true, true);
        assert_eq!(full.len(), 11);
    }
}
