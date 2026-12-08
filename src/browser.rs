//! Page-level browser automation on top of the DevTools driver (`cdp.rs`).
//!
//! Two things make browser goals *measurable* rather than "the model says it
//! worked":
//!   * the **entry ledger** — a script injected into every page reports each
//!     field's value on input/change/submit, so `page.entered()` is what was
//!     really in the form, not what the model claims it typed;
//!   * the **trail** — every document the browser actually loaded.

use crate::cdp::{Browser, BrowserOpts};
use crate::json::{quote, Json};

/// Injected into every document. Defines `window.__iris`.
const LIB_JS: &str = r#"
(() => {
  if (window.__iris) return;
  const I = window.__iris = { n: 0 };
  const report = (o) => { try { if (window.irisReport) window.irisReport(JSON.stringify(o)); } catch (e) {} };
  const norm = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    const s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
  };
  const isControl = (el) => ['INPUT', 'SELECT', 'TEXTAREA'].includes(el.tagName) || el.isContentEditable;
  const isClickable = (el) => el.tagName === 'BUTTON' || el.tagName === 'A' || el.tagName === 'SUMMARY' ||
    (el.tagName === 'INPUT' && ['submit', 'button', 'reset', 'image'].includes((el.type || '').toLowerCase())) ||
    ['button', 'link', 'tab', 'menuitem', 'option'].includes(el.getAttribute('role')) || el.hasAttribute('onclick');
  const labelOf = (el) => {
    if (el.labels && el.labels.length) return norm(el.labels[0].innerText);
    const aria = el.getAttribute('aria-label');
    if (aria) return norm(aria);
    const lb = el.getAttribute('aria-labelledby');
    if (lb) { const t = document.getElementById(lb); if (t) return norm(t.innerText); }
    const wrap = el.closest('label');
    if (wrap) return norm(wrap.innerText);
    if (el.placeholder) return norm(el.placeholder);
    return '';
  };
  const textOf = (el) => norm(el.tagName === 'INPUT' ? (el.value || el.getAttribute('aria-label') || '') : (el.innerText || el.getAttribute('aria-label') || el.title || ''));
  const keyOf = (el) => el.name || el.id || labelOf(el) || '';
  const valueOf = (el) => {
    const t = (el.type || '').toLowerCase();
    if (t === 'checkbox') return el.checked ? 'true' : 'false';
    if (t === 'radio') return el.checked ? el.value : null;
    if (el.tagName === 'SELECT') return el.multiple ? Array.from(el.selectedOptions).map((o) => o.value).join(',') : el.value;
    if (el.isContentEditable) return el.innerText;
    return el.value == null ? '' : String(el.value);
  };
  const reportField = (el) => {
    if (!el || !isControl(el)) return;
    const t = (el.type || '').toLowerCase();
    if (['submit', 'button', 'reset', 'image', 'file'].includes(t)) return;
    const key = keyOf(el);
    const value = valueOf(el);
    if (!key || value === null) return;
    report({ kind: 'field', key, value, secret: t === 'password' });
  };
  const reportAll = (root) => { (root || document).querySelectorAll('input, select, textarea').forEach(reportField); };
  document.addEventListener('input', (e) => reportField(e.target), true);
  document.addEventListener('change', (e) => reportField(e.target), true);
  document.addEventListener('submit', (e) => reportAll(e.target), true);
  window.addEventListener('pagehide', () => reportAll(document), true);
  I.reportAll = () => { reportAll(document); return 'ok'; };
  if (window.top === window) report({ kind: 'nav', url: location.href, title: document.title });
  // Native dialogs would block every later command; answer them and keep a record.
  window.alert = (m) => { report({ kind: 'dialog', type: 'alert', text: String(m) }); };
  window.confirm = (m) => { report({ kind: 'dialog', type: 'confirm', text: String(m) }); return true; };
  window.prompt = (m, d) => { report({ kind: 'dialog', type: 'prompt', text: String(m) }); return d == null ? '' : String(d); };

  const fail = (msg) => { throw new Error(msg); };
  const matchText = (els, want, get) => {
    const w = norm(want).toLowerCase();
    return els.find((e) => get(e).toLowerCase() === w) || els.find((e) => get(e).toLowerCase().startsWith(w)) || els.find((e) => get(e).toLowerCase().includes(w)) || null;
  };
  I.find = (target) => {
    let el = null;
    if (target.startsWith('@')) {
      el = document.querySelector('[data-iris-ref="' + target.slice(1) + '"]');
    } else if (target.startsWith('label=')) {
      const all = Array.from(document.querySelectorAll('input, select, textarea, [contenteditable=""], [contenteditable="true"]')).filter(visible);
      el = matchText(all, target.slice(6), labelOf);
    } else if (target.startsWith('text=')) {
      const all = Array.from(document.querySelectorAll('button, a, summary, input[type=submit], input[type=button], [role=button], [role=link], [role=tab], [onclick]')).filter(visible);
      el = matchText(all, target.slice(5), textOf);
      if (!el) {
        const any = Array.from(document.querySelectorAll('body *')).filter((e) => visible(e) && e.children.length === 0);
        el = matchText(any, target.slice(5), textOf);
      }
    } else if (target.startsWith('name=')) {
      const all = Array.from(document.getElementsByName(target.slice(5)));
      el = all.find(visible) || all[0] || null;
    } else {
      try { el = document.querySelector(target); } catch (e) { fail('invalid selector: ' + target); }
    }
    if (!el) fail('no element matches ' + JSON.stringify(target));
    return el;
  };
  const fire = (el, type) => el.dispatchEvent(new Event(type, { bubbles: true }));
  const setNative = (el, value) => {
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : el.tagName === 'SELECT' ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    const desc = Object.getOwnPropertyDescriptor(proto, 'value');
    if (desc && desc.set) desc.set.call(el, value); else el.value = value;
  };
  I.click = (target) => {
    const el = I.find(target);
    if (el.disabled) fail('element is disabled: ' + target);
    el.scrollIntoView({ block: 'center' });
    el.click();
    return 'ok';
  };
  I.select = (target, value) => {
    let el = I.find(target);
    if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'radio') {
      const group = Array.from(document.getElementsByName(el.name));
      const want = norm(value).toLowerCase();
      const pick = group.find((r) => r.value.toLowerCase() === want) || group.find((r) => labelOf(r).toLowerCase() === want);
      if (!pick) fail('no radio option ' + JSON.stringify(value) + ' in group ' + el.name + '; options: ' + group.map((r) => r.value).join(', '));
      if (!pick.checked) pick.click();
      return 'ok';
    }
    if (el.tagName !== 'SELECT') fail('not a <select>: ' + target + ' (use fill for text fields)');
    const want = norm(value).toLowerCase();
    const opts = Array.from(el.options);
    const opt = opts.find((o) => o.value.toLowerCase() === want) || opts.find((o) => norm(o.text).toLowerCase() === want);
    if (!opt) fail('no option ' + JSON.stringify(value) + '; options: ' + opts.map((o) => o.value || norm(o.text)).join(', '));
    el.value = opt.value;
    fire(el, 'input');
    fire(el, 'change');
    return 'ok';
  };
  I.fill = (target, text) => {
    const el = I.find(target);
    const t = (el.type || '').toLowerCase();
    if (el.tagName === 'SELECT' || t === 'radio') return I.select(target, text);
    if (t === 'checkbox') fail('this is a checkbox: use check');
    if (el.disabled || el.readOnly) fail('element is not editable: ' + target);
    el.scrollIntoView({ block: 'center' });
    el.focus();
    if (el.isContentEditable) { el.innerText = text; } else { setNative(el, text); }
    fire(el, 'input');
    fire(el, 'change');
    return 'ok';
  };
  I.check = (target, on) => {
    const el = I.find(target);
    const t = (el.type || '').toLowerCase();
    if (t !== 'checkbox' && t !== 'radio') fail('not a checkbox or radio button: ' + target);
    if (el.checked !== on) el.click();
    return 'ok';
  };
  // SVG elements have no innerText: fall back to textContent (scenes drawn with ui.scene).
  I.text = (target) => { const el = I.find(target); return isControl(el) && !el.isContentEditable ? String(valueOf(el) ?? '') : norm(el.innerText !== undefined ? el.innerText : (el.textContent || '')); };
  I.value = (target) => String(valueOf(I.find(target)) ?? '');
  I.exists = (target) => { try { return !!I.find(target); } catch (e) { return false; } };
  const cssPath = (el) => {
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && parts.length < 6) {
      if (cur.id) { parts.unshift('#' + CSS.escape(cur.id)); break; }
      const same = cur.parentElement ? Array.from(cur.parentElement.children).filter((c) => c.tagName === cur.tagName) : [];
      parts.unshift(cur.tagName.toLowerCase() + (same.length > 1 ? ':nth-of-type(' + (same.indexOf(cur) + 1) + ')' : ''));
      cur = cur.parentElement;
    }
    return parts.join(' > ');
  };
  const unique = (sel) => { try { return document.querySelectorAll(sel).length === 1; } catch (e) { return false; } };
  // Durable locators for an element, best first: they survive reloads, unlike @refs.
  I.locators = (el) => {
    const out = [];
    const t = (el.type || '').toLowerCase();
    const q = (s) => JSON.stringify(String(s));
    if (el.name) {
      const sel = (t === 'radio' || t === 'checkbox') && el.value ? el.tagName.toLowerCase() + '[name=' + q(el.name) + '][value=' + q(el.value) + ']' : '[name=' + q(el.name) + ']';
      if (unique(sel)) out.push(sel);
    }
    if (el.id && unique('#' + CSS.escape(el.id))) out.push('#' + CSS.escape(el.id));
    if (isControl(el)) { const lab = labelOf(el); if (lab) out.push('label=' + lab); }
    if (isClickable(el)) { const tx = textOf(el); if (tx && tx.length <= 60) out.push('text=' + tx); }
    out.push(cssPath(el));
    return out.filter((s, i) => out.indexOf(s) === i);
  };
  I.snapshot = () => {
    const els = Array.from(document.querySelectorAll('input, select, textarea, button, a[href], summary, [role=button], [role=link], [role=tab], [role=checkbox], [contenteditable=""], [contenteditable="true"], [onclick]'));
    const items = [];
    for (const el of els) {
      const t = (el.type || '').toLowerCase();
      if (t === 'hidden' || !visible(el)) continue;
      if (!el.dataset.irisRef) el.dataset.irisRef = 'e' + (++I.n);
      const it = { ref: '@' + el.dataset.irisRef, tag: el.tagName.toLowerCase() };
      if (el.tagName === 'INPUT') it.type = t || 'text';
      const lab = isControl(el) ? labelOf(el) : '';
      if (lab) it.label = lab;
      if (el.name) it.name = el.name;
      if (isControl(el)) {
        if (t === 'checkbox' || t === 'radio') { it.checked = el.checked; if (el.value) it.value = el.value; }
        else if (t !== 'password') it.value = String(valueOf(el) ?? '');
        else it.value = el.value ? '(' + el.value.length + ' characters)' : '';
      }
      if (el.tagName === 'SELECT') it.options = Array.from(el.options).map((o) => o.value || norm(o.text));
      if (!isControl(el) || ['submit', 'button', 'reset'].includes(t)) { const tx = textOf(el); if (tx) it.text = tx.slice(0, 80); }
      if (el.tagName === 'A') it.href = el.getAttribute('href');
      if (el.required) it.required = true;
      if (el.disabled) it.disabled = true;
      it.locators = I.locators(el);
      items.push(it);
    }
    const errors = Array.from(document.querySelectorAll('[role=alert], .error, .errors, .invalid-feedback, .field-error, [aria-invalid=true]')).filter(visible).map((e) => norm(e.innerText)).filter((s) => s).slice(0, 10);
    const headings = Array.from(document.querySelectorAll('h1, h2, h3')).filter(visible).map((e) => norm(e.innerText)).filter((s) => s).slice(0, 8);
    return { url: location.href, title: document.title, headings, text: norm(document.body ? document.body.innerText : '').slice(0, 1500), elements: items, errors };
  };
})();
"#;

#[derive(Clone, Debug)]
pub struct Element {
    pub reference: String,
    pub line: String,
    pub locators: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    pub text: String,
    pub elements: Vec<Element>,
}

impl Snapshot {
    pub fn locators_of(&self, reference: &str) -> Vec<String> {
        self.elements.iter().find(|e| e.reference == reference).map(|e| e.locators.clone()).unwrap_or_default()
    }
}

/// One browser tab under Iris control.
pub struct Session {
    pub browser: Browser,
    /// Field key -> last reported value, in first-seen order.
    pub ledger: Vec<(String, String)>,
    /// URLs of every document loaded, in order.
    pub trail: Vec<String>,
    pub timeout_ms: u64,
}

fn key_code(key: &str) -> Option<(i64, &'static str)> {
    Some(match key {
        "Enter" | "Return" => (13, "Enter"),
        "Tab" => (9, "Tab"),
        "Escape" | "Esc" => (27, "Escape"),
        "Backspace" => (8, "Backspace"),
        "Delete" => (46, "Delete"),
        "Space" => (32, " "),
        "ArrowUp" | "Up" => (38, "ArrowUp"),
        "ArrowDown" | "Down" => (40, "ArrowDown"),
        "ArrowLeft" | "Left" => (37, "ArrowLeft"),
        "ArrowRight" | "Right" => (39, "ArrowRight"),
        "Home" => (36, "Home"),
        "End" => (35, "End"),
        "PageUp" => (33, "PageUp"),
        "PageDown" => (34, "PageDown"),
        _ => return None,
    })
}

impl Session {
    pub fn open(url: &str, headless: bool) -> Result<Session, String> {
        let headless = headless && std::env::var("IRIS_HEADFUL").map(|v| v != "1").unwrap_or(true);
        let opts = BrowserOpts { headless, ..BrowserOpts::default() };
        let mut browser = Browser::launch(&opts)?;
        browser.add_binding("irisReport")?;
        browser.add_init_script(LIB_JS)?;
        let mut s = Session { browser, ledger: Vec::new(), trail: Vec::new(), timeout_ms: opts.timeout_ms };
        if !url.is_empty() && url != "about:blank" {
            s.goto(url)?;
        }
        Ok(s)
    }

    /// Fold pending reports from the page into the ledger and trail.
    pub fn pump(&mut self) {
        for (name, payload) in self.browser.take_binding_calls() {
            if name != "irisReport" {
                continue;
            }
            let Ok(j) = Json::parse(&payload) else { continue };
            match j.get("kind").and_then(|k| k.as_str()) {
                Some("field") => {
                    let key = j.get("key").and_then(|k| k.as_str()).unwrap_or("").to_string();
                    let value = j.get("value").and_then(|k| k.as_str()).unwrap_or("").to_string();
                    if key.is_empty() {
                        continue;
                    }
                    match self.ledger.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => self.ledger.push((key, value)),
                    }
                }
                Some("nav") => {
                    let url = j.get("url").and_then(|k| k.as_str()).unwrap_or("").to_string();
                    if !url.is_empty() && url != "about:blank" && self.trail.last() != Some(&url) {
                        self.trail.push(url);
                    }
                }
                _ => {}
            }
        }
    }

    /// Evaluate a `__iris.*` call, making sure the helper library is present.
    fn lib(&mut self, call: &str) -> Result<Json, String> {
        let js = format!("(() => {{ if (!window.__iris) {{ {} }} return {}; }})()", LIB_JS, call);
        let r = self.browser.eval(&js).map_err(|e| clean_js_error(&e));
        self.pump();
        r
    }

    fn settle(&mut self) {
        // `eval` already waits for navigations in flight; this only lets the new document finish loading.
        let _ = self.browser.wait_for_load(self.timeout_ms.min(5000));
        self.pump();
    }

    pub fn goto(&mut self, url: &str) -> Result<(), String> {
        self.pump();
        self.browser.goto(url)?;
        self.settle();
        Ok(())
    }

    pub fn click(&mut self, target: &str) -> Result<(), String> {
        self.lib(&format!("__iris.click({})", quote(target)))?;
        self.settle();
        Ok(())
    }

    pub fn fill(&mut self, target: &str, text: &str) -> Result<(), String> {
        self.lib(&format!("__iris.fill({}, {})", quote(target), quote(text)))?;
        self.settle();
        Ok(())
    }

    pub fn select(&mut self, target: &str, value: &str) -> Result<(), String> {
        self.lib(&format!("__iris.select({}, {})", quote(target), quote(value)))?;
        self.settle();
        Ok(())
    }

    pub fn check(&mut self, target: &str, on: bool) -> Result<(), String> {
        self.lib(&format!("__iris.check({}, {})", quote(target), on))?;
        self.settle();
        Ok(())
    }

    pub fn press(&mut self, key: &str) -> Result<(), String> {
        match key_code(key) {
            Some((code, name)) => {
                let text = match name {
                    "Enter" => "\r",
                    " " => " ",
                    "Tab" => "\t",
                    _ => "",
                };
                let mut down = vec![("type", Json::str(if text.is_empty() { "rawKeyDown" } else { "keyDown" })), ("key", Json::str(name)), ("code", Json::str(if name == " " { "Space" } else { name })), ("windowsVirtualKeyCode", Json::Int(code)), ("nativeVirtualKeyCode", Json::Int(code))];
                if !text.is_empty() {
                    down.push(("text", Json::str(text)));
                }
                self.browser.call("Input.dispatchKeyEvent", Json::obj(down))?;
                self.browser.call("Input.dispatchKeyEvent", Json::obj(vec![("type", Json::str("keyUp")), ("key", Json::str(name)), ("windowsVirtualKeyCode", Json::Int(code)), ("nativeVirtualKeyCode", Json::Int(code))]))?;
            }
            None if key.chars().count() == 1 => {
                self.browser.call("Input.insertText", Json::obj(vec![("text", Json::str(key))]))?;
            }
            None => return Err(format!("unknown key {:?} (use Enter, Tab, Escape, Backspace, Delete, Space, ArrowUp/Down/Left/Right, Home, End, PageUp, PageDown, or one character)", key)),
        }
        self.settle();
        Ok(())
    }

    pub fn text(&mut self, target: &str) -> Result<String, String> {
        Ok(self.lib(&format!("__iris.text({})", quote(target)))?.as_str().unwrap_or("").to_string())
    }

    pub fn value(&mut self, target: &str) -> Result<String, String> {
        Ok(self.lib(&format!("__iris.value({})", quote(target)))?.as_str().unwrap_or("").to_string())
    }

    pub fn exists(&mut self, target: &str) -> bool {
        self.lib(&format!("__iris.exists({})", quote(target))).ok().and_then(|j| j.as_bool()).unwrap_or(false)
    }

    pub fn url(&mut self) -> String {
        self.pump();
        self.browser.eval("location.href").ok().and_then(|j| j.as_str().map(|s| s.to_string())).unwrap_or_default()
    }

    pub fn title(&mut self) -> String {
        self.browser.eval("document.title").ok().and_then(|j| j.as_str().map(|s| s.to_string())).unwrap_or_default()
    }

    pub fn html(&mut self) -> String {
        self.browser.eval("document.documentElement.outerHTML").ok().and_then(|j| j.as_str().map(|s| s.to_string())).unwrap_or_default()
    }

    pub fn eval(&mut self, js: &str) -> Result<Json, String> {
        let r = self.browser.eval(js).map_err(|e| clean_js_error(&e));
        self.settle();
        r
    }

    pub fn wait_for(&mut self, target: &str, timeout_secs: f64) -> Result<(), String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_secs.max(0.1));
        loop {
            if self.exists(target) {
                return Ok(());
            }
            if std::time::Instant::now() > deadline {
                return Err(format!("timed out after {}s waiting for {:?}", timeout_secs, target));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    pub fn screenshot(&mut self, path: &str) -> Result<(), String> {
        let png = self.browser.screenshot_png()?;
        std::fs::write(path, png).map_err(|e| format!("cannot write {}: {}", path, e))
    }

    /// The fields as last reported by the page (including a fresh read of the current document).
    pub fn entered(&mut self) -> Vec<(String, String)> {
        // Ask the current page to report every control now, so untouched defaults are included.
        let _ = self.lib("__iris.reportAll()");
        self.pump();
        self.ledger.clone()
    }

    pub fn snapshot(&mut self) -> Result<Snapshot, String> {
        let j = self.lib("__iris.snapshot()")?;
        let s = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut snap = Snapshot { url: s("url"), title: s("title"), text: String::new(), elements: Vec::new() };
        let mut out = format!("URL: {}\nTITLE: {}\n", snap.url, snap.title);
        if let Some(hs) = j.get("headings").and_then(|h| h.as_arr()) {
            let hs: Vec<&str> = hs.iter().filter_map(|h| h.as_str()).collect();
            if !hs.is_empty() {
                out.push_str(&format!("HEADINGS: {}\n", hs.join(" | ")));
            }
        }
        if let Some(errs) = j.get("errors").and_then(|h| h.as_arr()) {
            for e in errs.iter().filter_map(|e| e.as_str()) {
                out.push_str(&format!("ERROR SHOWN ON PAGE: {}\n", e));
            }
        }
        out.push_str(&format!("VISIBLE TEXT: {}\nELEMENTS:\n", s("text")));
        if let Some(items) = j.get("elements").and_then(|e| e.as_arr()) {
            for it in items {
                let g = |k: &str| it.get(k).and_then(|v| v.as_str()).unwrap_or("");
                let reference = g("ref").to_string();
                let mut line = format!("{} {}", reference, g("tag"));
                if !g("type").is_empty() {
                    line.push_str(&format!("[{}]", g("type")));
                }
                for key in ["label", "name", "text", "href"] {
                    if !g(key).is_empty() {
                        line.push_str(&format!(" {}={}", key, quote(g(key))));
                    }
                }
                if let Some(v) = it.get("value").and_then(|v| v.as_str()) {
                    line.push_str(&format!(" value={}", quote(v)));
                }
                if let Some(c) = it.get("checked").and_then(|v| v.as_bool()) {
                    line.push_str(if c { " checked" } else { " unchecked" });
                }
                if let Some(opts) = it.get("options").and_then(|v| v.as_arr()) {
                    let names: Vec<String> = opts.iter().filter_map(|o| o.as_str()).map(quote).collect();
                    line.push_str(&format!(" options=[{}]", names.join(", ")));
                }
                if it.get("required").and_then(|v| v.as_bool()) == Some(true) {
                    line.push_str(" required");
                }
                if it.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
                    line.push_str(" disabled");
                }
                out.push_str(&line);
                out.push('\n');
                let locators = it.get("locators").and_then(|l| l.as_arr()).map(|l| l.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                snap.elements.push(Element { reference, line, locators });
            }
        }
        snap.text = out;
        Ok(snap)
    }

    pub fn close(&mut self) {
        self.browser.close();
    }
}

/// CDP exception descriptions look like "Error: no element matches ...\n    at ..."; keep the first line.
fn clean_js_error(e: &str) -> String {
    let first = e.lines().next().unwrap_or(e).trim();
    first.strip_prefix("Error: ").unwrap_or(first).to_string()
}
