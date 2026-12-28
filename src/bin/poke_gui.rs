#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(not(target_os = "windows"))]
use anyhow::Result;

#[cfg(any(target_os = "windows", test))]
use std::ffi::OsString;
#[cfg(any(target_os = "windows", test))]
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "windows", test))]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Resolves the Windows `poke.exe` binary and argument list for the tiny pure-`std`
/// `poke-gui.exe` launcher stub. Prefers a sibling `poke.exe` next to `cur_exe` when
/// present, falling back to `"poke.exe"` on `PATH`. Forwards any explicit CLI arguments
/// verbatim, or passes `"gui-internal"` when invoked with no arguments.
#[cfg(any(target_os = "windows", test))]
fn resolve_windows_stub_command(
    cur_exe: Option<&Path>,
    raw_args: &[OsString],
) -> (PathBuf, Vec<OsString>) {
    let program = cur_exe
        .and_then(Path::parent)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("poke.exe"))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("poke.exe"));

    let args = if raw_args.is_empty() {
        vec![OsString::from("gui-internal")]
    } else {
        raw_args.to_vec()
    };

    (program, args)
}

#[cfg(target_os = "windows")]
fn main() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let cur_exe = std::env::current_exe().ok();
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (program, args) = resolve_windows_stub_command(cur_exe.as_deref(), &raw_args);

    let status = Command::new(&program)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .and_then(|mut child| child.wait());

    match status {
        Ok(exit_status) => std::process::exit(exit_status.code().unwrap_or(1)),
        Err(_) => std::process::exit(1),
    }
}

#[cfg(not(target_os = "windows"))]
fn main() -> Result<()> {
    poke_core::run_gui_app()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn windows_stub_prefers_sibling_poke_exe_and_defaults_to_gui_internal() {
        let tmp = TempDir::new().unwrap();
        let sibling_poke = tmp.path().join("poke.exe");
        let stub_exe = tmp.path().join("poke-gui.exe");
        fs::write(&sibling_poke, b"stub").unwrap();

        let (prog, args) = resolve_windows_stub_command(Some(&stub_exe), &[]);
        assert_eq!(prog, sibling_poke);
        assert_eq!(args, vec![OsString::from("gui-internal")]);
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    }

    #[test]
    fn windows_stub_forwards_explicit_cli_args_verbatim() {
        let tmp = TempDir::new().unwrap();
        let sibling_poke = tmp.path().join("poke.exe");
        let stub_exe = tmp.path().join("poke-gui.exe");
        fs::write(&sibling_poke, b"stub").unwrap();

        let raw = vec![OsString::from("--version")];
        let (prog, args) = resolve_windows_stub_command(Some(&stub_exe), &raw);
        assert_eq!(prog, sibling_poke);
        assert_eq!(args, raw);

        let multi = vec![OsString::from("pet"), OsString::from("--hub")];
        let (prog2, args2) = resolve_windows_stub_command(Some(&stub_exe), &multi);
        assert_eq!(prog2, sibling_poke);
        assert_eq!(args2, multi);
    }

    #[test]
    fn windows_stub_falls_back_to_path_when_sibling_missing_or_cur_exe_unknown() {
        let tmp = TempDir::new().unwrap();
        let stub_exe = tmp.path().join("poke-gui.exe");

        let (prog_missing, args_missing) = resolve_windows_stub_command(Some(&stub_exe), &[]);
        assert_eq!(prog_missing, PathBuf::from("poke.exe"));
        assert_eq!(args_missing, vec![OsString::from("gui-internal")]);

        let (prog_none, args_none) = resolve_windows_stub_command(None, &[]);
        assert_eq!(prog_none, PathBuf::from("poke.exe"));
        assert_eq!(args_none, vec![OsString::from("gui-internal")]);

        let (prog_rel, _) = resolve_windows_stub_command(Some(Path::new("poke-gui.exe")), &[]);
        assert_eq!(prog_rel, PathBuf::from("poke.exe"));
    }
}
