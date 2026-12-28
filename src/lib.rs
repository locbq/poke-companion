pub mod audio;
pub mod cli;
pub mod config;
pub mod data;
pub mod db;
pub mod game;
#[cfg(feature = "desktop")]
pub mod gui;
pub mod pet;
pub mod pty;
pub mod signals;
#[cfg(feature = "desktop")]
pub mod sprites;
pub mod startup;
pub mod ui;
#[cfg(test)]
mod tests;

#[cfg(feature = "desktop")]
use anyhow::Result;

#[cfg(feature = "desktop")]
pub fn run_gui_app() -> Result<()> {
    gui::run_native_gui()
}
