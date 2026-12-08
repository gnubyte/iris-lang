//! The Iris runtime: compiler front end, type checker, interpreter, goal
//! engine and standard library. Zero third-party dependencies.

pub mod agent;
#[cfg(not(target_arch = "wasm32"))]
pub mod aot;
pub mod app;
pub mod ast;
pub mod browser;
pub mod builtins;
pub mod cdp;
pub mod check;
pub mod check_expr;
pub mod clock;
pub mod convert;
pub mod diag;
pub mod driver;
pub mod explain;
pub mod fmt;
pub mod goal;
pub mod interp;
pub mod ir;
pub mod json;
pub mod lexer;
pub mod llm;
pub mod mcp;
pub mod native;
pub mod net;
pub mod parser;
pub mod rtext;
pub mod types;
pub mod value;
pub mod wasm_backend;
#[cfg(target_arch = "wasm32")]
pub mod web;
