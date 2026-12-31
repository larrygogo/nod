//! nod: review the GitHub pull requests you are asked to review — on your own machine, with Claude Code.
//!
//! A desktop app: the window and tray run in this process; reviewing runs in a child process (see `worker`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
#[cfg(test)]
mod architecture;
#[cfg(test)]
mod bindings;
mod catalog;
mod config;
mod config_store;
mod daemon;
mod db;
#[cfg(windows)]
mod diagnostics;
mod doctor;
mod engine;
#[cfg(test)]
mod engine_tests;
mod feedback;
mod forge;
mod http_client;
mod i18n;
mod legacy;
mod migrate;
mod notify;
mod osnotify;
mod paths;
mod plugins;
mod record;
#[cfg(windows)]
mod recovery;
mod rename;
mod review;
#[cfg(feature = "review-bench")]
mod review_bench;
mod review_context;
mod reviewer;
mod secrets;
mod sensitive;
mod supervisor;
mod tray;
mod update;
mod util;
mod vault;
mod worker;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "review-bench")]
    if args.first().is_some_and(|a| a == "--review-bench") {
        if let Err(error) = review_bench::review_snapshot() {
            eprintln!("Benchmark failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(windows)]
    {
        if args.first().is_some_and(|arg| arg == recovery::WATCH) {
            if let Err(error) = recovery::watch(&args) {
                util::setup_logging(false, true);
                crate::warn!("desktop recovery failed: {error}");
            }
            return;
        }
        let role = match args.first().map(String::as_str) {
            Some(worker::ARG_WORKER) => "worker",
            Some(worker::ARG_DRY_RUN) => "dry-run",
            _ => "desktop",
        };
        if let Err(error) = diagnostics::install(role) {
            eprintln!("crash diagnostics unavailable: {error}");
        }
    }
    // The internal child processes are decided before anything desktop-related starts (single instance, tray…).
    if args
        .first()
        .is_some_and(|a| a == worker::ARG_WORKER || a == worker::ARG_DRY_RUN)
    {
        std::process::exit(worker::main(&args));
    }
    app::run(args.iter().any(|a| a == app::ARG_HIDDEN));
}
