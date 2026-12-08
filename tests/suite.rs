//! End-to-end test suite: runs the real `iris` binary on the programs under `tests/`.
//!
//!   tests/run/*.iris     must run and print exactly the contents of the matching `.out` file
//!   tests/trap/*.iris    must stop with a trap whose report contains the `# expect-trap:` text
//!   tests/errors/*.iris  must be rejected by `iris check` with exactly the codes in `# expect:`
//!
//! Regenerate expected output after an intended change with:  IRIS_BLESS=1 cargo test

use std::path::{Path, PathBuf};
use std::process::Command;

fn iris() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_iris"));
    c.env("IRIS_QUIET", "1").env("IRIS_SEED", "42").env_remove("IRIS_PROVIDER").env_remove("IRIS_MODEL").env_remove("OPENAI_API_KEY").env_remove("OPENAI_BASE_URL").env_remove("ANTHROPIC_BASE_URL").env_remove("ANTHROPIC_AUTH_TOKEN");
    c
}

fn files(dir: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(dir))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().map(|x| x == "iris").unwrap_or(false)).collect())
        .unwrap_or_default();
    out.sort();
    out
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[test]
fn run_programs() {
    let mut failures = Vec::new();
    let mut count = 0;
    for path in files("tests/run") {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with("browser_") && std::env::var("IRIS_TEST_BROWSER").is_err() {
            continue; // needs a local Chromium-based browser; opt in with IRIS_TEST_BROWSER=1
        }
        count += 1;
        let out = iris().arg("run").arg(&path).arg("--frozen").output().expect("cannot run iris");
        let got = text(&out.stdout);
        let expected_path = path.with_extension("out");
        if std::env::var("IRIS_BLESS").is_ok() {
            std::fs::write(&expected_path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&expected_path).map(|s| s.replace("\r\n", "\n")).unwrap_or_default();
        if !out.status.success() {
            failures.push(format!("{}: exited with {:?}\n{}", name, out.status.code(), text(&out.stderr)));
        } else if got != want {
            let line = got.lines().zip(want.lines()).position(|(a, b)| a != b).unwrap_or(got.lines().count().min(want.lines().count()));
            failures.push(format!(
                "{}: output differs at line {}\n  got:      {}\n  expected: {}",
                name,
                line + 1,
                got.lines().nth(line).unwrap_or("<end>"),
                want.lines().nth(line).unwrap_or("<end>")
            ));
        }
    }
    assert!(count > 0, "no test programs found");
    assert!(failures.is_empty(), "{} program(s) failed:\n{}", failures.len(), failures.join("\n"));
}

/// Goals solved through the real provider code paths (HTTP and all), against fake
/// model servers that are themselves Iris programs. No network, no credentials.
#[test]
fn providers() {
    let mut failures = Vec::new();
    for path in files("tests/live") {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let out = iris().arg("run").arg(&path).env("ANTHROPIC_API_KEY", "test-key-for-the-local-fake-server").output().expect("cannot run iris");
        let got = text(&out.stdout);
        let expected_path = path.with_extension("out");
        if std::env::var("IRIS_BLESS").is_ok() {
            std::fs::write(&expected_path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&expected_path).map(|s| s.replace("\r\n", "\n")).unwrap_or_default();
        if !out.status.success() || got != want {
            failures.push(format!("{}: exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", name, out.status.code(), got, text(&out.stderr)));
        }
    }
    assert!(failures.is_empty(), "{} provider test(s) failed:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn traps() {
    let mut failures = Vec::new();
    for path in files("tests/trap") {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&path).unwrap();
        let want = src.lines().find_map(|l| l.strip_prefix("# expect-trap:")).map(|s| s.trim().to_string()).unwrap_or_default();
        let out = iris().arg("run").arg(&path).output().expect("cannot run iris");
        let err = text(&out.stderr);
        if out.status.code() != Some(2) {
            failures.push(format!("{}: expected exit code 2 (trap), got {:?}\n{}", name, out.status.code(), err));
        } else if !err.contains(&want) {
            failures.push(format!("{}: trap report does not contain {:?}:\n{}", name, want, err));
        }
    }
    assert!(failures.is_empty(), "{} trap test(s) failed:\n{}", failures.len(), failures.join("\n"));
}

/// The frozen browser trace of the order wizard replays with no model, with fresh inputs,
/// and every check is measured again. Needs Edge/Chrome: opt in with IRIS_TEST_BROWSER=1.
#[test]
fn browser_replay() {
    if std::env::var("IRIS_TEST_BROWSER").is_err() {
        return;
    }
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/wizard/order.iris");
    let out = iris().arg("run").arg(&example).arg("--frozen").output().expect("cannot run iris");
    let got = text(&out.stdout);
    assert!(out.status.success() && got.contains("order placed: IR-573127 (receipt to ada@example.com)"), "replay failed:\n{}\n{}", got, text(&out.stderr));
    let out = iris().arg("run").arg(&example).arg("--frozen").arg("--").arg("grace@hopper.dev").arg("10001").output().expect("cannot run iris");
    let got = text(&out.stdout);
    assert!(out.status.success() && got.contains("receipt to grace@hopper.dev") && got.contains("server received zip: 10001"), "replay with new inputs failed:\n{}\n{}", got, text(&out.stderr));
    // An input the site rejects must be reported, not papered over.
    let out = iris().arg("run").arg(&example).arg("--frozen").arg("--").arg("grace@hopper.dev").arg("9410").output().expect("cannot run iris");
    assert!(!out.status.success() && text(&out.stderr).contains("ZIP code must be exactly 5 digits"), "an invalid input was not detected:\n{}", text(&out.stderr));
}

/// Pull `"code": "E0123"` values out of `iris check --json` output without a JSON library.
fn codes_in(json: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(i) = rest.find("\"code\": \"") {
        let tail = &rest[i + 9..];
        let end = tail.find('"').unwrap_or(0);
        out.push(tail[..end].to_string());
        rest = &tail[end..];
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn diagnostics() {
    let mut failures = Vec::new();
    for path in files("tests/errors") {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&path).unwrap();
        let Some(spec) = src.lines().find_map(|l| l.strip_prefix("# expect:")) else { continue };
        let mut want: Vec<String> = spec.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        want.sort();
        want.dedup();
        let out = iris().arg("check").arg(&path).arg("--json").output().expect("cannot run iris");
        let got = codes_in(&text(&out.stdout));
        if got != want {
            failures.push(format!("{}:\n  got:      {}\n  expected: {}", name, got.join(", "), want.join(", ")));
        }
    }
    assert!(failures.is_empty(), "{} diagnostic test(s) failed:\n{}", failures.len(), failures.join("\n"));
}

/// `iris fix` must turn the Python/JS-flavoured file into a program that checks clean.
#[test]
fn fix_repairs_mechanical_errors() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fix");
    for path in files("tests/fix") {
        let tmp = std::env::temp_dir().join(format!("iris-fix-{}-{}", std::process::id(), path.file_name().unwrap().to_string_lossy()));
        std::fs::copy(&path, &tmp).unwrap();
        let out = iris().arg("fix").arg(&tmp).output().expect("cannot run iris");
        let fixed = std::fs::read_to_string(&tmp).unwrap_or_default();
        let _ = std::fs::remove_file(&tmp);
        assert!(out.status.success(), "{}: `iris fix` left errors:\n{}\n--- file after fixes ---\n{}", path.display(), text(&out.stderr), fixed);
        let want = std::fs::read_to_string(path.with_extension("fixed")).map(|s| s.replace("\r\n", "\n")).unwrap_or_default();
        if std::env::var("IRIS_BLESS").is_ok() {
            std::fs::write(path.with_extension("fixed"), &fixed).unwrap();
        } else {
            assert_eq!(fixed.replace("\r\n", "\n"), want, "{}: fixed text differs from the .fixed file", path.display());
        }
    }
    let _ = dir;
}

/// Ahead-of-time compilation (`iris build --aot`): every test program is compiled to
/// machine code and must print exactly what the interpreter prints; every trap test must
/// stop with the same exit code and the same report. The same executable is then run
/// with its compiled functions switched off, which must not change anything either.
/// Needs `rustc` on the PATH: opt in with IRIS_TEST_AOT=1.
#[test]
fn aot_matches_interpreter() {
    if std::env::var("IRIS_TEST_AOT").is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("iris-aot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe_for = |path: &Path| dir.join(format!("{}{}", path.file_stem().unwrap().to_string_lossy(), if cfg!(windows) { ".exe" } else { "" }));
    let mut failures = Vec::new();
    let mut count = 0;
    let mut programs = files("tests/run");
    programs.extend(files("tests/trap"));
    for path in programs {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with("browser_") && std::env::var("IRIS_TEST_BROWSER").is_err() {
            continue;
        }
        count += 1;
        let exe = exe_for(&path);
        let build = iris().arg("build").arg(&path).arg("--aot").arg("--frozen").arg("-o").arg(&exe).output().expect("cannot run iris");
        if !build.status.success() {
            failures.push(format!("{}: did not build\n{}", name, text(&build.stderr)));
            continue;
        }
        let report = text(&build.stdout);
        if report.contains("interpreted:") {
            failures.push(format!("{}: some functions were not compiled\n{}", name, report));
        }
        // The interpreter is given the same working directory and relative path the bundle records.
        let parent = path.parent().unwrap();
        let want = iris().current_dir(parent).arg("run").arg(path.file_name().unwrap()).arg("--frozen").output().expect("cannot run iris");
        for forced_off in [false, true] {
            let mut cmd = Command::new(&exe);
            cmd.current_dir(parent).env("IRIS_QUIET", "1").env("IRIS_SEED", "42");
            if forced_off {
                cmd.env("IRIS_NO_NATIVE", "1");
            }
            let got = cmd.output().expect("cannot run the compiled program");
            let label = if forced_off { "compiled executable with IRIS_NO_NATIVE=1" } else { "compiled executable" };
            if got.status.code() != want.status.code() {
                failures.push(format!("{} ({}): exit {:?}, interpreter {:?}\n{}", name, label, got.status.code(), want.status.code(), text(&got.stderr)));
            } else if text(&got.stdout) != text(&want.stdout) {
                failures.push(format!("{} ({}): output differs from the interpreter", name, label));
            } else if text(&got.stderr) != text(&want.stderr) {
                failures.push(format!("{} ({}): error report differs\n--- compiled ---\n{}\n--- interpreter ---\n{}", name, label, text(&got.stderr), text(&want.stderr)));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(count > 0, "no test programs found");
    assert!(failures.is_empty(), "{} ahead-of-time check(s) failed:\n{}", failures.len(), failures.join("\n"));
}

// ---------------------------------------------------------------- app events

/// One running app, driven exactly as its page drives it: the page script reads an element's
/// `data-msg` (a typed message as JSON) or `data-on` (the name of a string event) and hands
/// the runtime a JSON event. Both shells — the desktop window (`iris app`) and the
/// WebAssembly page (`iris build --target web`) — call this same `App::event`.
struct Page {
    it: iris_rt::interp::Interp,
    app: iris_rt::app::App,
    html: String,
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// The opening tag of the first element whose tag text contains `marker`.
fn tag_with<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html.find(marker).unwrap_or_else(|| panic!("no element with {:?} in:\n{}", marker, html));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

/// The value of an attribute of a tag, as the browser would report it (entities decoded).
fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!(" {}=\"", name);
    let at = tag.find(&key)? + key.len();
    let end = at + tag[at..].find('"')?;
    Some(unescape(&tag[at..end]))
}

impl Page {
    fn open(rel: &str) -> Page {
        use iris_rt::{app, driver, goal};
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        let project = driver::Project::from_entry(&path.to_string_lossy());
        let out = driver::compile(&project, &std::collections::HashMap::new(), &[]);
        let errors: Vec<String> = out.diags.iter().filter(|d| d.is_error()).map(|d| format!("{}: {}", d.code, d.message)).collect();
        assert!(errors.is_empty(), "{} does not compile:\n{}", rel, errors.join("\n"));
        let fns = app::find_app(&out).unwrap_or_else(|e| panic!("{} is not an app: {}", rel, e));
        let env = goal::GoalEnv::new(project, goal::FrozenMode::Frozen, None, None);
        let it = driver::new_interp(std::sync::Arc::new(out.program), env, Vec::new());
        for init in it.prog.inits.clone() {
            assert!(it.call(init, Vec::new(), &[], Default::default()).is_ok(), "module initialisation failed");
        }
        let app = app::App::start(&it, fns).unwrap();
        let html = app.render(&it);
        Page { it, app, html }
    }

    fn send(&mut self, event: iris_rt::json::Json) {
        self.html = self.app.event(&self.it, &event.dump());
    }

    /// What the page script sends for the element whose tag contains `marker`:
    /// `{msg, value}` for a typed message, `{name, value, arg}` for a string event.
    fn fire(&mut self, marker: &str, value: &str, on_enter: bool) {
        use iris_rt::json::Json;
        let tag = tag_with(&self.html, marker).to_string();
        let typed = attr(&tag, if on_enter { "data-enter-msg" } else { "data-msg" });
        let event = match typed {
            Some(msg) => Json::obj(vec![("msg", Json::str(msg)), ("value", Json::str(value))]),
            None => {
                let name = attr(&tag, if on_enter { "data-enter" } else { "data-on" }).unwrap_or_else(|| panic!("the element sends nothing: {}", tag));
                Json::obj(vec![("name", Json::str(name)), ("value", Json::str(value)), ("arg", Json::str(attr(&tag, "data-arg").unwrap_or_default()))])
            }
        };
        self.send(event);
    }
}

/// Run a test body on a thread with room for the interpreter's recursion.
fn with_stack(f: impl FnOnce() + Send + 'static) {
    let r = std::thread::Builder::new().stack_size(64 * 1024 * 1024).spawn(f).unwrap().join();
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn app_typed_messages() {
    with_stack(|| {
        let mut page = Page::open("tests/app/typed.iris");
        assert!(page.html.contains("<h1>: 0</h1>"), "{}", page.html);
        // An input: the variant named by the view receives the text the user typed, unchanged.
        page.fire("placeholder=\"Name\"", " Ada \"Countess\" <Lovelace> ", false);
        assert!(page.html.contains("<h1> Ada &quot;Countess&quot; &lt;Lovelace&gt; : 0</h1>"), "{}", page.html);
        page.fire("placeholder=\"Name\"", "ada", false);
        // Buttons send constant messages, with or without data.
        page.fire(">Add<", "", false);
        page.fire("AddMany", "", false);
        assert!(page.html.contains("<h1>ada: 11</h1>"), "{}", page.html);
        // A select and a checkbox hand their value to the variant, too.
        page.fire("<select", "5", false);
        page.fire(">Add<", "", false);
        page.fire("type=\"checkbox\"", "true", false);
        assert!(page.html.contains("<h1>ADA: 16</h1>"), "{}", page.html);
        assert!(tag_with(&page.html, "type=\"checkbox\"").contains("checked"), "{}", page.html);
        // A handler that fills one field of a larger message.
        page.fire("Note", "remember", false);
        assert!(page.html.contains("[[7,&quot;remember&quot;]]"), "{}", page.html);
        // Enter sends its own message, with the input's text.
        page.fire("placeholder=\"Name\"", "bob", true);
        assert!(page.html.contains("<h1>HELLO BOB: 16</h1>"), "{}", page.html);

        // Events are data, so a broken page cannot corrupt the model: it gets an error panel.
        let before = page.app.model.clone();
        use iris_rt::json::Json;
        page.send(Json::obj(vec![("msg", Json::str("{\"type\":\"Explode\"}")), ("value", Json::str(""))]));
        assert!(page.html.contains("is not a variant of Msg") && page.html.contains("<h1>HELLO BOB: 16</h1>"), "{}", page.html);
        page.send(Json::obj(vec![("msg", Json::str("{\"type\":\"AddMany\",\"n\":\"ten\"}")), ("value", Json::str(""))]));
        assert!(page.html.contains("message.n: expected an integer"), "{}", page.html);
        page.send(Json::obj(vec![("name", Json::str("add")), ("value", Json::str("")), ("arg", Json::str(""))]));
        assert!(page.html.contains("sends the string event &quot;add&quot;, but `update` takes a `Msg`"), "{}", page.html);
        assert!(page.app.model == before, "a rejected event changed the model");
    });
}

#[test]
fn app_string_events() {
    with_stack(|| {
        let mut page = Page::open("tests/app/events.iris");
        page.fire("placeholder=\"Name\"", "ada", false);
        page.fire(">Add<", "", false);
        page.fire(">+10<", "", false);
        assert!(page.html.contains("<h1>ada: 11</h1>"), "{}", page.html);
        page.fire("placeholder=\"Name\"", "bob", true);
        assert!(page.html.contains("<h1>hello bob: 11</h1>"), "{}", page.html);
        // A typed message has nowhere to go in an app that takes `Event`.
        use iris_rt::json::Json;
        page.send(Json::obj(vec![("msg", Json::str("{\"type\":\"Add\"}")), ("value", Json::str(""))]));
        assert!(page.html.contains("`update` takes an `Event`") && page.html.contains("<h1>hello bob: 11</h1>"), "{}", page.html);
    });
}

/// The todo example, used as a person would: type, press Enter, tick, filter, clear.
#[test]
fn app_todo_example() {
    with_stack(|| {
        let mut page = Page::open("examples/todo.iris");
        assert!(page.html.contains("2 items left"), "{}", page.html);
        page.fire("placeholder=\"What needs doing?\"", "Buy milk", false);
        page.fire("placeholder=\"What needs doing?\"", "Buy milk", true);
        assert!(page.html.contains("Buy milk</span>") && page.html.contains("3 items left"), "{}", page.html);
        assert!(!tag_with(&page.html, "placeholder=\"What needs doing?\"").contains("Buy milk"), "the draft was not cleared: {}", page.html);
        // Tick the new item (id 3): its checkbox carries `Toggle(3)`.
        page.fire("&quot;Toggle&quot;,&quot;id&quot;:3", "true", false);
        assert!(page.html.contains("2 items left"), "{}", page.html);
        page.fire("<select", "done", false);
        assert!(page.html.contains("Buy milk") && !page.html.contains("Ship it to web and desktop"), "{}", page.html);
        page.fire(">Clear done<", "", false);
        assert!(page.html.contains("Nothing here."), "{}", page.html);
        page.fire("<select", "all", false);
        page.fire("&quot;Remove&quot;,&quot;id&quot;:1", "", false);
        assert!(page.html.contains("1 item left") && !page.html.contains("Write the app in Iris"), "{}", page.html);
    });
}

/// The game example: its logic is tested headlessly (`iris test`), and — with a browser,
/// IRIS_TEST_BROWSER=1 — a running copy is measured from the outside by an Iris
/// automation script: the page must animate and the keyboard must steer the ship.
#[test]
fn game_example() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = iris().current_dir(root).arg("test").arg("examples/meteors.iris").output().expect("cannot run iris");
    let report = text(&out.stdout);
    assert!(out.status.success() && report.contains("6 passed, 0 failed"), "the game's own tests failed:\n{}\n{}", report, text(&out.stderr));
    if std::env::var("IRIS_TEST_BROWSER").is_err() {
        return;
    }
    let port = 20000 + (std::process::id() % 20000) as u16;
    let mut server = iris().current_dir(root).arg("app").arg("examples/meteors.iris").arg("--no-window").arg("--port").arg(port.to_string()).stderr(std::process::Stdio::null()).spawn().expect("cannot start the game");
    std::thread::sleep(std::time::Duration::from_millis(800));
    let out = iris().current_dir(root).arg("run").arg("examples/meteors_check.iris").arg("--").arg(format!("http://127.0.0.1:{}/", port)).output().expect("cannot run iris");
    let _ = server.kill();
    let _ = server.wait();
    assert!(out.status.success(), "the running game did not pass its outside check:\n{}\n{}", text(&out.stdout), text(&out.stderr));
}
