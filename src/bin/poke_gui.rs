#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use anyhow::Result;

fn main() -> Result<()> {
    poke_core::run_gui_app()
}
