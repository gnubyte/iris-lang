//! Runtime extensions: network, LLM and browser builtins plus the shared
//! resources they need (servers, browser sessions, goal configuration).

use crate::browser::Session;
use crate::convert::from_json;
use crate::diag::Span;
use crate::goal::GoalEnv;
use crate::interp::{Interp, R};
use crate::ir::{builtin_name, B};
use crate::llm::{self, ChatMessage, LlmRequest};
use crate::net::{self, HttpServer};
use crate::value::{Dict, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct Ext {
    goal_env: GoalEnv,
    pub servers: Mutex<HashMap<i64, Arc<HttpServer>>>,
    pub browsers: Mutex<HashMap<i64, Arc<Mutex<Session>>>>,
}

impl Ext {
    pub fn new(goal_env: GoalEnv) -> Ext {
        Ext { goal_env, servers: Mutex::new(HashMap::new()), browsers: Mutex::new(HashMap::new()) }
    }

    pub fn goals(&self) -> &GoalEnv {
        &self.goal_env
    }

    pub fn session(&self, id: i64) -> Option<Arc<Mutex<Session>>> {
        self.browsers.lock().unwrap().get(&id).cloned()
    }
}

/// Close browsers and servers when the program ends.
pub fn shutdown(it: &Interp) {
    let sessions: Vec<Arc<Mutex<Session>>> = it.rt.ext.browsers.lock().unwrap().drain().map(|(_, s)| s).collect();
    for s in sessions {
        if let Ok(mut s) = s.lock() {
            s.close();
        }
    }
    let servers: Vec<Arc<HttpServer>> = it.rt.ext.servers.lock().unwrap().drain().map(|(_, s)| s).collect();
    for s in servers {
        s.shutdown();
    }
}

fn s(v: &Value) -> &str {
    v.as_str()
}

fn dict_pairs(v: &Value) -> Vec<(String, String)> {
    match v {
        Value::Dict(d) => d.iter().map(|(k, v)| (k.as_str().to_string(), v.as_str().to_string())).collect(),
        _ => Vec::new(),
    }
}

/// The `id` field of a `Page`/`Server` handle object.
fn handle_id(v: &Value) -> i64 {
    v.field(0).as_int()
}

impl Interp {
    fn ok_unit(&self) -> Value {
        Value::ok(Value::None)
    }

    fn unit_result(&self, r: Result<(), String>) -> Value {
        match r {
            Ok(()) => self.ok_unit(),
            Err(m) => self.err(m, "browser"),
        }
    }

    /// Run `f` on the browser session behind a `Page` value.
    pub fn with_page<T>(&self, page: &Value, f: impl FnOnce(&mut Session) -> T) -> Result<T, String> {
        let id = handle_id(page);
        let session = self.rt.ext.session(id).ok_or_else(|| "this page has been closed".to_string())?;
        let mut guard = session.lock().map_err(|_| "the browser session is unavailable".to_string())?;
        Ok(f(&mut guard))
    }

    pub fn open_page(&self, url: &str, headless: bool) -> Result<Value, String> {
        let session = Session::open(url, headless)?;
        let id = self.rt.fresh_id();
        self.rt.ext.browsers.lock().unwrap().insert(id, Arc::new(Mutex::new(session)));
        Ok(Value::obj(self.prog.class_id("Page"), vec![Value::Int(id)]))
    }

    pub fn call_ext(&self, b: B, a: &mut Vec<Value>, span: Span) -> R<Value> {
        Ok(match b {
            // ----------------------------------------------------------- http
            B::HttpRequest => {
                let headers = dict_pairs(&a[3]);
                let body = s(&a[2]);
                let payload = if body.is_empty() && matches!(s(&a[0]), "GET" | "HEAD" | "DELETE") { None } else { Some(body.as_bytes()) };
                let timeout_ms = (a[4].as_float().max(0.1) * 1000.0) as u64;
                match net::http_request(s(&a[0]), s(&a[1]), &headers, payload, timeout_ms) {
                    Ok(resp) => {
                        let hs = Value::str_dict(resp.headers.iter().map(|(k, v)| (k.to_lowercase(), v.clone())));
                        Value::ok(Value::obj(self.prog.class_id("Response"), vec![Value::Int(resp.status as i64), Value::str(resp.text()), hs]))
                    }
                    Err(m) => self.err(m, "net"),
                }
            }
            B::HttpListen => match HttpServer::bind(&format!("127.0.0.1:{}", a[0].as_int())) {
                Ok(server) => {
                    let id = self.rt.fresh_id();
                    let port = server.port() as i64;
                    self.rt.ext.servers.lock().unwrap().insert(id, Arc::new(server));
                    Value::ok(Value::obj(self.prog.class_id("Server"), vec![Value::Int(id), Value::Int(port)]))
                }
                Err(m) => self.err(m, "net"),
            },
            B::ServerAccept => {
                let id = handle_id(&a[0]);
                loop {
                    let server = self.rt.ext.servers.lock().unwrap().get(&id).cloned();
                    let Some(server) = server else { break Value::None };
                    if self.rt.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        break Value::None;
                    }
                    if let Some(req) = server.next_request(Some(200)) {
                        let (path, query) = (req.path.clone(), net::parse_query(&req.query));
                        let headers = Value::str_dict(req.headers.iter().map(|(k, v)| (k.to_lowercase(), v.clone())));
                        break Value::obj(
                            self.prog.class_id("Request"),
                            vec![Value::Int(req.id as i64), Value::str(req.method), Value::str(path), Value::str_dict(query), headers, Value::str(String::from_utf8_lossy(&req.body))],
                        );
                    }
                }
            }
            B::ServerReply => {
                let id = handle_id(&a[0]);
                let server = self.rt.ext.servers.lock().unwrap().get(&id).cloned();
                if let Some(server) = server {
                    let req_id = a[1].field(0).as_int() as u64;
                    let resp = &a[2];
                    let headers = dict_pairs(&resp.field(2));
                    let _ = server.respond(req_id, resp.field(0).as_int() as u16, &headers, resp.field(1).as_str().as_bytes());
                }
                Value::None
            }
            B::ServerClose => {
                let id = handle_id(&a[0]);
                if let Some(server) = self.rt.ext.servers.lock().unwrap().remove(&id) {
                    server.shutdown();
                }
                Value::None
            }
            B::HttpParseForm => Value::str_dict(net::parse_query(s(&a[0]))),
            B::HttpUrlEncode => Value::str(net::url_encode(s(&a[0]))),
            B::HttpUrlDecode => Value::str(net::url_decode(s(&a[0]))),

            // ------------------------------------------------------------ llm
            B::LlmAsk => {
                let env = self.rt.ext.goals();
                if env.mode == crate::goal::FrozenMode::Frozen {
                    return Ok(self.err("llm.ask is not available when running with --frozen (no model calls allowed)", "llm"));
                }
                let model = env.model.clone().unwrap_or_else(|| s(&a[2]).to_string());
                match llm::resolve(env.provider.as_deref(), &model) {
                    Ok((provider, model)) => {
                        let req = LlmRequest {
                            system: s(&a[1]).to_string(),
                            messages: vec![ChatMessage { role: "user", content: s(&a[0]).to_string() }],
                            model,
                            max_tokens: a[3].as_int().max(16),
                            temperature: None,
                            effort: None,
                            timeout_ms: 300_000,
                            schema: None,
                        };
                        match llm::complete(&provider, &req, &env.state) {
                            Ok(resp) => Value::ok(Value::str(llm::strip_reasoning(&resp.text))),
                            Err(m) => self.err(m, "llm"),
                        }
                    }
                    Err(m) => self.err(m, "llm"),
                }
            }

            // -------------------------------------------------------- browser
            B::BrowserOpen => match self.open_page(s(&a[0]), a[1].as_bool()) {
                Ok(page) => Value::ok(page),
                Err(m) => self.err(m, "browser"),
            },
            B::PageGoto => self.unit_result(self.with_page(&a[0], |p| p.goto(s(&a[1]))).and_then(|r| r)),
            B::PageClick => self.unit_result(self.with_page(&a[0], |p| p.click(s(&a[1]))).and_then(|r| r)),
            B::PageFill => self.unit_result(self.with_page(&a[0], |p| p.fill(s(&a[1]), s(&a[2]))).and_then(|r| r)),
            B::PageSelect => self.unit_result(self.with_page(&a[0], |p| p.select(s(&a[1]), s(&a[2]))).and_then(|r| r)),
            B::PageCheck => self.unit_result(self.with_page(&a[0], |p| p.check(s(&a[1]), a[2].as_bool())).and_then(|r| r)),
            B::PagePress => self.unit_result(self.with_page(&a[0], |p| p.press(s(&a[1]))).and_then(|r| r)),
            B::PageWaitFor => self.unit_result(self.with_page(&a[0], |p| p.wait_for(s(&a[1]), a[2].as_float())).and_then(|r| r)),
            B::PageScreenshot => self.unit_result(self.with_page(&a[0], |p| p.screenshot(s(&a[1]))).and_then(|r| r)),
            B::PageText => match self.with_page(&a[0], |p| p.text(s(&a[1]))).and_then(|r| r) {
                Ok(t) => Value::ok(Value::str(t)),
                Err(m) => self.err(m, "browser"),
            },
            B::PageValue => match self.with_page(&a[0], |p| p.value(s(&a[1]))).and_then(|r| r) {
                Ok(t) => Value::ok(Value::str(t)),
                Err(m) => self.err(m, "browser"),
            },
            B::PageEval => match self.with_page(&a[0], |p| p.eval(s(&a[1]))).and_then(|r| r) {
                Ok(j) => Value::ok(from_json(&j)),
                Err(m) => self.err(m, "browser"),
            },
            B::PageExists => Value::Bool(self.with_page(&a[0], |p| p.exists(s(&a[1]))).unwrap_or(false)),
            B::PageUrl => Value::str(self.with_page(&a[0], |p| p.url()).unwrap_or_default()),
            B::PageTitle => Value::str(self.with_page(&a[0], |p| p.title()).unwrap_or_default()),
            B::PageHtml => Value::str(self.with_page(&a[0], |p| p.html()).unwrap_or_default()),
            B::PageSnapshot => Value::str(self.with_page(&a[0], |p| p.snapshot().map(|s| s.text).unwrap_or_else(|e| format!("(snapshot failed: {})", e))).unwrap_or_default()),
            B::PageEntered => {
                let pairs = self.with_page(&a[0], |p| p.entered()).unwrap_or_default();
                Value::dict(Dict::from_pairs(pairs.into_iter().map(|(k, v)| (Value::str(k), Value::str(v))).collect()))
            }
            B::PageTrail => {
                let trail = self.with_page(&a[0], |p| {
                    p.pump();
                    p.trail.clone()
                })
                .unwrap_or_default();
                Value::str_list(trail)
            }
            B::PageClose => {
                let id = handle_id(&a[0]);
                let session = self.rt.ext.browsers.lock().unwrap().remove(&id);
                if let Some(session) = session {
                    if let Ok(mut s) = session.lock() {
                        s.close();
                    }
                }
                Value::None
            }
            other => return self.trap(span, format!("internal: builtin `{}` has no implementation", builtin_name(other))),
        })
    }
}
