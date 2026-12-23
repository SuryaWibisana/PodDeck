#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]
mod proto;
mod tracker;
mod update;
#[cfg(windows)] mod app;
#[cfg(windows)] mod draw;
#[cfg(windows)] mod system;
#[cfg(windows)] mod ui;

#[cfg(windows)]
fn main() -> windows::core::Result<()> { app::main() }
#[cfg(not(windows))]
fn main() { eprintln!("PodDeck runs on Windows only."); }
