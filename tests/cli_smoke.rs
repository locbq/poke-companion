use poke_core::config::AppPaths;
use poke_core::data::Pokedex;
use poke_core::db::Store;
use poke_core::game::GameEngine;
use poke_core::pty::{EmbeddedPty, PtyEvent};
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

    let dex = Pokedex::load(&paths.packs_dir, &[1]).unwrap();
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
