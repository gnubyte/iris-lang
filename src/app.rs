//! Interactive apps: `init` / `update` / `view`.
//!
//! The same three functions run in three shells:
//!   * `iris app file.iris`           a desktop window (system browser in app mode) talking to the native runtime
//!   * `iris build --target web`      one self-contained HTML file; the runtime runs in the page as WebAssembly
//!   * a server calling `ui.page(...)` for plain server-side rendering
//! The model is a value, events are values, the view is a pure function of
//! the model — so UI logic is testable headlessly and replayable.

use crate::check::CheckOutput;
use crate::diag::Span;
use crate::interp::{Interp, Unwind};
use crate::ir::FnId;
use crate::json::Json;
use crate::types::Type;
use crate::value::Value;

/// Shared page logic: event delegation and DOM morphing. Expects `irisTransport(event) -> Promise<html>`.
pub const APP_JS: &str = r#"
const root = document.getElementById('app');
let seq = 0;
function sync(oldParent, newParent) {
  const olds = Array.from(oldParent.childNodes), news = Array.from(newParent.childNodes);
  for (let i = 0; i < news.length; i++) {
    const n = news[i], o = olds[i];
    if (!o) { oldParent.appendChild(n.cloneNode(true)); continue; }
    if (o.nodeType !== n.nodeType || o.nodeName !== n.nodeName) { oldParent.replaceChild(n.cloneNode(true), o); continue; }
    if (n.nodeType === 3) { if (o.nodeValue !== n.nodeValue) o.nodeValue = n.nodeValue; continue; }
    if (n.nodeType !== 1) continue;
    for (const a of Array.from(o.attributes)) if (!n.hasAttribute(a.name)) o.removeAttribute(a.name);
    for (const a of Array.from(n.attributes)) if (o.getAttribute(a.name) !== a.value) o.setAttribute(a.name, a.value);
    if (o.tagName === 'INPUT' || o.tagName === 'TEXTAREA') {
      if (o.type === 'checkbox' || o.type === 'radio') o.checked = n.hasAttribute('checked');
      else { const v = n.getAttribute('value') || ''; if (o.value !== v) o.value = v; }
      continue;
    }
    sync(o, n);
    if (o.tagName === 'SELECT') { const sel = n.querySelector('option[selected]'); if (sel) o.value = sel.value; }
  }
  for (let i = olds.length - 1; i >= news.length; i--) oldParent.removeChild(olds[i]);
}
async function send(ev) {
  const mine = ++seq;
  const html = await irisTransport(ev);
  if (mine !== seq) return;            // a newer event is in flight; its reply carries the latest state
  const t = document.createElement('template');
  t.innerHTML = html;
  sync(root, t.content);
}
// An element carries either a typed message (`data-msg`: JSON, passed through untouched) or the
// name of a string event (`data-on`). Either way the event is plain data plus the element's value.
const eventOf = (el, value) => el.dataset.msg !== undefined ? { msg: el.dataset.msg, value: value } : { name: el.dataset.on, value: value, arg: el.dataset.arg || '' };
const sends = (el) => el.dataset && (el.dataset.msg !== undefined || el.dataset.on);
root.addEventListener('click', (e) => {
  const el = e.target.closest('[data-on], [data-msg]');
  if (!el || el.matches('input, select, textarea')) return;
  e.preventDefault();
  send(eventOf(el, el.value || ''));
});
root.addEventListener('input', (e) => {
  const el = e.target;
  if (sends(el) && el.matches('input:not([type=checkbox]):not([type=radio]), textarea')) send(eventOf(el, el.value));
});
root.addEventListener('change', (e) => {
  const el = e.target;
  if (sends(el) && el.matches('input[type=checkbox], input[type=radio], select')) send(eventOf(el, el.type === 'checkbox' ? String(el.checked) : el.value));
});
root.addEventListener('keydown', (e) => {
  const el = e.target;
  if (e.key !== 'Enter' || !el.dataset) return;
  if (el.dataset.enterMsg !== undefined) { e.preventDefault(); send({ msg: el.dataset.enterMsg, value: el.value || '' }); }
  else if (el.dataset.enter) { e.preventDefault(); send({ name: el.dataset.enter, value: el.value || '', arg: el.dataset.arg || '' }); }
});
// ---- game loop, keyboard, press-and-hold --------------------------------------------------
// The message of an element for a trigger: typed (`data-<trigger>-msg`) or a string event.
const triggered = (el, kind, value) => {
  const typed = el.getAttribute('data-' + kind + '-msg');
  return typed !== null ? { msg: typed, value: value } : { name: el.getAttribute('data-' + kind), value: value, arg: '' };
};
// A ticker in the view (`ui.ticker`) sends its message once per frame, at most `data-fps`
// times a second, and waits for each reply: the loop can never outrun `update`.
let lastTick = 0, tickBusy = false;
async function frame() {
  const now = performance.now();
  if (tickBusy) return;
  const el = root.querySelector('[data-tick-msg], [data-tick]');
  if (!el || now - lastTick < 1000 / Number(el.dataset.fps || 60) - 2) return;
  lastTick = now;
  tickBusy = true;
  try { await send(triggered(el, 'tick', '')); } finally { tickBusy = false; }
}
const pump = () => { frame(); requestAnimationFrame(pump); };
requestAnimationFrame(pump);
// Some embedded views throttle animation frames while still visible; a timer keeps the game moving there.
setInterval(() => { if (!document.hidden) frame(); }, 33);
// `ui.keys`: every key press and release, with the key's name as the value — except while
// the user is typing into a field.
for (const kind of ['keydown', 'keyup']) document.addEventListener(kind, (e) => {
  if (e.repeat || (e.target.matches && e.target.matches('input, textarea, select'))) return;
  const el = root.querySelector('[data-' + kind + '-msg], [data-' + kind + ']');
  if (!el) return;
  if (['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', ' '].includes(e.key)) e.preventDefault();
  send(triggered(el, kind, e.key));
});
// `ui.hold`: a button that reports press and release (touch or mouse).
for (const kind of ['pointerdown', 'pointerup']) root.addEventListener(kind, (e) => {
  const el = e.target.closest('[data-' + kind + '-msg], [data-' + kind + ']');
  if (!el) return;
  e.preventDefault();
  send(triggered(el, kind, ''));
});
"#;

/// Stands for "the element's current text" inside a typed message built by a value handler
/// (`ui.input(text, Msg.Draft)`). It is made so that anything a handler might do to the text
/// other than passing it on (trimming, changing case, parsing, slicing, concatenating) is noticed.
pub const UI_VALUE: &str = " \u{1}iRiS:vAlUe\u{1} ";

/// The typed message an element sent: its JSON with the placeholder replaced by the element's
/// value, decoded as the app's message type. Errors name the exact path, as for any decoding.
pub fn decode_message(text: &str, value: &str, ty: &Type, prog: &crate::ir::Program) -> Result<Value, String> {
    fn fill(j: Json, value: &str) -> Json {
        match j {
            Json::Str(s) if s == UI_VALUE => Json::Str(value.to_string()),
            Json::Arr(items) => Json::Arr(items.into_iter().map(|x| fill(x, value)).collect()),
            Json::Obj(pairs) => Json::Obj(pairs.into_iter().map(|(k, v)| (k, fill(v, value))).collect()),
            other => other,
        }
    }
    let j = Json::parse(text).map_err(|e| format!("the message is not valid JSON: {}", e))?;
    crate::convert::decode(&fill(j, value), ty, prog, "message")
}

pub fn shell_html(title: &str, css: &str, body_html: &str, transport_js: &str, extra_head: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title><style>{}</style>{}</head>\n<body><main id=\"app\">{}</main>\n<script>\n{}\n{}\n</script></body></html>\n",
        escape(title),
        css,
        extra_head,
        body_html,
        transport_js,
        APP_JS
    )
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[derive(Clone)]
pub struct AppFns {
    pub init: FnId,
    pub update: FnId,
    pub view: FnId,
    pub title: Option<FnId>,
    pub render: FnId,
    /// The app's own message enum (`update(mut model, msg: Msg)`); `None` for string events (`event: Event`).
    pub msg: Option<Type>,
}

/// Locate and validate the three app functions of the entry module.
pub fn find_app(out: &CheckOutput) -> Result<AppFns, String> {
    let prog = &out.program;
    let find = |name: &str| -> Option<FnId> {
        out.sigs.iter().position(|s| s.name == name && s.module == out.entry_module && s.def.is_some() && s.builtin.is_none() && !out.impl_files.contains_key(&s.span.file)).map(|i| i as FnId)
    };
    let contract = "an app defines `def init() -> Model`, `def update(mut model: Model, msg: Msg)` (`Msg` being its own `enum` of messages) and `def view(model: Model) -> Node`";
    let (Some(init), Some(update), Some(view)) = (find("init"), find("update"), find("view")) else {
        return Err(format!("this program is not an app: {}", contract));
    };
    let node = Type::class(prog.class_id("Node"));
    let event = Type::class(prog.class_id("Event"));
    let (si, su, sv) = (&out.sigs[init as usize], &out.sigs[update as usize], &out.sigs[view as usize]);
    let model = si.ret.clone();
    if !si.params.is_empty() {
        return Err(format!("`init` takes no parameters; {}", contract));
    }
    if su.params.len() != 2 || su.params[0].ty != model || !su.params[0].is_mut {
        return Err(format!("`update` must be `def update(mut model: {}, msg: Msg)`; {}", model.show(&prog.meta), contract));
    }
    // The second parameter decides how events arrive: an enum of typed messages, or `Event` for string events.
    let msg = match &su.params[1].ty {
        t if *t == event => None,
        t @ Type::Enum(_, args) if args.is_empty() => Some(t.clone()),
        other => {
            return Err(format!(
                "the second parameter of `update` is the message, which must be an `enum` you declare (or `Event` for string events), not `{}`; {}",
                other.show(&prog.meta),
                contract
            ))
        }
    };
    if sv.params.len() != 1 || sv.params[0].ty != model || sv.ret != node {
        return Err(format!("`view` must be `def view(model: {}) -> Node`; {}", model.show(&prog.meta), contract));
    }
    let render = out.sigs.iter().position(|s| s.name == "ui.render").ok_or_else(|| "internal: ui.render is missing".to_string())? as FnId;
    let title = find("title").filter(|t| out.sigs[*t as usize].params.is_empty() && out.sigs[*t as usize].ret == Type::Str);
    Ok(AppFns { init, update, view, title, render, msg })
}

fn call(it: &Interp, f: FnId, args: Vec<Value>) -> Result<(Value, Vec<Value>), String> {
    match it.call(f, args, &[], Span::default()) {
        Ok(r) => Ok(r),
        Err(Unwind::Trap(t)) => Err(it.render_trap(&t)),
        Err(Unwind::Return(v)) => Ok((v, Vec::new())),
        Err(Unwind::Exit(code)) => Err(format!("the program called exit({})", code)),
    }
}

/// A running app: the model plus the functions that drive it.
pub struct App {
    pub fns: AppFns,
    pub model: Value,
}

impl App {
    pub fn start(it: &Interp, fns: AppFns) -> Result<App, String> {
        let (model, _) = call(it, fns.init, Vec::new())?;
        Ok(App { fns, model })
    }

    pub fn title(&self, it: &Interp) -> String {
        match self.fns.title {
            Some(t) => call(it, t, Vec::new()).map(|(v, _)| v.as_str().to_string()).unwrap_or_else(|_| "Iris app".to_string()),
            None => "Iris app".to_string(),
        }
    }

    /// The current view as an HTML fragment (an error panel if the view traps).
    pub fn render(&self, it: &Interp) -> String {
        let html = call(it, self.fns.view, vec![self.model.clone()]).and_then(|(node, _)| call(it, self.fns.render, vec![node])).map(|(v, _)| v.as_str().to_string());
        match html {
            Ok(h) => h,
            Err(e) => format!("<pre style=\"white-space: pre-wrap; color: #b00020\">{}</pre>", escape(&e)),
        }
    }

    /// The current view under an error panel (the model is unchanged).
    fn problem(&self, it: &Interp, message: &str) -> String {
        format!("<pre style=\"white-space: pre-wrap; color: #b00020\">{}</pre>{}", escape(message), self.render(it))
    }

    /// Apply one event and return the new view. An event is data, as the page sent it:
    /// `{"msg": <typed message as JSON text>, "value": ..}` or, for string events,
    /// `{"name": .., "value": .., "arg": ..}`.
    pub fn event(&mut self, it: &Interp, event_json: &str) -> String {
        let j = Json::parse(event_json).unwrap_or(Json::Null);
        let field = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let typed = j.get("msg").and_then(|m| m.as_str());
        let event = match (&self.fns.msg, typed) {
            (Some(ty), Some(text)) => match decode_message(text, &field("value"), ty, &it.prog) {
                Ok(v) => v,
                Err(e) => return self.problem(it, &format!("this element's message is not a `{}`: {}", ty.show(&it.prog.meta), e)),
            },
            (Some(ty), None) => {
                let ty = ty.show(&it.prog.meta);
                return self.problem(it, &format!("this element sends the string event \"{}\", but `update` takes a `{}`: give the element a message, e.g. `ui.button(label, {}.Something)`", field("name"), ty, ty));
            }
            (None, Some(_)) => return self.problem(it, "this element sends a typed message, but `update` takes an `Event`: declare `def update(mut model: Model, msg: Msg)` to receive it"),
            (None, None) => Value::obj(it.prog.class_id("Event"), vec![Value::str(field("name")), Value::str(field("value")), Value::str(field("arg"))]),
        };
        let model = std::mem::replace(&mut self.model, Value::None);
        let backup = model.clone();
        match call(it, self.fns.update, vec![model, event]) {
            Ok((_, frame)) => {
                self.model = frame.into_iter().next().unwrap_or(backup);
                self.render(it)
            }
            Err(e) => {
                self.model = backup;
                format!("<pre style=\"white-space: pre-wrap; color: #b00020\">{}</pre>{}", escape(&e), self.render(it))
            }
        }
    }
}

/// The value of the prelude's `UI_CSS` constant.
pub fn ui_css(it: &Interp) -> String {
    match it.prog.global_names.iter().position(|n| n == "UI_CSS") {
        Some(i) => it.rt.globals.read().unwrap()[i].as_str().to_string(),
        None => String::new(),
    }
}

/// `iris app`: serve the app on localhost and show it in a desktop window.
pub fn serve_app(it: &Interp, fns: AppFns, port: u16, window: bool) -> i32 {
    use crate::net::HttpServer;
    let mut app = match App::start(it, fns) {
        Ok(a) => a,
        Err(e) => {
            eprint!("{}", e);
            return 2;
        }
    };
    let server = match HttpServer::bind(&format!("127.0.0.1:{}", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    let url = format!("http://127.0.0.1:{}/", server.port());
    let title = app.title(it);
    let css = ui_css(it);
    let transport = "const irisTransport = (ev) => fetch('/event', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(ev) }).then((r) => r.text());";
    let mut child = None;
    let mut profile = None;
    if window {
        match crate::cdp::Browser::find_executable() {
            Some(exe) => {
                let dir = std::env::temp_dir().join(format!("iris-app-{}-{}", std::process::id(), server.port()));
                let spawned = std::process::Command::new(&exe)
                    .arg(format!("--app={}", url))
                    .arg(format!("--user-data-dir={}", dir.display()))
                    .args(["--no-first-run", "--no-default-browser-check", "--window-size=980,760"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                match spawned {
                    Ok(c) => {
                        child = Some(c);
                        profile = Some(dir);
                    }
                    Err(e) => eprintln!("could not open a window ({}); open {} in a browser", e, url),
                }
            }
            None => eprintln!("no Chromium-based browser found for the app window; open {} in any browser", url),
        }
    }
    eprintln!("[iris] app `{}` running at {} (close the window or press Ctrl+C to stop)", title, url);
    let html = |body: &[u8]| -> Vec<(String, String)> {
        let _ = body;
        vec![("content-type".to_string(), "text/html; charset=utf-8".to_string()), ("cache-control".to_string(), "no-store".to_string())]
    };
    loop {
        if let Some(c) = child.as_mut() {
            if let Ok(Some(_)) = c.try_wait() {
                break; // window closed
            }
        }
        let Some(req) = server.next_request(Some(250)) else { continue };
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/") => {
                let page = shell_html(&title, &css, &app.render(it), transport, "");
                let _ = server.respond(req.id, 200, &html(&[]), page.as_bytes());
            }
            ("POST", "/event") => {
                let fragment = app.event(it, &String::from_utf8_lossy(&req.body));
                let _ = server.respond(req.id, 200, &html(&[]), fragment.as_bytes());
            }
            _ => {
                let _ = server.respond(req.id, 404, &html(&[]), b"not found");
            }
        }
    }
    server.shutdown();
    if let Some(dir) = profile {
        for _ in 0..10 {
            if std::fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    0
}
