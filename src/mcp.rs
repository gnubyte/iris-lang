//! `iris mcp`: a Model Context Protocol server over stdio.
//!
//! It lets any MCP-capable agent use the Iris toolchain as tools: learn the
//! language (`iris_primer`, `iris_api`), check and repair code
//! (`iris_check`, `iris_fix`), and run or test programs. Each tool call runs
//! the `iris` executable as a child process, so a misbehaving program cannot
//! take the server down.

use crate::json::Json;
use std::io::{BufRead, Write};

struct Tool {
    name: &'static str,
    description: &'static str,
    /// (parameter, description, required)
    params: &'static [(&'static str, &'static str, bool)],
}

const TOOLS: &[Tool] = &[
    Tool { name: "iris_primer", description: "The one-page description of the Iris language. Read this before writing Iris code.", params: &[] },
    Tool {
        name: "iris_api",
        description: "The built-in API of Iris (types, methods, namespaces). With `query`, only matching lines.",
        params: &[("query", "Text to search for, e.g. \"split\" or \"http\"", false)],
    },
    Tool {
        name: "iris_check",
        description: "Type-check an Iris program. Returns JSON diagnostics; each has a code, message, position, help and machine-applicable fixes.",
        params: &[("path", "Path of the .iris file", false), ("source", "Program text to check instead of a file", false)],
    },
    Tool {
        name: "iris_fix",
        description: "Apply every mechanical fix the compiler knows to a file, repeatedly, and report what is left.",
        params: &[("path", "Path of the .iris file (it is rewritten in place)", true)],
    },
    Tool {
        name: "iris_run",
        description: "Run an Iris program and return its output. Goals replay frozen artifacts; set `live` to true to allow model calls.",
        params: &[("path", "Path of the .iris file", true), ("args", "Program arguments, space separated", false), ("live", "\"true\" to allow model calls", false)],
    },
    Tool {
        name: "iris_test",
        description: "Run the `test` blocks of a program and verify its code goals. Returns JSON results.",
        params: &[("path", "Path of the .iris file", true)],
    },
    Tool { name: "iris_explain", description: "Explain a diagnostic code such as E0401.", params: &[("code", "The diagnostic code", true)] },
];

fn tool_list() -> Json {
    Json::Arr(
        TOOLS
            .iter()
            .map(|t| {
                let props: Vec<(String, Json)> = t.params.iter().map(|(n, d, _)| (n.to_string(), Json::obj(vec![("type", Json::str("string")), ("description", Json::str(*d))]))).collect();
                let required: Vec<Json> = t.params.iter().filter(|(_, _, r)| *r).map(|(n, _, _)| Json::str(*n)).collect();
                Json::obj(vec![
                    ("name", Json::str(t.name)),
                    ("description", Json::str(t.description)),
                    ("inputSchema", Json::obj(vec![("type", Json::str("object")), ("properties", Json::Obj(props)), ("required", Json::Arr(required))])),
                ])
            })
            .collect(),
    )
}

/// Run this executable with the given arguments and collect its output.
fn run_self(args: &[String]) -> (bool, String) {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return (false, format!("cannot locate the iris executable: {}", e)),
    };
    match std::process::Command::new(exe).args(args).env("IRIS_QUIET", "1").stdin(std::process::Stdio::null()).output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).to_string();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&err);
            }
            if text.trim().is_empty() {
                text = format!("(no output; exit code {})", out.status.code().unwrap_or(-1));
            }
            (out.status.success(), text)
        }
        Err(e) => (false, format!("cannot run iris: {}", e)),
    }
}

fn call_tool(name: &str, args: &Json) -> (bool, String) {
    let arg = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match name {
        "iris_primer" => (true, crate::driver::PRIMER.to_string()),
        "iris_api" => {
            let q = arg("query");
            run_self(&if q.is_empty() { vec!["api".to_string()] } else { vec!["api".to_string(), q] })
        }
        "iris_check" => {
            let source = arg("source");
            if !source.is_empty() {
                let path = std::env::temp_dir().join(format!("iris-mcp-{}.iris", std::process::id()));
                if let Err(e) = std::fs::write(&path, &source) {
                    return (false, format!("cannot write a temporary file: {}", e));
                }
                let r = run_self(&["check".to_string(), path.to_string_lossy().to_string(), "--json".to_string()]);
                let _ = std::fs::remove_file(&path);
                return r;
            }
            run_self(&["check".to_string(), arg("path"), "--json".to_string()])
        }
        "iris_fix" => run_self(&["fix".to_string(), arg("path")]),
        "iris_run" => {
            let mut a = vec!["run".to_string(), arg("path")];
            if arg("live") != "true" {
                a.push("--frozen".to_string());
            }
            let extra = arg("args");
            if !extra.trim().is_empty() {
                a.push("--".to_string());
                a.extend(extra.split_whitespace().map(|s| s.to_string()));
            }
            run_self(&a)
        }
        "iris_test" => run_self(&["test".to_string(), arg("path"), "--json".to_string(), "--frozen".to_string()]),
        "iris_explain" => run_self(&["explain".to_string(), arg("code")]),
        other => (false, format!("unknown tool `{}`", other)),
    }
}

fn reply(id: &Json, result: Json) -> Json {
    Json::obj(vec![("jsonrpc", Json::str("2.0")), ("id", id.clone()), ("result", result)])
}

fn error(id: &Json, code: i64, message: &str) -> Json {
    Json::obj(vec![("jsonrpc", Json::str("2.0")), ("id", id.clone()), ("error", Json::obj(vec![("code", Json::Int(code)), ("message", Json::str(message))]))])
}

/// Serve newline-delimited JSON-RPC on stdin/stdout until stdin closes.
pub fn serve() -> i32 {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg = match Json::parse(&line) {
            Ok(m) => m,
            Err(_) => {
                let _ = writeln!(stdout, "{}", error(&Json::Null, -32700, "parse error").dump());
                let _ = stdout.flush();
                continue;
            }
        };
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let Some(id) = msg.get("id").cloned() else { continue }; // notifications need no reply
        let params = msg.get("params").cloned().unwrap_or(Json::Obj(Vec::new()));
        let out = match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2024-11-05").to_string();
                reply(
                    &id,
                    Json::obj(vec![
                        ("protocolVersion", Json::str(version)),
                        ("capabilities", Json::obj(vec![("tools", Json::Obj(Vec::new()))])),
                        ("serverInfo", Json::obj(vec![("name", Json::str("iris")), ("version", Json::str(env!("CARGO_PKG_VERSION")))])),
                        ("instructions", Json::str("Iris is statically typed, compiled Python with measured LLM goals. Call iris_primer first; then write code and use iris_check / iris_fix until it is clean.")),
                    ]),
                )
            }
            "ping" => reply(&id, Json::Obj(Vec::new())),
            "tools/list" => reply(&id, Json::obj(vec![("tools", tool_list())])),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Json::Obj(Vec::new()));
                let (ok, text) = call_tool(name, &args);
                reply(&id, Json::obj(vec![("content", Json::Arr(vec![Json::obj(vec![("type", Json::str("text")), ("text", Json::str(text))])])), ("isError", Json::Bool(!ok))]))
            }
            _ => error(&id, -32601, "method not found"),
        };
        let _ = writeln!(stdout, "{}", out.dump());
        let _ = stdout.flush();
    }
    0
}
