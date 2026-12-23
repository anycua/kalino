//! kalino: operate the computer by speaking (or typing).

use kalino::cli::{ended, read, Read};

fn main() {
    std::env::set_var(kalino_voice::onnx::SILENT.0, kalino_voice::onnx::SILENT.1);    // before any thread (its doc)
    one_heap();
    kalino::screen::prepare();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match read(&argv) {
        Read::Ended(e) => ended(e),
        Read::Run(cmd, ns) => kalino::cli::run(&cmd, ns),
    };
    std::process::exit(code);
}

/// glibc's allocator gives threads heaps of their own, up to eight per processor, and a run starts threads all along (a
/// look, a plan, an action each): what one heap frees is reused only by the threads that get that heap later, so in a
/// long session the heaps fill with freed pieces and the process grows (an endurance run, 300 steps of kalino
/// start: the heaps held 30 MB, 25 MB of it free). One heap for every thread grows half as fast, and most allocations
/// never take its lock: each thread keeps a cache of small pieces of its own. Elsewhere the system's allocator is left
/// as it is.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn one_heap() {
    extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    const M_ARENA_MAX: i32 = -8;        // glibc's malloc.h
    unsafe {
        mallopt(M_ARENA_MAX, 1);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn one_heap() {}
