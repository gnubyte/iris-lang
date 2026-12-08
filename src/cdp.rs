//! Browser automation over the Chrome DevTools Protocol (CDP), on std alone.
//!
//! `Browser::launch` starts Edge/Chrome/Chromium with a throwaway profile, attaches to its first
//! tab over the DevTools WebSocket and drives that tab: navigate, evaluate JavaScript, receive
//! binding calls, take screenshots. The child process and its profile directory are removed on
//! `close`/drop.
//!
//! The navigation handling rests on three observed properties of Chromium:
//! * Events and replies from the page arrive on one ordered stream.
//! * A page announces a navigation it starts (form submit, link click, `location = ...`) with
//!   `Page.frameRequestedNavigation` synchronously, i.e. before the reply to the command that
//!   caused it.
//! * Once the browser has registered a navigation, it holds further page commands back and
//!   delivers them to the new document after that has committed.
//!
//! So when an action that navigates returns, we already know a navigation is coming, and the
//! next `eval` waits for the new page instead of racing the old one.

use crate::json::Json;
use crate::net::{base64_decode, http_request, WebSocket};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Cap for the general event queue: nobody is obliged to drain it, so it must not grow forever.
const MAX_EVENTS: usize = 10_000;
/// Interval between the page-state polls of `wait_for_load`.
const POLL: Duration = Duration::from_millis(50);
/// A navigation the page announced normally starts within milliseconds (about 60 ms after a real
/// input click, whose follow-up work Chromium defers a little). If it still has not started after
/// this long (cancelled by the page, handed to an external protocol handler, ...) stop expecting it.
const NAV_START_GRACE: Duration = Duration::from_millis(1000);

pub struct BrowserOpts {
    pub headless: bool,
    /// Browser executable; `None` means `Browser::find_executable()`.
    pub exe: Option<String>,
    pub width: u32,
    pub height: u32,
    /// Startup timeout and default timeout of every later call, in milliseconds.
    pub timeout_ms: u64,
}

impl Default for BrowserOpts {
    fn default() -> Self {
        BrowserOpts { headless: true, exe: None, width: 1280, height: 900, timeout_ms: 15_000 }
    }
}

pub struct Browser {
    child: Option<Child>,
    ws: Option<WebSocket>,
    profile: PathBuf,
    timeout_ms: u64,
    next_id: i64,
    main_frame: String,
    /// `Runtime.bindingCalled` events not yet handed out, as (binding name, payload).
    bindings: Vec<(String, String)>,
    /// Every other event, oldest first, for `take_events`.
    events: VecDeque<Json>,
    /// When the page announced a navigation of the main frame that has not started yet.
    nav_requested: Option<Instant>,
    /// Main frame is between `frameStartedLoading` and `frameStoppedLoading`.
    loading: bool,
    /// Kind of the JavaScript dialog (alert, confirm, ...) currently blocking the page, if any.
    dialog: Option<String>,
    closed: bool,
}

/// `now + timeout`, saturating: `Instant + Duration` panics on overflow, and a caller may pass
/// `u64::MAX` milliseconds to mean "practically forever".
fn after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or(now + Duration::from_secs(365 * 24 * 3600))
}

/// Move one member out of a JSON object (avoids cloning multi-megabyte results).
fn take(obj: Json, key: &str) -> Option<Json> {
    match obj {
        Json::Obj(pairs) => pairs.into_iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// Errors that mean "the page navigated under the script", not "the script is wrong".
fn is_context_error(message: &str) -> bool {
    ["Execution context was destroyed", "Cannot find context", "Inspected target navigated or closed", "Promise was collected"]
        .iter()
        .any(|s| message.contains(s))
}

/// Poll a child for exit without ever blocking longer than `within`.
fn exited(child: &mut Child, within: Duration) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(None) if start.elapsed() < within => thread::sleep(Duration::from_millis(10)),
            Ok(None) => return false,
            _ => return true, // exited (or no longer ours to wait for)
        }
    }
}

impl Browser {
    /// Order: env var IRIS_BROWSER (full path, taken as is), then Microsoft Edge, Google Chrome
    /// and Chromium in the standard install locations of the current OS.
    pub fn find_executable() -> Option<String> {
        if let Some(path) = std::env::var_os("IRIS_BROWSER").filter(|p| !p.is_empty()) {
            return Some(path.to_string_lossy().into_owned());
        }
        let env_dirs = |vars: &[&str]| -> Vec<PathBuf> { vars.iter().filter_map(std::env::var_os).map(PathBuf::from).collect() };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            let mut bases = env_dirs(&["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]);
            bases.extend([r"C:\Program Files (x86)", r"C:\Program Files"].map(PathBuf::from)); // if the variables are unset
            for app in [r"Microsoft\Edge\Application\msedge.exe", r"Google\Chrome\Application\chrome.exe", r"Chromium\Application\chrome.exe"] {
                candidates.extend(bases.iter().map(|base| base.join(app)));
            }
        } else if cfg!(target_os = "macos") {
            for app in ["Microsoft Edge", "Google Chrome", "Chromium"] {
                candidates.push(PathBuf::from(format!("/Applications/{0}.app/Contents/MacOS/{0}", app)));
            }
        } else {
            let path_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
            for name in ["microsoft-edge", "google-chrome", "chromium", "chromium-browser"] {
                candidates.extend(path_dirs.iter().map(|dir| dir.join(name)));
            }
        }
        candidates.into_iter().find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
    }

    /// Start the browser with a fresh profile and attach to its first tab (`about:blank`).
    pub fn launch(opts: &BrowserOpts) -> Result<Browser, String> {
        let exe = match opts.exe.clone().or_else(Browser::find_executable) {
            Some(exe) => exe,
            None => return Err("no Edge, Chrome or Chromium found; set IRIS_BROWSER to the browser executable".into()),
        };
        // pid + clock + counter: unique across processes and across launches within this one.
        static LAUNCHES: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let name = format!("iris-browser-{}-{}-{}", std::process::id(), nanos, LAUNCHES.fetch_add(1, Ordering::Relaxed));
        let profile = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&profile).map_err(|e| format!("cannot create browser profile dir: {}", e))?;
        let mut profile_arg = OsString::from("--user-data-dir=");
        profile_arg.push(&profile);

        let mut cmd = Command::new(&exe);
        // Port 0 lets the browser pick a free port; it reports the choice in the profile dir.
        cmd.arg("--remote-debugging-port=0").arg(profile_arg);
        cmd.args(["--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-sync", "--disable-background-networking"]);
        // Needed so that binding calls made while a page is being left are delivered: by default
        // Chromium gives every navigation a new frame host and detaches DevTools from the old
        // document *before* its pagehide/unload handlers run, so `Runtime.bindingCalled` (and
        // console output) from those handlers is dropped inside the browser. With these two
        // features off, same-site navigations keep their frame host and nothing is lost.
        // (Cross-site navigations still switch processes; calls from pagehide are lost there.)
        cmd.arg("--disable-features=RenderDocument,BackForwardCache");
        if let Ok(extra) = std::env::var("IRIS_BROWSER_ARGS") {
            cmd.args(extra.split_whitespace());
        }
        cmd.arg(format!("--window-size={},{}", opts.width, opts.height));
        if opts.headless {
            cmd.arg("--headless=new");
        }
        // Null stdio: nobody reads the browser's log output, and an unread pipe would stall it.
        cmd.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&profile);
                return Err(format!("cannot start browser {}: {}", exe, e));
            }
        };
        // From here on the Browser owns child and profile, so every early return cleans up via Drop.
        let mut browser = Browser {
            child: Some(child),
            ws: None,
            profile,
            timeout_ms: opts.timeout_ms,
            next_id: 0,
            main_frame: String::new(),
            bindings: Vec::new(),
            events: VecDeque::new(),
            nav_requested: None,
            loading: false,
            dialog: None,
            closed: false,
        };
        browser.attach(after(browser.timeout()))?;
        Ok(browser)
    }

    /// Find the DevTools port, pick the page target and open the protocol session.
    fn attach(&mut self, deadline: Instant) -> Result<(), String> {
        let left_ms = |what: &str| match deadline.saturating_duration_since(Instant::now()).as_millis() as u64 {
            0 => Err(format!("timed out waiting for the browser's {}", what)),
            ms => Ok(ms),
        };
        // The browser writes "<port>\n<browser endpoint path>\n" once its DevTools server listens.
        let port_file = self.profile.join("DevToolsActivePort");
        let port = loop {
            let text = std::fs::read_to_string(&port_file).unwrap_or_default();
            // Only trust a newline-terminated first line: the file may be caught half-written.
            if let Some(Ok(port)) = text.split_once('\n').map(|(line, _)| line.trim().parse::<u16>()) {
                break port;
            }
            if let Some(Ok(Some(status))) = self.child.as_mut().map(|c| c.try_wait()) {
                return Err(format!("browser exited during startup ({})", status));
            }
            left_ms("DevTools port")?;
            thread::sleep(Duration::from_millis(20));
        };
        // The tab may take a moment to show up in the target list.
        let ws_url = loop {
            let list = http_request("GET", &format!("http://127.0.0.1:{}/json/list", port), &[], None, left_ms("target list")?.min(2000));
            let targets = list.ok().and_then(|resp| Json::parse(&resp.text()).ok());
            let pages = targets.as_ref().and_then(Json::as_arr).map(|all| all.iter().filter(|t| t.get("type").and_then(Json::as_str) == Some("page")));
            // Prefer the blank tab we asked for over pages the browser may open on its own.
            let page = pages.and_then(|pages| pages.min_by_key(|t| t.get("url").and_then(Json::as_str) != Some("about:blank")));
            if let Some(url) = page.and_then(|p| p.get("webSocketDebuggerUrl")).and_then(Json::as_str) {
                break url.to_string();
            }
            left_ms("page target")?;
            thread::sleep(Duration::from_millis(20));
        };
        self.ws = Some(WebSocket::connect(&ws_url, left_ms("DevTools socket")?)?);
        self.call("Page.enable", Json::Null)?;
        self.call("Runtime.enable", Json::Null)?;
        let tree = self.call("Page.getFrameTree", Json::Null)?;
        self.main_frame = tree.path(&["frameTree", "frame", "id"]).and_then(Json::as_str).unwrap_or("").to_string();
        Ok(())
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// Suffix for timeout errors: an open alert/confirm/prompt is the classic reason for a page
    /// to stop answering, so name it instead of leaving a riddle.
    fn dialog_hint(&self) -> String {
        match &self.dialog {
            Some(kind) => format!(": a JavaScript {} dialog is open (answer it with Page.handleJavaScriptDialog)", kind),
            None => String::new(),
        }
    }

    /// Raw CDP command: sends `{"id":N,"method":..,"params":..}` and returns the `result` of the
    /// reply with that id. Events arriving meanwhile are queued, never dropped. A CDP `error`
    /// reply becomes `Err(message)`.
    pub fn call(&mut self, method: &str, params: Json) -> Result<Json, String> {
        self.call_within(method, params, self.timeout())
    }

    fn call_within(&mut self, method: &str, params: Json, timeout: Duration) -> Result<Json, String> {
        const GONE: &str = "browser is closed";
        self.next_id += 1;
        let id = self.next_id;
        let mut request = vec![("id", Json::Int(id)), ("method", Json::str(method))];
        if matches!(params, Json::Obj(_)) {
            request.push(("params", params)); // anything else (e.g. Null) means "no parameters"
        }
        let lost = |e: String| format!("browser connection lost ({})", e);
        self.ws.as_mut().ok_or(GONE)?.send_text(&Json::obj(request).dump()).map_err(lost)?;
        let deadline = after(timeout);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timed out waiting for {}{}", method, self.dialog_hint()));
            }
            let text = match self.ws.as_mut().ok_or(GONE)?.recv_text((left.as_millis() as u64).max(1)).map_err(lost)? {
                Some(text) => text,
                None => continue,
            };
            let msg = match Json::parse(&text) {
                Ok(msg) => msg,
                // Unparseable (e.g. nested deeper than our JSON parser allows): fatal only if it
                // is the reply we are waiting for.
                Err(e) if text.contains(&format!("\"id\":{}", id)) => return Err(format!("unreadable reply to {}: {}", method, e)),
                Err(_) => continue,
            };
            if msg.get("id").and_then(Json::as_i64) != Some(id) {
                self.on_message(msg); // an event, or the late reply to a call that timed out
                continue;
            }
            if let Some(error) = msg.get("error") {
                return Err(error.get("message").and_then(Json::as_str).unwrap_or("CDP error").to_string());
            }
            return Ok(take(msg, "result").unwrap_or(Json::Null));
        }
    }

    /// File an incoming non-reply message: binding calls and events go to their queues, and
    /// navigation events of the main frame update what we know about the page.
    fn on_message(&mut self, msg: Json) {
        let Some(method) = msg.get("method").and_then(Json::as_str) else { return };
        let field = |key: &str| msg.get("params").and_then(|p| p.get(key)).and_then(Json::as_str).unwrap_or("");
        let main = field("frameId") == self.main_frame;
        match method {
            "Runtime.bindingCalled" => {
                self.bindings.push((field("name").to_string(), field("payload").to_string()));
                return;
            }
            // Only navigations that replace this tab's document matter (not new tabs or downloads).
            "Page.frameRequestedNavigation" if main && field("disposition") == "currentTab" => self.nav_requested = Some(Instant::now()),
            "Page.frameStartedNavigating" | "Page.frameStartedLoading" if main => {
                self.nav_requested = None;
                self.loading = true;
            }
            "Page.frameStoppedLoading" if main => self.loading = false,
            "Page.javascriptDialogOpening" => self.dialog = Some(field("type").to_string()),
            "Page.javascriptDialogClosed" => self.dialog = None,
            _ => {}
        }
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(msg);
    }

    /// Process whatever the socket has already delivered, without waiting.
    fn pump(&mut self) {
        while let Some(Ok(Some(text))) = self.ws.as_mut().map(|ws| ws.recv_text(0)) {
            if let Ok(msg) = Json::parse(&text) {
                self.on_message(msg);
            }
        }
    }

    /// Sleep for `duration` while still reading the socket, so events keep being filed.
    fn idle(&mut self, duration: Duration) {
        let until = after(duration);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match self.ws.as_mut().map(|ws| ws.recv_text((left.as_millis() as u64).max(1))) {
                Some(Ok(Some(text))) => {
                    if let Ok(msg) = Json::parse(&text) {
                        self.on_message(msg);
                    }
                }
                Some(Ok(None)) => {}
                _ => return thread::sleep(left), // connection gone: the next command reports it
            }
        }
    }

    /// Is the main frame about to be, or being, replaced by a new document?
    fn navigating(&mut self) -> bool {
        if self.nav_requested.is_some_and(|at| at.elapsed() > NAV_START_GRACE) {
            self.nav_requested = None;
        }
        self.loading || self.nav_requested.is_some()
    }

    /// Before a command that looks at the page: if a navigation is in flight, let it land, so the
    /// command sees the new document rather than the one being replaced or a half-parsed one.
    fn settle(&mut self) -> Result<(), String> {
        self.pump();
        if !self.navigating() {
            // A no-op round trip through the page. Events are ordered with replies from the page,
            // so afterwards we have seen everything the page emitted so far. That matters after a
            // raw `Input.*` click: its reply comes from the browser and can overtake the page's
            // announcement that the click started a navigation.
            match self.eval_once("0", true, self.timeout()) {
                // Unresponsive page or dead connection: the real command would fail the same way.
                Err((message, false)) if !is_context_error(&message) => return Err(message),
                _ => {}
            }
        }
        if self.navigating() {
            // Best effort: if the load never finishes, wait_for_load forgets it and we carry on.
            let _ = self.wait_for_load(self.timeout_ms);
        }
        Ok(())
    }

    /// One `Runtime.evaluate`. The flag in the error is true for a JavaScript exception and
    /// false for a protocol-level failure.
    fn eval_once(&mut self, js: &str, by_value: bool, timeout: Duration) -> Result<Json, (String, bool)> {
        let on = Json::Bool(true);
        let params = Json::obj(vec![("expression", Json::str(js)), ("returnByValue", Json::Bool(by_value)), ("awaitPromise", on.clone()), ("userGesture", on)]);
        let reply = self.call_within("Runtime.evaluate", params, timeout).map_err(|e| (e, false))?;
        if let Some(details) = reply.get("exceptionDetails") {
            let thrown = details.get("exception");
            let text = |key: &str| thrown.and_then(|t| t.get(key)).and_then(Json::as_str).map(str::to_string);
            // Error objects carry a description ("TypeError: ...\n    at ..."); a thrown
            // primitive only has a value; failing both, the generic text ("Uncaught").
            let description = text("description")
                .or_else(|| thrown.and_then(|t| t.get("value")).map(|v| format!("Uncaught {}", v.as_str().map(str::to_string).unwrap_or_else(|| v.dump()))))
                .or_else(|| details.get("text").and_then(Json::as_str).map(str::to_string));
            return Err((description.unwrap_or_else(|| "JavaScript exception".into()), true));
        }
        // No "value" member means undefined (or a value JSON cannot express, such as NaN).
        Ok(take(reply, "result").and_then(|result| take(result, "value")).unwrap_or(Json::Null))
    }

    /// Evaluate JavaScript in the page (`returnByValue`, `awaitPromise`, `userGesture`) and
    /// return its value as JSON (`undefined` becomes `Json::Null`). A thrown exception becomes
    /// `Err(description)`.
    ///
    /// Navigation safety: if an earlier action started a navigation, this first waits for the
    /// new page to load. If the script fails because the page navigated away under it (execution
    /// context destroyed, or an exception thrown on a page that was already being replaced), it
    /// waits for the load and runs the script once more.
    pub fn eval(&mut self, js: &str) -> Result<Json, String> {
        self.settle()?;
        let first = self.eval_once(js, true, self.timeout());
        let retry = match &first {
            Ok(_) => false,
            Err((message, _)) if is_context_error(message) => true,
            Err((_, is_exception)) => *is_exception && self.navigating(),
        };
        if !retry {
            return first.map_err(|(message, _)| message);
        }
        self.wait_for_load(self.timeout_ms)?;
        self.eval_once(js, true, self.timeout()).map_err(|(message, _)| message)
    }

    /// Wait until the page is settled: no navigation in flight and `document.readyState ==
    /// "complete"` on two consecutive polls ~50 ms apart with the same `location.href`.
    /// Context-destroyed errors while a navigation commits are expected and tolerated.
    pub fn wait_for_load(&mut self, timeout_ms: u64) -> Result<(), String> {
        let deadline = after(Duration::from_millis(timeout_ms));
        let mut settled_at: Option<String> = None; // href of the previous poll, if it saw a settled page
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            // While a navigation is in flight the browser holds this command back until the new
            // document exists, so once a navigation has started a poll cannot see the old page.
            match self.eval_once("[document.readyState, location.href]", true, left) {
                Ok(state) => {
                    let complete = state.idx(0).and_then(Json::as_str) == Some("complete");
                    let href = state.idx(1).and_then(Json::as_str).unwrap_or("").to_string();
                    if !complete || self.navigating() {
                        settled_at = None;
                    } else if settled_at.as_deref() == Some(href.as_str()) {
                        return Ok(());
                    } else {
                        settled_at = Some(href);
                    }
                }
                Err((message, _)) if is_context_error(&message) => settled_at = None,
                Err((message, _)) if message.starts_with("timed out") => break,
                Err((message, _)) => return Err(message),
            }
            self.idle(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
        // Give up on this load for good, so later commands do not wait for it all over again.
        self.loading = false;
        self.nav_requested = None;
        Err(format!("timed out after {} ms waiting for the page to load{}", timeout_ms, self.dialog_hint()))
    }

    /// `Page.navigate` (failing on its `errorText`), then `wait_for_load`.
    pub fn goto(&mut self, url: &str) -> Result<(), String> {
        let reply = self.call("Page.navigate", Json::obj(vec![("url", Json::str(url))]))?;
        match reply.get("errorText").and_then(Json::as_str) {
            Some(error) if !error.is_empty() => Err(format!("navigation failed: {}", error)),
            _ => self.wait_for_load(self.timeout_ms),
        }
    }

    /// Registers `js` to run in every future document before the page's own scripts, and also
    /// runs it in the current page now. An exception thrown by that immediate run is returned
    /// as `Err` (the registration for future documents stays in place).
    pub fn add_init_script(&mut self, js: &str) -> Result<(), String> {
        self.call("Page.addScriptToEvaluateOnNewDocument", Json::obj(vec![("source", Json::str(js))]))?;
        // Not by value: the script's completion value is irrelevant and may not be serializable.
        match self.eval_once(js, false, self.timeout()) {
            // The page navigated meanwhile: the new document runs the script via the registration.
            Err((message, _)) if is_context_error(&message) => Ok(()),
            other => other.map(|_| ()).map_err(|(message, _)| message),
        }
    }

    /// `Runtime.addBinding`: page JS can then call `window[name](string)`, which reaches us as a
    /// binding call. The binding exists in the current page and survives navigations.
    pub fn add_binding(&mut self, name: &str) -> Result<(), String> {
        self.call("Runtime.addBinding", Json::obj(vec![("name", Json::str(name))])).map(|_| ())
    }

    /// Drain all binding calls received so far as (binding name, payload), oldest first.
    pub fn take_binding_calls(&mut self) -> Vec<(String, String)> {
        self.pump();
        std::mem::take(&mut self.bindings)
    }

    /// Drain every other CDP event received so far (`{"method":..,"params":..}`), oldest first:
    /// console messages, dialogs, network events of domains enabled through `call`, and so on.
    /// The queue keeps the most recent 10 000 events.
    #[allow(dead_code)] // optional part of the API; the runtime does not consume events yet
    pub fn take_events(&mut self) -> Vec<Json> {
        self.pump();
        self.events.drain(..).collect()
    }

    /// `Page.captureScreenshot` of the viewport, decoded to PNG bytes.
    pub fn screenshot_png(&mut self) -> Result<Vec<u8>, String> {
        self.settle()?;
        let reply = self.call("Page.captureScreenshot", Json::obj(vec![("format", Json::str("png"))]))?;
        match reply.get("data").and_then(Json::as_str) {
            Some(data) => base64_decode(data),
            None => Err("screenshot reply carried no image data".into()),
        }
    }

    /// Best-effort `Browser.close`, then kill the child if it is still alive, then remove the
    /// temp profile dir. Idempotent; also runs on drop.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        // Ask nicely first: a clean exit stops the helper processes and releases the profile's
        // file locks sooner than a kill does. Id 0 is never used by `call`.
        let mut ws = self.ws.take();
        let asked = ws.as_mut().is_some_and(|ws| ws.send_text(r#"{"id":0,"method":"Browser.close"}"#).is_ok());
        if let Some(mut child) = self.child.take() {
            if !exited(&mut child, Duration::from_millis(if asked { 3000 } else { 0 })) {
                let _ = child.kill();
                exited(&mut child, Duration::from_millis(2000)); // reap it; never a blocking wait()
            }
        }
        drop(ws); // only now: the socket had to stay open for the browser to read the request
        // Helper processes can hold files in the profile for a moment after the main one is gone.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&self.profile).is_ok() || !self.profile.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.close();
    }
}
