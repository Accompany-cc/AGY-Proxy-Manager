#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod auth;
#[cfg_attr(not(windows), allow(dead_code))]
mod config;
#[cfg(windows)]
mod desktop;
#[cfg_attr(not(windows), allow(dead_code))]
mod identity;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod launcher;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod lifecycle;
#[cfg_attr(not(windows), allow(dead_code))]
mod proxy;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod session;
#[cfg(windows)]
mod ssh;
#[cfg_attr(not(windows), allow(dead_code))]
mod status;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod worker;

#[cfg(windows)]
fn main() {
    // Authorization and byte forwarding must never wait on WebView2 or a GUI mutex.
    if let Some(pipe) = std::env::var_os("AGY_PROXY_SESSION_PIPE").filter(|s| !s.is_empty()) {
        std::process::exit(ssh::run(pipe));
    }
    if std::env::args_os().len() > 1 {
        std::process::exit(255);
    }
    desktop::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only. Use cargo test for the portable core logic.");
}
