#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod controller;
mod history;
mod language;
mod media;
mod queue;
mod settings;
mod tools;
mod updates;

// The Slint compiler generates the platform bindings used by the window.
#[allow(unsafe_code)]
mod ui {
    slint::include_modules!();
}

use ui::{AppWindow, QueueRow};

fn main() -> anyhow::Result<()> {
    controller::run()
}
