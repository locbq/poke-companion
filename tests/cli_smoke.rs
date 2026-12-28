use poke_core::config::{AppConfig, AppPaths};
use poke_core::data::Pokedex;
use poke_core::db::Store;
use poke_core::game::GameEngine;
use poke_core::pty::{EmbeddedPty, PtyEvent};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn cli_smoke_status_init_and_wrapped_pty_work_in_all_feature_modes() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let data_dir = tmp.path().join("data");
    let paths = AppPaths {
        config_dir: cfg_dir.clone(),
        config_file: cfg_dir.join("config.toml"),
        data_dir: data_dir.clone(),
        db_file: data_dir.join("save.db"),
        packs_dir: data_dir.join("packs"),
        runtime_dir: data_dir.join("runtime"),
    };
    paths.ensure_dirs().unwrap();

    let dex = Pokedex::load(&[1]).unwrap();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 4, Some("Blaze".into()), 99999).unwrap();

    let poke_bin = env!("CARGO_BIN_EXE_poke");

    // 1. `poke init bash` works without touching DB or GUI
    let init_out = Command::new(poke_bin)
        .args(["init", "bash"])
        .output()
        .expect("failed to run poke init bash");
    assert!(init_out.status.success());
    let init_stdout = String::from_utf8_lossy(&init_out.stdout);
    assert!(init_stdout.contains("POKE_WRAPPED"));

    // 2. `poke status` renders active partner and coins cleanly
    let status_out = Command::new(poke_bin)
        .arg("status")
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to run poke status");
    assert!(
        status_out.status.success(),
        "poke status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_stdout.contains("Blaze"));
    assert!(status_stdout.contains("Charmander"));

    // 3. Wrapped PTY execution works cleanly in CLI-only & desktop builds
    #[cfg(target_os = "windows")]
    let (shell_bin, shell_args) = (
        "cmd.exe",
        vec!["/C".to_string(), "echo CLI_SMOKE_OK".to_string()],
    );
    #[cfg(not(target_os = "windows"))]
    let (shell_bin, shell_args) = (
        "/bin/sh",
        vec!["-c".to_string(), "echo CLI_SMOKE_OK".to_string()],
    );
    let pty = EmbeddedPty::spawn(shell_bin, &shell_args, tmp.path(), "smoke", 24, 80).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    let mut exited = None;
    while Instant::now() < deadline {
        match pty.rx.recv_timeout(Duration::from_millis(50)) {
            Ok(PtyEvent::Output(b)) => output.extend_from_slice(&b),
            Ok(PtyEvent::Exited(code)) => {
                exited = Some(code);
                break;
            }
            Ok(PtyEvent::Error(err)) => panic!("unexpected PTY error: {err}"),
            Err(_) => {}
        }
    }
    assert_eq!(exited, Some(0));
    assert!(String::from_utf8_lossy(&output).contains("CLI_SMOKE_OK"));
}

#[cfg(not(feature = "desktop"))]
#[test]
fn cli_only_build_rejects_gui_internal_and_missing_sibling_without_recursion() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let data_dir = tmp.path().join("data");
    let poke_bin = env!("CARGO_BIN_EXE_poke");

    // `poke gui-internal` exits immediately with an error instead of recursing
    let gui_int = Command::new(poke_bin)
        .arg("gui-internal")
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to execute poke gui-internal");
    assert!(
        !gui_int.status.success(),
        "cli-only gui-internal must fail cleanly"
    );
    let err_txt = String::from_utf8_lossy(&gui_int.stderr);
    assert!(
        err_txt.contains("desktop"),
        "expected diagnostic mentioning desktop feature, got: {err_txt}"
    );

    // Copy CLI-only binary into an isolated directory with no `poke-gui` sibling,
    // and also test with a symlink `poke-gui -> poke` to verify recursion guard.
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let isolated_poke = bin_dir.join(if cfg!(target_os = "windows") {
        "poke.exe"
    } else {
        "poke"
    });
    std::fs::copy(poke_bin, &isolated_poke).unwrap();

    let pet_missing = Command::new(&isolated_poke)
        .arg("pet")
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to execute isolated poke pet");
    assert!(
        !pet_missing.status.success(),
        "cli-only `poke pet` without sibling must fail cleanly"
    );
    let pet_err = String::from_utf8_lossy(&pet_missing.stderr);
    assert!(
        pet_err.contains("poke-gui") || pet_err.contains("desktop"),
        "expected missing-sibling diagnostic, got: {pet_err}"
    );

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("poke", bin_dir.join("poke-gui")).unwrap();
        let pet_self_alias = Command::new(&isolated_poke)
            .arg("pet")
            .env("POKE_CONFIG_DIR", &cfg_dir)
            .env("POKE_DATA_DIR", &data_dir)
            .output()
            .expect("failed to execute isolated poke pet with self-alias");
        assert!(
            !pet_self_alias.status.success(),
            "self-referencing poke-gui -> poke symlink must not recurse in CLI-only build"
        );
    }
}

fn spawn_poke_in_pty(
    poke_bin: &str,
    args: &[&str],
    cfg_dir: &Path,
    data_dir: &Path,
    cwd: &Path,
    quit_key: Option<&[u8]>,
) -> (Option<i32>, String) {
    #[cfg(unix)]
    let (shell_bin, shell_args) = {
        let mut a = vec![
            "-c".to_string(),
            r#"POKE_CONFIG_DIR="$1" POKE_DATA_DIR="$2"; export POKE_CONFIG_DIR POKE_DATA_DIR; shift 2; exec "$@""#.to_string(),
            "--".to_string(),
            cfg_dir.display().to_string(),
            data_dir.display().to_string(),
            poke_bin.to_string(),
        ];
        a.extend(args.iter().map(|s| (*s).to_string()));
        ("/bin/sh", a)
    };
    #[cfg(windows)]
    let (shell_bin, shell_args) = {
        let wrapper = cwd.join(format!("run_poke_{}.cmd", std::process::id()));
        let mut quoted_args = String::new();
        for arg in args {
            quoted_args.push(' ');
            quoted_args.push('"');
            quoted_args.push_str(arg);
            quoted_args.push('"');
        }
        let body = format!(
            "@echo off\r\nset \"POKE_CONFIG_DIR={}\"\r\nset \"POKE_DATA_DIR={}\"\r\n\"{poke_bin}\"{quoted_args}\r\nexit /b %ERRORLEVEL%\r\n",
            cfg_dir.display(),
            data_dir.display(),
        );
        std::fs::write(&wrapper, body).unwrap();
        ("cmd.exe", vec!["/C".to_string(), wrapper.display().to_string()])
    };

    let mut pty = EmbeddedPty::spawn(shell_bin, &shell_args, cwd, "smoke", 24, 80).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut output = Vec::new();
    let mut exited = None;
    let mut last_quit_send: Option<Instant> = None;

    while Instant::now() < deadline {
        match pty.rx.recv_timeout(Duration::from_millis(40)) {
            Ok(PtyEvent::Output(b)) => output.extend_from_slice(&b),
            Ok(PtyEvent::Exited(code)) => {
                exited = Some(code);
                break;
            }
            Ok(PtyEvent::Error(err)) => panic!("unexpected PTY error: {err}"),
            Err(_) => {}
        }
        if let Some(key) = quit_key
            && output.len() >= 16
            && last_quit_send.is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            let _ = pty.write_bytes(key);
            last_quit_send = Some(Instant::now());
        }
    }
    (exited, String::from_utf8_lossy(&output).into_owned())
}

#[test]
fn wave1_cli_h38_help_passthrough_and_m34_flags_and_json_ack() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let data_dir = tmp.path().join("data");
    let paths = AppPaths {
        config_dir: cfg_dir.clone(),
        config_file: cfg_dir.join("config.toml"),
        data_dir: data_dir.clone(),
        db_file: data_dir.join("save.db"),
        packs_dir: data_dir.join("packs"),
        runtime_dir: data_dir.join("runtime"),
    };
    paths.ensure_dirs().unwrap();

    let poke_bin = env!("CARGO_BIN_EXE_poke");

    // 1. H38: Top-level `poke --help` displays poke's own help
    let help_out = Command::new(poke_bin)
        .arg("--help")
        .output()
        .expect("failed to run poke --help");
    assert!(help_out.status.success());
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_stdout.contains("Usage: poke") && help_stdout.contains("claude"),
        "expected top-level poke help, got: {help_stdout}"
    );

    // 2. M34: `poke pet --stop --hub` exits non-zero with a conflict error
    let conflict_out = Command::new(poke_bin)
        .args(["pet", "--stop", "--hub"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to run poke pet --stop --hub");
    assert!(
        !conflict_out.status.success(),
        "`poke pet --stop --hub` must fail due to conflicting flags"
    );
    let conflict_err = String::from_utf8_lossy(&conflict_out.stderr);
    assert!(
        conflict_err.contains("--stop") && conflict_err.contains("--hub"),
        "expected flag conflict message, got: {conflict_err}"
    );

    // 3. M34: `poke hook-emit --provider agy --event turn --json-ack` prints `{}` and exits 0
    // even when POKE_DATA_DIR points to an unopenable regular file
    let bad_data_file = tmp.path().join("unopenable_data_file");
    std::fs::write(&bad_data_file, b"not a directory").unwrap();
    let ack_out = Command::new(poke_bin)
        .args(["hook-emit", "--provider", "agy", "--event", "turn", "--json-ack"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &bad_data_file)
        .output()
        .expect("failed to run poke hook-emit --json-ack");
    assert!(
        ack_out.status.success(),
        "hook-emit --json-ack must exit 0 even when POKE_DATA_DIR is unopenable; stderr: {}",
        String::from_utf8_lossy(&ack_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ack_out.stdout).trim(), "{}");

    // Seed starter and split-TUI config (`use_floating_pet = false`) so wrapped sessions never spawn GUI
    let dex = Pokedex::load(&[1]).unwrap();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    drop(store);

    // 4. M34: `poke task -v fix` accepts leading-hyphen values and persists the pinned task
    let task_pin = Command::new(poke_bin)
        .args(["task", "-v", "fix"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to run poke task -v fix");
    assert!(
        task_pin.status.success(),
        "`poke task -v fix` failed: {}",
        String::from_utf8_lossy(&task_pin.stderr)
    );
    let pinned = poke_core::pet::load_pinned_task(&paths)
        .expect("`poke task -v fix` should persist pinned_task.json");
    assert_eq!(pinned.raw, "-v fix");
    let task_show = Command::new(poke_bin)
        .arg("task")
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("failed to run poke task");
    assert!(task_show.status.success());
    let task_stdout = String::from_utf8_lossy(&task_show.stdout);
    assert!(
        task_stdout.contains("Pinned task:") && task_stdout.contains("fix"),
        "expected pinned task display, got: {task_stdout}"
    );

    // Create a stub executable that records all argv passed to it into a file and exits 0
    let stub_args_claude = tmp.path().join("claude_args.txt");
    let stub_args_run = tmp.path().join("run_args.txt");
    #[cfg(unix)]
    let (claude_stub, run_stub) = {
        use std::os::unix::fs::PermissionsExt;
        let make_stub = |name: &str, out_file: &Path| {
            let p = tmp.path().join(name);
            let body = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho STUB_RAN\nexit 0\n",
                out_file.display()
            );
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        (
            make_stub("stub_claude.sh", &stub_args_claude),
            make_stub("stub_run.sh", &stub_args_run),
        )
    };
    #[cfg(windows)]
    let (claude_stub, run_stub) = {
        let make_stub = |name: &str, out_file: &Path| {
            let p = tmp.path().join(name);
            let body = format!(
                "@echo off\r\necho %* > \"{}\"\r\necho STUB_RAN\r\nexit /b 0\r\n",
                out_file.display()
            );
            std::fs::write(&p, body).unwrap();
            p
        };
        (
            make_stub("stub_claude.cmd", &stub_args_claude),
            make_stub("stub_run.cmd", &stub_args_run),
        )
    };

    let claude_stub_str = claude_stub.display().to_string();
    let run_stub_str = run_stub.display().to_string();

    let mut cfg = AppConfig::default();
    cfg.hud.use_floating_pet = false;
    #[cfg(unix)]
    cfg.cli_bins.insert("claude".to_string(), claude_stub_str);
    #[cfg(windows)]
    cfg.cli_bins
        .insert("claude".to_string(), "cmd.exe".to_string());
    cfg.save(&paths).unwrap();

    // 5. H38: `poke claude --help --cli --tui` passes flags verbatim to wrapped stub
    // On Windows, `portable-pty` invokes `CreateProcessW` directly, so `.cmd` stubs run via `cmd.exe /D /C call`.
    #[cfg(unix)]
    let claude_argv = ["claude", "--help", "--cli", "--tui"];
    #[cfg(windows)]
    let claude_argv = [
        "claude",
        "/D",
        "/C",
        "call",
        claude_stub_str.as_str(),
        "--help",
        "--cli",
        "--tui",
    ];
    let (claude_code, claude_pty_out) = spawn_poke_in_pty(
        poke_bin,
        &claude_argv,
        &cfg_dir,
        &data_dir,
        tmp.path(),
        None,
    );
    assert_eq!(
        claude_code,
        Some(0),
        "poke claude --help exited unexpectedly: {claude_pty_out}"
    );
    let recorded_claude = std::fs::read_to_string(&stub_args_claude)
        .expect("claude stub should have been executed (clap must not hijack --help)");
    assert!(
        recorded_claude.contains("--help")
            && recorded_claude.contains("--cli")
            && recorded_claude.contains("--tui"),
        "expected wrapped claude stub to receive --help/--cli/--tui, got: {recorded_claude:?}"
    );

    // 6. H38: `poke run -- <stub> --help --cli --tui` passes flags verbatim to wrapped command
    #[cfg(unix)]
    let run_argv = ["run", "--", run_stub_str.as_str(), "--help", "--cli", "--tui"];
    #[cfg(windows)]
    let run_argv = [
        "run",
        "--",
        "cmd.exe",
        "/D",
        "/C",
        "call",
        run_stub_str.as_str(),
        "--help",
        "--cli",
        "--tui",
    ];
    let (run_code, run_pty_out) = spawn_poke_in_pty(
        poke_bin,
        &run_argv,
        &cfg_dir,
        &data_dir,
        tmp.path(),
        None,
    );
    assert_eq!(
        run_code,
        Some(0),
        "poke run -- <stub> --help exited unexpectedly: {run_pty_out}"
    );
    let recorded_run = std::fs::read_to_string(&stub_args_run)
        .expect("run stub should have been executed (clap must not hijack --help)");
    assert!(
        recorded_run.contains("--help")
            && recorded_run.contains("--cli")
            && recorded_run.contains("--tui"),
        "expected wrapped run stub to receive --help/--cli/--tui, got: {recorded_run:?}"
    );

    // 7. M34: Bare `poke --tui` opens the terminal launcher (not desktop GUI) and exits on 'q'
    let (tui_code, tui_out) = spawn_poke_in_pty(
        poke_bin,
        &["--tui"],
        &cfg_dir,
        &data_dir,
        tmp.path(),
        Some(b"q"),
    );
    assert_eq!(
        tui_code,
        Some(0),
        "`poke --tui` should enter TUI launcher and exit 0 on 'q'; output: {tui_out}"
    );
}
