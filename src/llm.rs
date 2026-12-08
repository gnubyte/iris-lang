//! LLM providers. Iris talks to models through a tiny text-in/text-out
//! interface so that any model can drive a goal: hosted APIs, local servers
//! (Ollama, llama.cpp, LM Studio, vLLM), a command line, a script of canned
//! replies (tests, replays), or a directory handoff (a human or another agent).
//!
//! Provider spec strings (goal setting `provider = "..."`, `--provider`, or IRIS_PROVIDER):
//!   anthropic                 Anthropic Messages API (ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN)
//!   openai:<base_url>         any OpenAI-compatible /chat/completions endpoint (OPENAI_API_KEY optional)
//!   cmd:<command line>        prompt text on stdin, completion on stdout
//!   cmdjson:<command line>    JSON request on stdin, completion on stdout
//!   script:<path>             canned replies separated by lines containing only `%%%`
//!   file:<dir>                writes request-N.md, waits for response-N.txt
//! Model prefixes pick a provider automatically: `claude-*`, `ollama/<name>`, `openai/<name>`, `lmstudio/<name>`.

use crate::json::Json;
use crate::net::http_request;
use std::collections::HashMap;
use std::sync::Mutex;

pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
const ANTHROPIC_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct LlmRequest {
    pub system: String,
    pub messages: Vec<ChatMessage>,
    pub model: String,
    pub max_tokens: i64,
    pub temperature: Option<f64>,
    pub effort: Option<String>,
    pub timeout_ms: u64,
    /// JSON Schema of the expected reply. Providers that support structured
    /// output constrain decoding with it, so the reply cannot be malformed.
    pub schema: Option<Json>,
}

#[derive(Clone, Debug, Default)]
pub struct LlmResponse {
    pub text: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub model: String,
}

#[derive(Clone, Debug)]
pub enum Provider {
    Anthropic { base_url: String },
    OpenAi { base_url: String },
    Command { argv: Vec<String>, json: bool },
    Script { path: String },
    File { dir: String },
}

impl Provider {
    pub fn describe(&self) -> String {
        match self {
            Provider::Anthropic { .. } => "anthropic".to_string(),
            Provider::OpenAi { base_url } => format!("openai:{}", base_url),
            Provider::Command { argv, .. } => format!("cmd:{}", argv.join(" ")),
            Provider::Script { path } => format!("script:{}", path),
            Provider::File { dir } => format!("file:{}", dir),
        }
    }

    /// Scripted and handoff providers are deterministic test doubles, not paid APIs.
    pub fn is_offline(&self) -> bool {
        matches!(self, Provider::Script { .. } | Provider::File { .. } | Provider::Command { .. })
    }
}

/// Mutable provider state shared across calls (script cursors, request counters, usage).
#[derive(Default)]
pub struct ProviderState {
    counters: Mutex<HashMap<String, usize>>,
    /// Set after a provider rejected a schema-constrained request; later requests go without one.
    pub schema_rejected: std::sync::atomic::AtomicBool,
    pub calls: Mutex<i64>,
    pub input_tokens: Mutex<i64>,
    pub output_tokens: Mutex<i64>,
}

impl ProviderState {
    fn next(&self, key: &str) -> usize {
        let mut c = self.counters.lock().unwrap();
        let n = c.entry(key.to_string()).or_insert(0);
        *n += 1;
        *n
    }
}

/// Split a command line into arguments (double/single quotes group words).
pub fn split_command(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

/// Decide which provider and model name to use.
/// `spec` is an explicit provider string; `model` may carry a routing prefix.
pub fn resolve(spec: Option<&str>, model: &str) -> Result<(Provider, String), String> {
    let model = if model.is_empty() { std::env::var("IRIS_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string()) } else { model.to_string() };
    if let Some(spec) = spec.filter(|s| !s.is_empty()) {
        let (kind, rest) = spec.split_once(':').unwrap_or((spec, ""));
        let bare = model.split_once('/').map(|(_, m)| m.to_string()).unwrap_or(model.clone());
        return match kind {
            "anthropic" => Ok((Provider::Anthropic { base_url: if rest.is_empty() { anthropic_base() } else { rest.trim_end_matches('/').to_string() } }, bare)),
            "openai" => {
                let base = if rest.is_empty() { std::env::var("OPENAI_BASE_URL").unwrap_or_else(|_| "https://api.openai.com/v1".to_string()) } else { rest.to_string() };
                Ok((Provider::OpenAi { base_url: base.trim_end_matches('/').to_string() }, bare))
            }
            "ollama" => Ok((Provider::OpenAi { base_url: "http://localhost:11434/v1".to_string() }, bare)),
            "cmd" | "cmdjson" => {
                let argv = split_command(rest);
                if argv.is_empty() {
                    return Err(format!("provider `{}` needs a command line, e.g. `cmd:ollama run qwen3`", kind));
                }
                Ok((Provider::Command { argv, json: kind == "cmdjson" }, model))
            }
            "script" => Ok((Provider::Script { path: rest.to_string() }, model)),
            "file" => Ok((Provider::File { dir: rest.to_string() }, model)),
            other => Err(format!("unknown provider `{}` (use anthropic, openai:<url>, ollama, cmd:<command>, cmdjson:<command>, script:<path> or file:<dir>)", other)),
        };
    }
    if let Some(name) = model.strip_prefix("ollama/") {
        return Ok((Provider::OpenAi { base_url: "http://localhost:11434/v1".to_string() }, name.to_string()));
    }
    if let Some(name) = model.strip_prefix("lmstudio/") {
        return Ok((Provider::OpenAi { base_url: "http://localhost:1234/v1".to_string() }, name.to_string()));
    }
    if let Some(name) = model.strip_prefix("openai/") {
        let base = std::env::var("OPENAI_BASE_URL").unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
        return Ok((Provider::OpenAi { base_url: base.trim_end_matches('/').to_string() }, name.to_string()));
    }
    if let Some(name) = model.strip_prefix("anthropic/") {
        return Ok((Provider::Anthropic { base_url: anthropic_base() }, name.to_string()));
    }
    if model.starts_with("claude") {
        return Ok((Provider::Anthropic { base_url: anthropic_base() }, model));
    }
    // Unknown model name: assume an OpenAI-compatible server if one is configured.
    if let Ok(base) = std::env::var("OPENAI_BASE_URL") {
        return Ok((Provider::OpenAi { base_url: base.trim_end_matches('/').to_string() }, model));
    }
    Err(format!(
        "do not know which provider serves model `{}`; set `provider = \"...\"` in the goal, pass --provider, or use a prefix such as `ollama/{}`",
        model, model
    ))
}

fn anthropic_base() -> String {
    std::env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| "https://api.anthropic.com".to_string()).trim_end_matches('/').to_string()
}

/// Flatten a request to plain text for command-line models.
fn flatten(req: &LlmRequest) -> String {
    let mut out = String::new();
    if !req.system.is_empty() {
        out.push_str(&req.system);
        out.push_str("\n\n");
    }
    let single_user = req.messages.len() == 1;
    for m in &req.messages {
        if single_user {
            out.push_str(&m.content);
        } else {
            out.push_str(&format!("### {}\n{}\n\n", if m.role == "user" { "USER" } else { "ASSISTANT" }, m.content));
        }
    }
    out
}

fn request_json(req: &LlmRequest) -> Json {
    Json::obj(vec![
        ("model", Json::str(req.model.clone())),
        ("system", Json::str(req.system.clone())),
        ("max_tokens", Json::Int(req.max_tokens)),
        ("messages", Json::Arr(req.messages.iter().map(|m| Json::obj(vec![("role", Json::str(m.role)), ("content", Json::str(m.content.clone()))])).collect())),
    ])
}

fn estimate_tokens(text: &str) -> i64 {
    (text.len() as i64 + 3) / 4
}

/// Hosted providers get the schema; if one rejects it (HTTP 400), the request is repeated without it.
fn with_schema_fallback(req: &LlmRequest, state: &ProviderState, call: impl Fn(&LlmRequest) -> Result<LlmResponse, String>) -> Result<LlmResponse, String> {
    use std::sync::atomic::Ordering;
    if req.schema.is_none() || state.schema_rejected.load(Ordering::Relaxed) {
        let mut plain = req.clone();
        plain.schema = None;
        return call(&plain);
    }
    match call(req) {
        Err(e) if e.contains("HTTP 400") || e.contains("HTTP 422") => {
            state.schema_rejected.store(true, Ordering::Relaxed);
            let mut plain = req.clone();
            plain.schema = None;
            call(&plain)
        }
        other => other,
    }
}

pub fn complete(provider: &Provider, req: &LlmRequest, state: &ProviderState) -> Result<LlmResponse, String> {
    // A slow model (a large local one, partly on the CPU) needs longer than a goal's default
    // two minutes per reply: IRIS_TIMEOUT (seconds) raises the limit of every request.
    let floor = std::env::var("IRIS_TIMEOUT").ok().and_then(|s| s.parse::<u64>().ok()).map(|s| s.saturating_mul(1000));
    let widened;
    let req = match floor {
        Some(ms) if ms > req.timeout_ms => {
            widened = LlmRequest { timeout_ms: ms, ..req.clone() };
            &widened
        }
        _ => req,
    };
    let mut resp = match provider {
        Provider::Anthropic { base_url } => with_schema_fallback(req, state, |r| anthropic(base_url, r))?,
        Provider::OpenAi { base_url } => with_schema_fallback(req, state, |r| openai(base_url, r))?,
        Provider::Command { argv, json } => {
            let input = if *json { request_json(req).dump() } else { flatten(req) };
            let (code, out, err) = crate::builtins::run_process(argv, &input).map_err(|e| format!("cannot run `{}`: {}", argv[0], e))?;
            if code != 0 && out.trim().is_empty() {
                return Err(format!("`{}` exited with code {}: {}", argv[0], code, err.trim()));
            }
            LlmResponse { text: out, ..LlmResponse::default() }
        }
        Provider::Script { path } => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read script `{}`: {}", path, e))?.replace("\r\n", "\n");
            let replies: Vec<&str> = text.split("\n%%%\n").collect();
            let n = state.next(&format!("script:{}", path));
            match replies.get(n - 1) {
                Some(r) => LlmResponse { text: r.trim_matches('\n').to_string(), ..LlmResponse::default() },
                None => return Err(format!("script `{}` has only {} replies, but reply #{} was requested", path, replies.len(), n)),
            }
        }
        Provider::File { dir } => {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create `{}`: {}", dir, e))?;
            let n = state.next(&format!("file:{}", dir));
            let req_path = format!("{}/request-{}.md", dir, n);
            let resp_path = format!("{}/response-{}.txt", dir, n);
            let _ = std::fs::remove_file(&resp_path);
            std::fs::write(&req_path, flatten(req)).map_err(|e| format!("cannot write `{}`: {}", req_path, e))?;
            eprintln!("[iris] waiting for {} (request in {})", resp_path, req_path);
            // A person or another agent answers: allow a generous wait (IRIS_FILE_TIMEOUT seconds, default 10 minutes).
            let wait_ms = std::env::var("IRIS_FILE_TIMEOUT").ok().and_then(|s| s.parse::<u64>().ok()).map(|s| s * 1000).unwrap_or(600_000).max(req.timeout_ms);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
            loop {
                if let Ok(text) = std::fs::read_to_string(&resp_path) {
                    if !text.trim().is_empty() {
                        // Give the writer a moment to finish, then re-read.
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        let text = std::fs::read_to_string(&resp_path).unwrap_or(text);
                        break LlmResponse { text, ..LlmResponse::default() };
                    }
                }
                if std::time::Instant::now() > deadline {
                    return Err(format!("timed out waiting for `{}`", resp_path));
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    };
    if resp.input_tokens == 0 {
        resp.input_tokens = estimate_tokens(&flatten(req));
    }
    if resp.output_tokens == 0 {
        resp.output_tokens = estimate_tokens(&resp.text);
    }
    if resp.model.is_empty() {
        resp.model = match provider {
            Provider::Script { .. } => "scripted-replies".to_string(),
            Provider::File { .. } => "file-handoff".to_string(),
            Provider::Command { argv, .. } => format!("command:{}", argv[0]),
            _ => req.model.clone(),
        };
    }
    *state.calls.lock().unwrap() += 1;
    *state.input_tokens.lock().unwrap() += resp.input_tokens;
    *state.output_tokens.lock().unwrap() += resp.output_tokens;
    Ok(resp)
}

/// POST JSON with retries on rate limits and transient server errors.
fn post_json(url: &str, headers: &[(String, String)], body: &Json, timeout_ms: u64) -> Result<Json, String> {
    let payload = body.dump();
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1500 * attempt as u64));
        }
        match http_request("POST", url, headers, Some(payload.as_bytes()), timeout_ms) {
            Ok(resp) => {
                let text = resp.text();
                let parsed = Json::parse(&text);
                if resp.status == 429 || resp.status >= 500 {
                    last = format!("HTTP {} from {}: {}", resp.status, url, text.chars().take(300).collect::<String>());
                    continue;
                }
                return match parsed {
                    Ok(j) if resp.status < 300 => Ok(j),
                    Ok(j) => {
                        let msg = j.path(&["error", "message"]).and_then(|m| m.as_str()).map(|s| s.to_string()).unwrap_or_else(|| text.chars().take(300).collect());
                        Err(format!("HTTP {} from {}: {}", resp.status, url, msg))
                    }
                    Err(_) => Err(format!("HTTP {} from {}: unexpected non-JSON reply: {}", resp.status, url, text.chars().take(200).collect::<String>())),
                };
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn anthropic(base_url: &str, req: &LlmRequest) -> Result<LlmResponse, String> {
    let mut headers: Vec<(String, String)> = vec![("content-type".into(), "application/json".into()), ("anthropic-version".into(), ANTHROPIC_VERSION.into())];
    if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
        headers.push(("x-api-key".into(), key));
    } else if let Ok(token) = std::env::var("ANTHROPIC_AUTH_TOKEN") {
        headers.push(("authorization".into(), format!("Bearer {}", token)));
    } else {
        return Err("no Anthropic credentials: set ANTHROPIC_API_KEY (or ANTHROPIC_AUTH_TOKEN), or choose another provider (e.g. model = \"ollama/<name>\")".to_string());
    }
    let mut body = vec![
        ("model", Json::str(req.model.clone())),
        ("max_tokens", Json::Int(req.max_tokens)),
        ("messages", Json::Arr(req.messages.iter().map(|m| Json::obj(vec![("role", Json::str(m.role)), ("content", Json::str(m.content.clone()))])).collect())),
    ];
    if !req.system.is_empty() {
        body.push(("system", Json::str(req.system.clone())));
    }
    let mut output_config = Vec::new();
    if let Some(effort) = &req.effort {
        output_config.push(("effort", Json::str(effort.clone())));
    }
    if let Some(schema) = &req.schema {
        output_config.push(("format", Json::obj(vec![("type", Json::str("json_schema")), ("schema", schema.clone())])));
    }
    if !output_config.is_empty() {
        body.push(("output_config", Json::obj(output_config)));
    }
    // Models whose safety classifiers may decline a request get the server-side fallback,
    // so a declined request is re-run on Anthropic's recommended substitute instead of failing.
    let wants_fallback = ["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"].contains(&req.model.as_str());
    if wants_fallback {
        headers.push(("anthropic-beta".into(), FALLBACK_BETA.into()));
        body.push(("fallbacks", Json::str("default")));
    }
    // Sampling parameters (temperature/top_p/top_k) are rejected by current Claude models; depth is set with `effort`.
    let j = post_json(&format!("{}/v1/messages", base_url), &headers, &Json::obj(body), req.timeout_ms)?;
    let stop = j.get("stop_reason").and_then(|s| s.as_str()).unwrap_or("");
    if stop == "refusal" {
        let category = j.path(&["stop_details", "category"]).and_then(|c| c.as_str()).unwrap_or("unspecified");
        return Err(format!("the model declined this request (refusal, category: {})", category));
    }
    let mut text = String::new();
    if let Some(blocks) = j.get("content").and_then(|c| c.as_arr()) {
        for b in blocks {
            if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                text.push_str(b.get("text").and_then(|t| t.as_str()).unwrap_or(""));
            }
        }
    }
    if text.is_empty() && stop == "max_tokens" {
        return Err("the reply was cut off before any text was produced; raise `max_tokens` in the goal".to_string());
    }
    Ok(LlmResponse {
        text,
        input_tokens: j.path(&["usage", "input_tokens"]).and_then(|v| v.as_i64()).unwrap_or(0),
        output_tokens: j.path(&["usage", "output_tokens"]).and_then(|v| v.as_i64()).unwrap_or(0),
        model: j.get("model").and_then(|m| m.as_str()).unwrap_or(&req.model).to_string(),
    })
}

fn openai(base_url: &str, req: &LlmRequest) -> Result<LlmResponse, String> {
    let mut headers: Vec<(String, String)> = vec![("content-type".into(), "application/json".into())];
    if let Ok(key) = std::env::var("OPENAI_API_KEY") {
        if !key.is_empty() {
            headers.push(("authorization".into(), format!("Bearer {}", key)));
        }
    }
    let mut messages = Vec::new();
    if !req.system.is_empty() {
        messages.push(Json::obj(vec![("role", Json::str("system")), ("content", Json::str(req.system.clone()))]));
    }
    for m in &req.messages {
        messages.push(Json::obj(vec![("role", Json::str(m.role)), ("content", Json::str(m.content.clone()))]));
    }
    let mut body = vec![("model", Json::str(req.model.clone())), ("messages", Json::Arr(messages)), ("max_tokens", Json::Int(req.max_tokens)), ("stream", Json::Bool(false))];
    if let Some(t) = req.temperature {
        body.push(("temperature", Json::Float(t)));
    }
    if let Some(schema) = &req.schema {
        let spec = Json::obj(vec![("name", Json::str("result")), ("strict", Json::Bool(true)), ("schema", schema.clone())]);
        body.push(("response_format", Json::obj(vec![("type", Json::str("json_schema")), ("json_schema", spec)])));
    }
    let j = post_json(&format!("{}/chat/completions", base_url), &headers, &Json::obj(body), req.timeout_ms)?;
    let text = j.path(&["choices"]).and_then(|c| c.idx(0)).and_then(|c| c.path(&["message", "content"])).and_then(|t| t.as_str()).unwrap_or("").to_string();
    if text.is_empty() {
        return Err(format!("the server returned no message content: {}", j.dump().chars().take(300).collect::<String>()));
    }
    Ok(LlmResponse {
        text,
        input_tokens: j.path(&["usage", "prompt_tokens"]).and_then(|v| v.as_i64()).unwrap_or(0),
        output_tokens: j.path(&["usage", "completion_tokens"]).and_then(|v| v.as_i64()).unwrap_or(0),
        model: j.get("model").and_then(|m| m.as_str()).unwrap_or(&req.model).to_string(),
    })
}

/// Many local reasoning models wrap private reasoning in `<think>...</think>`; drop it.
pub fn strip_reasoning(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("<think>") {
        match out[start..].find("</think>") {
            Some(end) => out.replace_range(start..start + end + "</think>".len(), ""),
            None => break,
        }
    }
    out.trim().to_string()
}
