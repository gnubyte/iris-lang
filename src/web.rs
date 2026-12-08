//! WebAssembly entry points (`wasm32-unknown-unknown`).
//!
//! The page hands this module the program bundle (sources + frozen
//! artifacts as JSON); the module compiles it, runs `init`, and then turns
//! each UI event into a new view. Programs without `view` run once and their
//! printed output is returned instead.
//!
//! This file is the only place in Iris that uses `unsafe`: reading the bytes
//! the page wrote into our memory is inherently a raw-pointer operation.

use crate::app::{self, App};
use crate::driver::{self, Project};
use crate::goal::{FrozenMode, GoalEnv};
use crate::interp::{self, Interp, OutSink};
use crate::json::Json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

#[link(wasm_import_module = "env")]
extern "C" {
    fn iris_host_log(ptr: *const u8, len: usize);
}

struct Session {
    it: Interp,
    app: Option<App>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn set_out(text: String) {
    OUT.with(|o| *o.borrow_mut() = text.into_bytes());
}

fn log(text: &str) {
    // SAFETY: the host only reads `len` bytes at `ptr` during the call.
    unsafe { iris_host_log(text.as_ptr(), text.len()) }
}

/// Send anything the program printed to the browser console.
fn flush_prints(it: &Interp) -> String {
    let printed = it.rt.restore(OutSink::Buffer(String::new()));
    if !printed.is_empty() {
        log(printed.trim_end());
    }
    printed
}

fn start(bundle_text: &str) -> Result<String, String> {
    let doc = Json::parse(bundle_text)?;
    let entry = doc.get("entry").and_then(|e| e.as_str()).ok_or("the bundle has no entry file")?.to_string();
    let mut files = HashMap::new();
    for (k, v) in doc.get("files").and_then(|f| f.as_obj()).ok_or("the bundle has no files")? {
        files.insert(k.clone(), v.as_str().unwrap_or("").to_string());
    }
    let project = Project::from_bundle(files, entry);
    let out = driver::compile(&project, &HashMap::new(), &[]);
    if crate::diag::has_errors(&out.diags) {
        let text: Vec<String> = out.diags.iter().filter(|d| d.is_error()).map(|d| crate::diag::render_human(d, &out.program.sources)).collect();
        return Err(text.join("\n"));
    }
    let fns = app::find_app(&out);
    let env = GoalEnv::new(project, FrozenMode::Frozen, None, None);
    let it = driver::new_interp(Arc::new(out.program), env, Vec::new());
    let _ = it.rt.capture();
    match fns {
        Ok(fns) => {
            for init in it.prog.inits.clone() {
                if let Err(interp::Unwind::Trap(t)) = it.call(init, Vec::new(), &[], Default::default()) {
                    return Err(it.render_trap(&t));
                }
            }
            let app = App::start(&it, fns)?;
            let html = app.render(&it);
            flush_prints(&it);
            SESSION.with(|s| *s.borrow_mut() = Some(Session { it, app: Some(app) }));
            Ok(html)
        }
        Err(_) => {
            // Not an app: run the program and show what it printed.
            let outcome = interp::run_program(&it);
            let printed = flush_prints(&it);
            let mut html = format!("<pre>{}</pre>", app::escape(&printed));
            match outcome {
                interp::Outcome::Error(m) => html.push_str(&format!("<pre style=\"color:#b00020\">error: {}</pre>", app::escape(&m))),
                interp::Outcome::Trap(m) => html.push_str(&format!("<pre style=\"color:#b00020\">{}</pre>", app::escape(&m))),
                _ => {}
            }
            SESSION.with(|s| *s.borrow_mut() = Some(Session { it, app: None }));
            Ok(html)
        }
    }
}

/// Allocate `len` bytes for the page to write into.
#[no_mangle]
pub extern "C" fn iris_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Free a buffer obtained from `iris_alloc`.
///
/// # Safety
/// `ptr` and `len` must come from one earlier `iris_alloc(len)` call.
#[no_mangle]
pub unsafe extern "C" fn iris_free(ptr: *mut u8, len: usize) {
    drop(Vec::from_raw_parts(ptr, 0, len.max(1)));
}

/// Compile and start the bundled program. Returns 0 on success; the HTML (or
/// the error text when the result is 1) is then available via `iris_out_*`.
///
/// # Safety
/// `ptr..ptr+len` must be valid UTF-8 written by the page into `iris_alloc` memory.
#[no_mangle]
pub unsafe extern "C" fn iris_start(ptr: *const u8, len: usize) -> i32 {
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).to_string();
    match start(&text) {
        Ok(html) => {
            set_out(html);
            0
        }
        Err(e) => {
            set_out(e);
            1
        }
    }
}

/// Apply one UI event (JSON) and produce the new view.
///
/// # Safety
/// `ptr..ptr+len` must be valid UTF-8 written by the page into `iris_alloc` memory.
#[no_mangle]
pub unsafe extern "C" fn iris_event(ptr: *const u8, len: usize) -> i32 {
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).to_string();
    let html = SESSION.with(|s| {
        let mut guard = s.borrow_mut();
        let session = guard.as_mut()?;
        let Session { it, app } = session;
        let app = app.as_mut()?;
        let html = app.event(it, &text);
        flush_prints(it);
        Some(html)
    });
    match html {
        Some(h) => {
            set_out(h);
            0
        }
        None => {
            set_out("the app is not running".to_string());
            1
        }
    }
}

#[no_mangle]
pub extern "C" fn iris_out_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn iris_out_len() -> usize {
    OUT.with(|o| o.borrow().len())
}
