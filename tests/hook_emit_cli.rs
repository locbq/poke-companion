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
