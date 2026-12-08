//! Time sources. `wasm32-unknown-unknown` has no clock of its own, so there
//! the host page supplies one.

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn iris_host_now() -> f64;
}

/// Seconds since the Unix epoch.
#[cfg(not(target_arch = "wasm32"))]
pub fn unix_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(target_arch = "wasm32")]
pub fn unix_secs() -> f64 {
    // SAFETY: a plain imported function with no arguments, provided by the page.
    unsafe { iris_host_now() / 1000.0 }
}
