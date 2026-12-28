use poke_core::config::AppPaths;
use poke_core::data::Pokedex;
use poke_core::db::Store;
use poke_core::game::GameEngine;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn compiled_cli_hook_emit_handles_missing_valid_and_irrelevant_codex_payloads() {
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
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    let exp_initial = store.load_snapshot().unwrap().active_partner.unwrap().exp;
    let act_initial = store.load_activity(50).unwrap().len();

    let poke_bin = env!("CARGO_BIN_EXE_poke");
    let run_hook = |args: &[&str]| {
        Command::new(poke_bin)
            .args(args)
            .env("POKE_CONFIG_DIR", &cfg_dir)
            .env("POKE_DATA_DIR", &data_dir)
            .output()
            .expect("failed to execute compiled poke binary")
    };

    // 1. Valid Codex notify payload awards exactly one turn and never prints or stores prompt contents
    let secret_prompt = "TOP_SECRET_USER_PROMPT_9911";
    let secret_reply = "CONFIDENTIAL_ASSISTANT_REPLY_8822";
    let valid_payload = format!(
        r#"{{"type":"agent-turn-complete","thread-id":"t1","turn-id":"u1","input-messages":["{secret_prompt}"],"last-assistant-message":"{secret_reply}"}}"#
    );
    let out_valid = run_hook(&[
        "hook-emit",
        "--provider",
        "codex",
        "--event",
        "turn",
        &valid_payload,
    ]);
    assert!(
        out_valid.status.success(),
        "valid codex notify exited non-zero: {}",
        String::from_utf8_lossy(&out_valid.stderr)
    );
    let stdout_valid = String::from_utf8_lossy(&out_valid.stdout);
    let stderr_valid = String::from_utf8_lossy(&out_valid.stderr);
    assert!(!stdout_valid.contains(secret_prompt));
    assert!(!stderr_valid.contains(secret_prompt));
    assert!(!stdout_valid.contains(secret_reply));
    assert!(!stderr_valid.contains(secret_reply));

    let exp_after_valid = store.load_snapshot().unwrap().active_partner.unwrap().exp;
    let acts_after_valid = store.load_activity(50).unwrap();
    assert!(exp_after_valid > exp_initial, "valid Codex turn must award EXP");
    assert_eq!(acts_after_valid.len(), act_initial + 1);
    for rec in &acts_after_valid {
        assert!(!rec.summary.contains(secret_prompt));
        assert!(!rec.summary.contains(secret_reply));
    }

    // 2. Irrelevant Codex notify payload awards nothing and prints nothing
    let irrelevant_payload = r#"{"type":"approval-requested","input-messages":["SHOULD_NOT_LEAK"]}"#;
    let out_irrel = run_hook(&[
        "hook-emit",
        "--provider",
        "codex",
        "--event",
        "turn",
        irrelevant_payload,
    ]);
    assert!(out_irrel.status.success());
    assert!(out_irrel.stdout.is_empty());
    assert!(out_irrel.stderr.is_empty());
    assert_eq!(
        store.load_snapshot().unwrap().active_partner.unwrap().exp,
        exp_after_valid,
        "irrelevant Codex notify must not award EXP"
    );
    assert_eq!(store.load_activity(50).unwrap().len(), act_initial + 1);

    // 3. Malformed JSON payload for Codex awards nothing and prints nothing
    let out_malformed = run_hook(&[
        "hook-emit",
        "--provider",
        "codex",
        "--event",
        "turn",
        "{not-json-SECRET_MALFORMED}",
    ]);
    assert!(out_malformed.status.success());
    assert!(out_malformed.stdout.is_empty());
    assert!(out_malformed.stderr.is_empty());
    assert_eq!(
        store.load_snapshot().unwrap().active_partner.unwrap().exp,
        exp_after_valid
    );

    // 4. Missing payload (manual call) stays compatible and awards one turn
    let out_missing = run_hook(&["hook-emit", "--provider", "codex", "--event", "turn"]);
    assert!(out_missing.status.success());
    let exp_after_manual = store.load_snapshot().unwrap().active_partner.unwrap().exp;
    assert!(exp_after_manual > exp_after_valid);
    assert_eq!(store.load_activity(50).unwrap().len(), act_initial + 2);

    // 5. Non-Codex provider call stays compatible
    let out_claude = run_hook(&["hook-emit", "--provider", "claude", "--event", "stop"]);
    assert!(out_claude.status.success());
    assert!(store.load_snapshot().unwrap().active_partner.unwrap().exp > exp_after_manual);
    assert_eq!(store.load_activity(50).unwrap().len(), act_initial + 3);
}

#[test]
fn compiled_cli_task_pin_and_task_aware_hook_speech_preserve_db_privacy() {
    use std::io::Write;
    use std::process::Stdio;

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
    GameEngine::choose_starter(&mut store, &dex, 4, None, 99999).unwrap();

    let poke_bin = env!("CARGO_BIN_EXE_poke");
    let run_cli = |args: &[&str]| {
        Command::new(poke_bin)
            .args(args)
            .env("POKE_CONFIG_DIR", &cfg_dir)
            .env("POKE_DATA_DIR", &data_dir)
            .output()
            .expect("failed to execute compiled poke binary")
    };

    // 1. `poke task PROJ-123 fix OAuth refresh` pins task and updates `poke task` / `poke status`
    let pin_out = run_cli(&["task", "PROJ-123", "fix", "OAuth", "refresh"]);
    assert!(pin_out.status.success());
    let pin_stdout = String::from_utf8_lossy(&pin_out.stdout);
    assert!(pin_stdout.contains("PROJ-123"));

    let show_out = run_cli(&["task"]);
    assert!(show_out.status.success());
    assert!(String::from_utf8_lossy(&show_out.stdout).contains("PROJ-123"));

    let status_out = run_cli(&["status"]);
    assert!(status_out.status.success());
    assert!(String::from_utf8_lossy(&status_out.stdout).contains("PROJ-123"));

    // 2. Clear pin
    let clear_out = run_cli(&["task", "--clear"]);
    assert!(clear_out.status.success());
    assert!(poke_core::pet::load_pinned_task(&paths).is_none());

    // 3. Codex notify with ticket `PROJ-888` writes task-aware speech to ephemeral cli_mood.json
    //    while keeping `save.db` activity_log free of raw prompt contents!
    let secret_token = "sk-live-supersecret1234567890";
    let payload = format!(
        r#"{{"type":"agent-turn-complete","thread-id":"t9","turn-id":"u9","input-messages":["Fix PROJ-888 auth using {secret_token}"],"last-assistant-message":"CONFIDENTIAL_REPLY_777"}}"#
    );
    let hook_out = run_cli(&["hook-emit", "--provider", "codex", "--event", "turn", &payload]);
    assert!(hook_out.status.success());
    assert!(hook_out.stdout.is_empty());
    assert!(hook_out.stderr.is_empty());

    let mood = poke_core::pet::read_cli_mood(&paths).expect("cli_mood.json written");
    let toast = mood.toast_text.expect("toast_text present");
    assert!(toast.contains("PROJ-888"), "expected ticket PROJ-888 in speech: {toast}");
    assert!(!toast.contains(secret_token), "secret token must be redacted from speech: {toast}");
    assert!(!toast.contains("CONFIDENTIAL_REPLY_777"));

    for rec in store.load_activity(20).unwrap() {
        assert!(!rec.summary.contains(secret_token));
        assert!(!rec.summary.contains("CONFIDENTIAL_REPLY_777"));
    }

    // 4. Claude PostToolUse stdin JSON populates file-aware speech bubble
    let mut child = Command::new(poke_bin)
        .args(["hook-emit", "--provider", "claude", "--event", "tool"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn poke hook-emit");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"c1","tool_name":"Edit","tool_input":{"file_path":"/tmp/auth.rs"}}"#)
        .unwrap();
    let claude_out = child.wait_with_output().unwrap();
    assert!(claude_out.status.success());
    let mood2 = poke_core::pet::read_cli_mood(&paths).expect("cli_mood.json updated");
    let toast2 = mood2.toast_text.expect("claude tool toast");
    assert!(toast2.contains("auth.rs"), "expected auth.rs in speech: {toast2}");
}

#[test]
fn compiled_cli_session_start_json_ack_and_startup_integrations_status() {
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
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    let exp_before = store.load_snapshot().unwrap().active_partner.unwrap().exp;
    let acts_before = store.load_activity(50).unwrap().len();

    let poke_bin = env!("CARGO_BIN_EXE_poke");

    // 1. Antigravity SessionStart hook emits valid `{}` JSON and awards zero EXP / DB writes
    let agy_start = Command::new(poke_bin)
        .args([
            "hook-emit",
            "--provider",
            "agy",
            "--event",
            "session-start",
            "--auto-launch",
            "--json-ack",
        ])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .env("POKE_DISABLE_AUTO_LAUNCH", "1")
        .output()
        .expect("run agy session-start hook");
    assert!(
        agy_start.status.success(),
        "agy session-start failed: {}",
        String::from_utf8_lossy(&agy_start.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&agy_start.stdout).trim(), "{}");
    assert!(agy_start.stderr.is_empty());
    assert_eq!(
        store.load_snapshot().unwrap().active_partner.unwrap().exp,
        exp_before
    );
    assert_eq!(store.load_activity(50).unwrap().len(), acts_before);

    // 2. Claude SessionStart with auto_launch_on_ai_session = false succeeds cleanly with no stdout
    std::fs::write(
        &paths.config_file,
        "[connections]\nauto_launch_on_ai_session = false\n",
    )
    .unwrap();
    let claude_start = Command::new(poke_bin)
        .args([
            "hook-emit",
            "--provider",
            "claude",
            "--event",
            "session-start",
            "--auto-launch",
        ])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("run claude session-start hook");
    assert!(claude_start.status.success());
    assert!(claude_start.stdout.is_empty());
    assert!(claude_start.stderr.is_empty());

    // 3. `poke startup status` and `poke integrations status` run cleanly
    let startup_out = Command::new(poke_bin)
        .args(["startup", "status"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("run poke startup status");
    assert!(startup_out.status.success());
    assert!(
        String::from_utf8_lossy(&startup_out.stdout).contains("Launch at startup"),
        "unexpected startup status output: {}",
        String::from_utf8_lossy(&startup_out.stdout)
    );

    let int_out = Command::new(poke_bin)
        .args(["integrations", "status"])
        .env("POKE_CONFIG_DIR", &cfg_dir)
        .env("POKE_DATA_DIR", &data_dir)
        .output()
        .expect("run poke integrations status");
    assert!(int_out.status.success());
    let int_stdout = String::from_utf8_lossy(&int_out.stdout);
    assert!(int_stdout.contains("agy"));
    assert!(int_stdout.contains("claude"));
    assert!(int_stdout.contains("codex"));
    assert!(int_stdout.contains("gemini"));
}
