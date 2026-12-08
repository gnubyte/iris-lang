//! `iris` command-line tool.


use iris_rt::driver::Project;
use iris_rt::goal::{FrozenMode, GoalEnv};
use iris_rt::{check, driver, explain, interp, net};

const HELP: &str = "iris — a programming language centered around LLMs

USAGE
  iris run <file.iris> [options] [-- program args]   run a program (solves missing goals first); with rustc present,
                                                     a program worth compiling runs as machine code from its second run
  iris check <file.iris> [--json] [--effects]        type-check; every error comes with an exact fix
  iris fix <file.iris> [--dry-run]                   apply all mechanical fixes, repeat until clean
  iris test <file.iris> [--json]                     run `test` blocks and verify code goals
  iris solve <file.iris> [--resolve]                 have a model write every unsolved code goal
  iris build <file.iris> [-o out.exe]                standalone executable with frozen artifacts embedded
  iris build <file.iris> --aot [-o out.exe]          the same, with every function compiled to machine code (needs rustc)
        --rust-target <triple>                       ... for another platform, e.g. x86_64-unknown-linux-musl
  iris build <file.iris> --target web [-o app.html]  one self-contained HTML file (runtime as WebAssembly)
  iris build <file.iris> --target wasm [-o m.wasm]   numeric functions compiled ahead of time to a WebAssembly module
  iris app <file.iris> [--port N] [--no-window]      run an init/update/view app in a desktop window
  iris primer                                        the one-page language card for LLM system prompts
  iris api [query]                                   the built-in API (source of truth, greppable)
  iris explain <CODE>                                explain a diagnostic code, e.g. E0401
  iris corpus <file.iris> [-o out.jsonl]             export verified solves as fine-tuning data
  iris serve <dir> [--port 8000]                     static file server for local development
  iris mcp                                           Model Context Protocol server (stdio): the toolchain as agent tools

GOAL OPTIONS (run, test, solve, build)
  --frozen          never call a model: replay frozen artifacts only (CI / production)
  --resolve         ignore frozen artifacts and solve again
  --provider <p>    anthropic | openai:<url> | ollama | cmd:<command> | script:<file> | file:<dir>
  --model <name>    e.g. claude-opus-5-5, ollama/qwen3:27b

ENVIRONMENT
  ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENAI_BASE_URL, IRIS_PROVIDER, IRIS_MODEL,
  IRIS_QUIET=1 (no progress lines), IRIS_HEADFUL=1 (show the browser), IRIS_LIVE=1 (built executables may call models),
  IRIS_TIMEOUT=<seconds> (longer limit per model reply, for slow local models),
  IRIS_AOT=off (never use compiled builds for `iris run`) | verbose (say when one is used)
";

struct Opts {
    file: Option<String>,
    json: bool,
    effects: bool,
    dry_run: bool,
    mode: FrozenMode,
    provider: Option<String>,
    model: Option<String>,
    output: Option<String>,
    port: u16,
    port_given: bool,
    no_window: bool,
    target: String,
    /// `build --aot`: compile the program's functions to machine code (needs `rustc`).
    aot: bool,
    /// `build --aot --rust-target <triple>`: cross-compile.
    rust_target: Option<String>,
    rest: Vec<String>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { file: None, json: false, effects: false, dry_run: false, mode: FrozenMode::Auto, provider: None, model: None, output: None, port: 8000, port_given: false, no_window: false, target: "native".to_string(), aot: false, rust_target: None, rest: Vec::new() };
    let mut i = 0;
    let mut passthrough = false;
    while i < args.len() {
        let a = &args[i];
        let mut value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("{} needs a value", name))
        };
        if passthrough {
            o.rest.push(a.clone());
        } else {
            match a.as_str() {
                "--" => passthrough = true,
                "--json" => o.json = true,
                "--effects" => o.effects = true,
                "--dry-run" => o.dry_run = true,
                "--frozen" => o.mode = FrozenMode::Frozen,
                "--resolve" => o.mode = FrozenMode::Resolve,
                "--provider" => o.provider = Some(value("--provider")?),
                "--model" => o.model = Some(value("--model")?),
                "-o" | "--output" => o.output = Some(value("-o")?),
                "--port" => {
                    o.port = value("--port")?.parse().map_err(|_| "--port needs a number".to_string())?;
                    o.port_given = true;
                }
                "--no-window" => o.no_window = true,
                "--target" => o.target = value("--target")?,
                "--aot" => o.aot = true,
                "--rust-target" => o.rust_target = Some(value("--rust-target")?),
                _ if o.file.is_none() && !a.starts_with("--") => o.file = Some(a.clone()),
                _ => o.rest.push(a.clone()),
            }
        }
        i += 1;
    }
    Ok(o)
}

fn need_file(o: &Opts, cmd: &str) -> Result<Project, i32> {
    match &o.file {
        Some(f) => {
            if !std::path::Path::new(f).exists() {
                eprintln!("error: cannot find `{}`", f);
                return Err(66);
            }
            Ok(Project::from_entry(f))
        }
        None => {
            eprintln!("usage: iris {} <file.iris>", cmd);
            Err(64)
        }
    }
}

fn cmd_api(query: Option<&str>) -> i32 {
    match query {
        None => print!("{}", check::PRELUDE),
        Some(q) => {
            let ql = q.to_lowercase();
            let mut section = String::new();
            let mut printed_section = String::new();
            let mut hits = 0;
            for line in check::PRELUDE.lines() {
                let t = line.trim_start();
                if t.starts_with("class ") || t.starts_with("extern class ") {
                    section = line.to_string();
                } else if !line.starts_with(' ') && !line.starts_with('#') && !line.is_empty() {
                    section.clear();
                }
                if line.to_lowercase().contains(&ql) && !t.starts_with('#') {
                    if !section.is_empty() && section != printed_section && section != line {
                        println!("{}", section);
                        printed_section = section.clone();
                    }
                    println!("{}", line);
                    hits += 1;
                }
            }
            if hits == 0 {
                println!("nothing in the built-in API matches `{}`; run `iris api` for the full list", q);
                return 1;
            }
        }
    }
    0
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "txt" | "md" | "iris" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cmd_serve(dir: &str, port: u16) -> i32 {
    let server = match net::HttpServer::bind(&format!("127.0.0.1:{}", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    println!("serving {} at http://127.0.0.1:{}/ (Ctrl+C to stop)", dir, server.port());
    loop {
        let Some(req) = server.next_request(None) else { continue };
        let mut rel = net::url_decode(&req.path.replace('+', "%2B"));
        if rel.ends_with('/') {
            rel.push_str("index.html");
        }
        let safe = !rel.split('/').any(|part| part == "..");
        let path = format!("{}{}", dir.trim_end_matches('/'), rel);
        let (status, ctype, body) = match (safe, std::fs::read(&path)) {
            (true, Ok(bytes)) => (200, content_type(&path), bytes),
            _ => (404, "text/plain; charset=utf-8", b"not found".to_vec()),
        };
        println!("{} {} -> {}", req.method, req.path, status);
        let _ = server.respond(req.id, status, &[("content-type".to_string(), ctype.to_string()), ("cache-control".to_string(), "no-store".to_string())], &body);
    }
}

fn real_main(args: Vec<String>) -> i32 {
    // A built program: this executable carries its own source and frozen artifacts.
    if let Some(project) = driver::embedded_project() {
        return driver::run_embedded(project, args[1..].to_vec());
    }
    let mut cmd = args.get(1).cloned().unwrap_or_else(|| "help".to_string());
    let mut rest: Vec<String> = args.iter().skip(2).cloned().collect();
    if cmd.ends_with(".iris") {
        rest.insert(0, cmd);
        cmd = "run".to_string();
    }
    let o = match parse_opts(&rest) {
        Ok(o) => o,
        Err(m) => {
            eprintln!("error: {}", m);
            return 64;
        }
    };
    let env_for = |project: Project, o: &Opts| GoalEnv::new(project, o.mode, o.provider.clone(), o.model.clone());
    match cmd.as_str() {
        "run" => match need_file(&o, "run") {
            Ok(p) => driver::cmd_run(env_for(p, &o), o.rest.clone()),
            Err(c) => c,
        },
        "check" => match need_file(&o, "check") {
            Ok(p) => driver::cmd_check(&p, o.json, o.effects),
            Err(c) => c,
        },
        "fix" => match need_file(&o, "fix") {
            Ok(p) => driver::cmd_fix(&p, o.dry_run),
            Err(c) => c,
        },
        "test" => match need_file(&o, "test") {
            Ok(p) => driver::cmd_test(env_for(p, &o), o.json),
            Err(c) => c,
        },
        "solve" => match need_file(&o, "solve") {
            Ok(p) => driver::cmd_solve(env_for(p, &o), o.json),
            Err(c) => c,
        },
        "build" => match need_file(&o, "build") {
            Ok(p) => match o.target.as_str() {
                "web" | "html" => {
                    let output = o.output.clone().unwrap_or(format!("{}.html", check::module_name_of(&p.entry)));
                    driver::cmd_build_web(env_for(p, &o), &output)
                }
                "wasm" => {
                    let output = o.output.clone().unwrap_or(format!("{}.wasm", check::module_name_of(&p.entry)));
                    driver::cmd_build_wasm(&p, &output)
                }
                "native" => {
                    // `.exe` follows the machine the program is built for, not the one building it.
                    let for_windows = match &o.rust_target {
                        Some(t) if o.aot => t.contains("windows"),
                        _ => cfg!(windows),
                    };
                    let default_out = format!("{}{}", check::module_name_of(&p.entry), if for_windows { ".exe" } else { "" });
                    let output = o.output.clone().unwrap_or(default_out);
                    if o.rust_target.is_some() && !o.aot {
                        eprintln!("error: `--rust-target` cross-compiles an ahead-of-time build; add `--aot`");
                        return 64;
                    }
                    if o.aot {
                        driver::cmd_build_aot(env_for(p, &o), &output, o.rust_target.as_deref())
                    } else {
                        driver::cmd_build(env_for(p, &o), &output)
                    }
                }
                other => {
                    eprintln!("error: unknown build target `{}` (use `native`, `web` or `wasm`)", other);
                    64
                }
            },
            Err(c) => c,
        },
        "app" => match need_file(&o, "app") {
            Ok(p) => driver::cmd_app(env_for(p, &o), if o.port_given { o.port } else { 0 }, !o.no_window),
            Err(c) => c,
        },
        "corpus" => match need_file(&o, "corpus") {
            Ok(p) => driver::cmd_corpus(&p, o.output.as_deref()),
            Err(c) => c,
        },
        // Internal: started in the background by `iris run` (see `driver::cmd_run`).
        "__warm" => match (rest.first(), rest.get(1)) {
            (Some(entry), Some(dir)) => driver::cmd_warm(entry, dir),
            _ => 64,
        },
        "mcp" => iris_rt::mcp::serve(),
        "primer" => {
            print!("{}", driver::PRIMER);
            0
        }
        "api" => cmd_api(o.file.as_deref()),
        "explain" => match &o.file {
            Some(code) => explain::explain(code),
            None => {
                explain::list();
                0
            }
        },
        "serve" => cmd_serve(o.file.as_deref().unwrap_or("."), o.port),
        "version" | "--version" | "-V" => {
            println!("iris {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "help" | "--help" | "-h" => {
            print!("{}", HELP);
            0
        }
        other => {
            eprintln!("error: unknown command `{}`\n", other);
            eprint!("{}", HELP);
            64
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // The interpreter recurses on the native stack; give it room.
    let handle = std::thread::Builder::new().stack_size(interp::MAIN_STACK).spawn(move || real_main(args)).expect("cannot start the main thread");
    let code = handle.join().unwrap_or(70);
    std::process::exit(code);
}
