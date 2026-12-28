use crate::pet;
use anyhow::{Context, Result, anyhow, bail};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MACOS_LAUNCH_AGENT_LABEL: &str = "com.pokecli.companion";
pub const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub const WINDOWS_RUN_VALUE_NAME: &str = "PokeCompanion";
pub const LINUX_AUTOSTART_FILENAME: &str = "poke-companion.desktop";

static TMP_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTarget {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl StartupTarget {
    pub fn display_command(&self) -> String {
        let mut parts = vec![self.program.display().to_string()];
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupStatus {
    pub enabled: bool,
    pub supported: bool,
    pub mechanism: &'static str,
    pub location: String,
    pub command: Option<String>,
}

/// Resolves the GUI executable + arguments to register for OS login startup.
pub fn resolve_startup_target() -> Result<StartupTarget> {
    let cur_exe =
        std::env::current_exe().context("Unable to determine current executable path")?;
    #[cfg(target_os = "macos")]
    let cur_exe = fs::canonicalize(&cur_exe).unwrap_or(cur_exe);
    let distinct_sibling = pet::find_distinct_gui_sibling();
    #[cfg(target_os = "macos")]
    let distinct_sibling = distinct_sibling.map(|p| fs::canonicalize(&p).unwrap_or(p));
    resolve_startup_target_from(
        &cur_exe,
        distinct_sibling.as_deref(),
        pet::is_floating_supported(),
    )
}

/// Pure testable resolver for OS startup target selection.
pub fn resolve_startup_target_from(
    current_exe: &Path,
    distinct_gui_sibling: Option<&Path>,
    floating_supported: bool,
) -> Result<StartupTarget> {
    if !floating_supported {
        bail!(
            "Launch at startup requires a desktop GUI build (or a sibling `poke-gui` executable)."
        );
    }

    // Prefer a distinct `poke-gui` binary when installed alongside `poke` (e.g., cargo install or Windows zip).
    if let Some(gui_bin) = distinct_gui_sibling {
        return Ok(StartupTarget {
            program: gui_bin.to_path_buf(),
            args: Vec::new(),
        });
    }

    // If invoked directly from `poke-gui` (e.g. from the GUI Settings tab), register it directly.
    let is_gui_bin = current_exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("poke-gui"));
    if is_gui_bin {
        return Ok(StartupTarget {
            program: current_exe.to_path_buf(),
            args: Vec::new(),
        });
    }

    // Unified single-binary desktop build (e.g., PokeCompanion.app/Contents/MacOS/poke):
    // invoke `gui-internal` directly so login startup launches the floating pet cleanly.
    Ok(StartupTarget {
        program: current_exe.to_path_buf(),
        args: vec!["gui-internal".to_string()],
    })
}

pub fn macos_launch_agent_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist"))
}

pub fn linux_autostart_path_with_xdg(home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    let config_base = xdg_config_home
        .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    config_base.join("autostart").join(LINUX_AUTOSTART_FILENAME)
}

pub fn linux_autostart_path(home: &Path) -> PathBuf {
    linux_autostart_path_with_xdg(home, None)
}

fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn render_macos_launch_agent_plist(target: &StartupTarget) -> String {
    let mut args_xml = String::new();
    let prog = xml_escape(&target.program.to_string_lossy());
    args_xml.push_str(&format!("        <string>{prog}</string>\n"));
    for arg in &target.args {
        let escaped = xml_escape(arg);
        args_xml.push_str(&format!("        <string>{escaped}</string>\n"));
    }

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

pub fn parse_macos_plist_command(plist: &str) -> Option<String> {
    let idx = plist.find("<key>ProgramArguments</key>")?;
    let after = &plist[idx..];
    let arr_start = after.find("<array>")? + "<array>".len();
    let arr_end = after[arr_start..].find("</array>")?;
    let mut section = &after[arr_start..arr_start + arr_end];

    let mut parts = Vec::new();
    while let Some(s) = section.find("<string>") {
        let rest = &section[s + "<string>".len()..];
        let Some(e) = rest.find("</string>") else {
            break;
        };
        let raw = &rest[..e];
        let unescaped = raw
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&gt;", ">")
            .replace("&lt;", "<")
            .replace("&amp;", "&");
        parts.push(unescaped);
        section = &rest[e + "</string>".len()..];
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

pub fn format_windows_run_command(target: &StartupTarget) -> String {
    let mut out = format!("\"{}\"", target.program.to_string_lossy().replace('"', "\\\""));
    for arg in &target.args {
        out.push(' ');
        if arg.contains(' ') || arg.contains('\t') || arg.contains('"') {
            out.push('"');
            out.push_str(&arg.replace('"', "\\\""));
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    out
}

fn quote_desktop_exec_arg(arg: &str) -> Result<String> {
    if arg
        .chars()
        .any(|c| c == '\0' || c == '\n' || c == '\r' || c.is_control())
    {
        bail!("Linux desktop entry Exec argument contains forbidden control characters");
    }

    // Freedesktop Desktop Entry Spec:
    // 1. Escape literal `%` field codes as `%%`.
    let percent_escaped = arg.replace('%', "%%");

    // 2. Apply Exec argument quoting for reserved characters (escaping `\`, `"`, `` ` ``, `$`).
    let needs_quotes = percent_escaped.is_empty()
        || percent_escaped.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t' | '\n' | '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$'
                    | '*' | '?' | '#' | '(' | ')' | '`'
            )
        });
    let exec_quoted = if !needs_quotes {
        percent_escaped
    } else {
        let escaped = percent_escaped
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('`', "\\`")
            .replace('$', "\\$");
        format!("\"{escaped}\"")
    };

    // 3. Apply Desktop Entry `string` value escaping (`\` -> `\\`), which parsers decode
    //    before Exec unquoting.
    Ok(exec_quoted.replace('\\', "\\\\"))
}

pub fn render_linux_desktop_entry(target: &StartupTarget) -> Result<String> {
    let mut exec_parts = vec![quote_desktop_exec_arg(&target.program.to_string_lossy())?];
    for arg in &target.args {
        exec_parts.push(quote_desktop_exec_arg(arg)?);
    }
    let exec_line = exec_parts.join(" ");
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Poke Companion\n\
         Comment=Floating Pokemon companion for AI coding tools\n\
         Exec={exec_line}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    ))
}

pub fn parse_linux_desktop_exec(content: &str) -> Option<String> {
    content
        .lines()
        .find_map(|line| line.strip_prefix("Exec=").map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Target path has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create directory {}", parent.display()))?;

    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("startup");
    let pid = std::process::id();

    for _ in 0..64 {
        let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{base_name}.poke.tmp.{pid}.{nonce}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(mut file) => {
                let res = (|| -> Result<()> {
                    file.write_all(content.as_bytes())?;
                    file.sync_all()?;
                    drop(file);
                    fs::rename(&tmp_path, path)
                        .with_context(|| format!("Failed to install {}", path.display()))?;
                    Ok(())
                })();
                if res.is_err() {
                    let _ = fs::remove_file(&tmp_path);
                }
                return res;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to create temporary file near {}", path.display())
                });
            }
        }
    }
    bail!(
        "Unable to allocate a unique temporary file near {}",
        path.display()
    );
}

pub fn macos_startup_status_in(home: &Path) -> StartupStatus {
    let path = macos_launch_agent_path(home);
    let raw = fs::read_to_string(&path).ok();
    let enabled = raw
        .as_deref()
        .is_some_and(|s| s.contains(MACOS_LAUNCH_AGENT_LABEL));
    let command = raw.as_deref().and_then(parse_macos_plist_command);
    StartupStatus {
        enabled,
        supported: true,
        mechanism: "macOS LaunchAgent",
        location: path.display().to_string(),
        command,
    }
}

pub fn enable_macos_startup_in(home: &Path, target: &StartupTarget) -> Result<StartupStatus> {
    let path = macos_launch_agent_path(home);
    let plist = render_macos_launch_agent_plist(target);
    write_file_atomic(&path, &plist)?;
    Ok(macos_startup_status_in(home))
}

pub fn disable_macos_startup_in(home: &Path) -> Result<StartupStatus> {
    let path = macos_launch_agent_path(home);
    if path.symlink_metadata().is_ok() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(macos_startup_status_in(home))
}

fn linux_startup_status_in_with_xdg(home: &Path, xdg_config_home: Option<&Path>) -> StartupStatus {
    let path = linux_autostart_path_with_xdg(home, xdg_config_home);
    let raw = fs::read_to_string(&path).ok();
    let enabled = raw.as_deref().is_some_and(|s| s.contains("Exec="));
    let command = raw.as_deref().and_then(parse_linux_desktop_exec);
    StartupStatus {
        enabled,
        supported: true,
        mechanism: "XDG Autostart",
        location: path.display().to_string(),
        command,
    }
}

fn enable_linux_startup_in_with_xdg(
    home: &Path,
    xdg_config_home: Option<&Path>,
    target: &StartupTarget,
) -> Result<StartupStatus> {
    let path = linux_autostart_path_with_xdg(home, xdg_config_home);
    let desktop = render_linux_desktop_entry(target)?;
    write_file_atomic(&path, &desktop)?;
    Ok(linux_startup_status_in_with_xdg(home, xdg_config_home))
}

fn disable_linux_startup_in_with_xdg(
    home: &Path,
    xdg_config_home: Option<&Path>,
) -> Result<StartupStatus> {
    let path = linux_autostart_path_with_xdg(home, xdg_config_home);
    if path.symlink_metadata().is_ok() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(linux_startup_status_in_with_xdg(home, xdg_config_home))
}

pub fn linux_startup_status_in(home: &Path) -> StartupStatus {
    linux_startup_status_in_with_xdg(home, None)
}

pub fn enable_linux_startup_in(home: &Path, target: &StartupTarget) -> Result<StartupStatus> {
    enable_linux_startup_in_with_xdg(home, None, target)
}

pub fn disable_linux_startup_in(home: &Path) -> Result<StartupStatus> {
    disable_linux_startup_in_with_xdg(home, None)
}

#[cfg(target_os = "windows")]
fn parse_windows_reg_query_value(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(WINDOWS_RUN_VALUE_NAME)
            && let Some(idx) = rest.find("REG_SZ")
        {
            let val = rest[idx + "REG_SZ".len()..].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn windows_startup_status() -> StartupStatus {
    use std::process::Command;

    let out = Command::new("reg")
        .args(["query", WINDOWS_RUN_KEY, "/v", WINDOWS_RUN_VALUE_NAME])
        .output()
        .ok();
    let command = out
        .filter(|o| o.status.success())
        .and_then(|o| parse_windows_reg_query_value(&String::from_utf8_lossy(&o.stdout)));
    StartupStatus {
        enabled: command.is_some(),
        supported: true,
        mechanism: "Windows Login Run Key",
        location: format!("{WINDOWS_RUN_KEY}\\{WINDOWS_RUN_VALUE_NAME}"),
        command,
    }
}

#[cfg(target_os = "windows")]
fn enable_windows_startup(target: &StartupTarget) -> Result<StartupStatus> {
    use std::process::Command;

    let cmd = format_windows_run_command(target);
    let out = Command::new("reg")
        .args([
            "add",
            WINDOWS_RUN_KEY,
            "/v",
            WINDOWS_RUN_VALUE_NAME,
            "/t",
            "REG_SZ",
            "/d",
            &cmd,
            "/f",
        ])
        .output()
        .context("Failed to invoke Windows `reg.exe` to enable startup")?;
    if !out.status.success() {
        bail!(
            "Windows `reg add` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(windows_startup_status())
}

#[cfg(target_os = "windows")]
fn disable_windows_startup() -> Result<StartupStatus> {
    use std::process::Command;

    if !windows_startup_status().enabled {
        return Ok(windows_startup_status());
    }
    let out = Command::new("reg")
        .args([
            "delete",
            WINDOWS_RUN_KEY,
            "/v",
            WINDOWS_RUN_VALUE_NAME,
            "/f",
        ])
        .output()
        .context("Failed to invoke Windows `reg.exe` to disable startup")?;
    if !out.status.success() {
        bail!(
            "Windows `reg delete` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(windows_startup_status())
}

pub fn startup_status() -> StartupStatus {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            return macos_startup_status_in(&home);
        }
        StartupStatus {
            enabled: false,
            supported: false,
            mechanism: "macOS LaunchAgent",
            location: String::new(),
            command: None,
        }
    }
    #[cfg(target_os = "windows")]
    {
        windows_startup_status()
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Some(home) = dirs::home_dir() {
            let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
            return linux_startup_status_in_with_xdg(&home, xdg.as_deref());
        }
        StartupStatus {
            enabled: false,
            supported: false,
            mechanism: "XDG Autostart",
            location: String::new(),
            command: None,
        }
    }
}

pub fn is_startup_enabled() -> bool {
    startup_status().enabled
}

pub fn enable_startup() -> Result<StartupStatus> {
    let target = resolve_startup_target()?;
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().context("Unable to find home directory")?;
        enable_macos_startup_in(&home, &target)
    }
    #[cfg(target_os = "windows")]
    {
        enable_windows_startup(&target)
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let home = dirs::home_dir().context("Unable to find home directory")?;
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        enable_linux_startup_in_with_xdg(&home, xdg.as_deref(), &target)
    }
}

pub fn disable_startup() -> Result<StartupStatus> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().context("Unable to find home directory")?;
        disable_macos_startup_in(&home)
    }
    #[cfg(target_os = "windows")]
    {
        disable_windows_startup()
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let home = dirs::home_dir().context("Unable to find home directory")?;
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        disable_linux_startup_in_with_xdg(&home, xdg.as_deref())
    }
}

pub fn print_startup_status() {
    let st = startup_status();
    println!(
        "Launch at startup ({}): {}",
        st.mechanism,
        if st.enabled { "ENABLED" } else { "disabled" }
    );
    if !st.location.is_empty() {
        println!("  Location : {}", st.location);
    }
    if let Some(cmd) = st.command {
        println!("  Command  : {cmd}");
    }
    if !st.enabled {
        println!("  Run `poke startup enable` to launch Poke Companion automatically at login.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn c15_linux_desktop_entry_rejects_control_chars_and_escapes_percent_and_backslashes() {
        // Control characters in program or args must be rejected (CWE-93 newline/control injection)
        for bad in [
            "/usr/bin/poke\nExec=/bin/evil",
            "/usr/bin/poke\rExec=/bin/evil",
            "/usr/bin/poke\0evil",
            "/usr/bin/poke\tevil",
            "/usr/bin/poke\x1bevil",
        ] {
            let t_prog = StartupTarget {
                program: PathBuf::from(bad),
                args: Vec::new(),
            };
            assert!(
                render_linux_desktop_entry(&t_prog).is_err(),
                "must reject control char in program: {bad:?}"
            );

            let t_arg = StartupTarget {
                program: PathBuf::from("/usr/bin/poke"),
                args: vec![bad.to_string()],
            };
            assert!(
                render_linux_desktop_entry(&t_arg).is_err(),
                "must reject control char in arg: {bad:?}"
            );
        }

        // Literal `%` field codes escaped as `%%`
        let pct_target = StartupTarget {
            program: PathBuf::from("/home/red/100%u/poke"),
            args: vec!["--tag=%f".to_string()],
        };
        let pct_desktop = render_linux_desktop_entry(&pct_target).unwrap();
        assert_eq!(
            parse_linux_desktop_exec(&pct_desktop).as_deref(),
            Some("/home/red/100%%u/poke --tag=%%f")
        );

        // Two-layer Freedesktop escaping: Exec quoting (`\`, `"`, `` ` ``, `$`) + string value (`\` -> `\\`)
        let complex = StartupTarget {
            program: PathBuf::from(r#"/home/red/a\b $c "d" `e` %u/poke"#),
            args: vec!["gui-internal".to_string()],
        };
        let complex_desktop = render_linux_desktop_entry(&complex).unwrap();
        assert_eq!(
            parse_linux_desktop_exec(&complex_desktop).as_deref(),
            Some(r#""/home/red/a\\\\b \\$c \\"d\\" \\`e\\` %%u/poke" gui-internal"#)
        );
    }

    #[test]
    fn m35_linux_autostart_path_honors_absolute_xdg_config_home() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let custom_xdg = tmp.path().join("custom_xdg");

        assert_eq!(
            linux_autostart_path_with_xdg(&home, Some(&custom_xdg)),
            custom_xdg.join("autostart").join(LINUX_AUTOSTART_FILENAME)
        );
        // Empty or relative XDG_CONFIG_HOME falls back to $HOME/.config per XDG Base Dir spec
        assert_eq!(
            linux_autostart_path_with_xdg(&home, Some(Path::new(""))),
            home.join(".config").join("autostart").join(LINUX_AUTOSTART_FILENAME)
        );
        assert_eq!(
            linux_autostart_path_with_xdg(&home, Some(Path::new("relative/cfg"))),
            home.join(".config").join("autostart").join(LINUX_AUTOSTART_FILENAME)
        );
        assert_eq!(
            linux_autostart_path(&home),
            home.join(".config").join("autostart").join(LINUX_AUTOSTART_FILENAME)
        );

        // Roundtrip enable / status / disable with custom XDG dir
        let target = StartupTarget {
            program: PathBuf::from("/usr/local/bin/poke"),
            args: vec!["gui-internal".to_string()],
        };
        let st = enable_linux_startup_in_with_xdg(&home, Some(&custom_xdg), &target).unwrap();
        assert!(st.enabled);
        assert!(custom_xdg.join("autostart").join(LINUX_AUTOSTART_FILENAME).is_file());
        assert!(!home.join(".config").join("autostart").join(LINUX_AUTOSTART_FILENAME).exists());
        let st_off = disable_linux_startup_in_with_xdg(&home, Some(&custom_xdg)).unwrap();
        assert!(!st_off.enabled);
        assert!(!custom_xdg.join("autostart").join(LINUX_AUTOSTART_FILENAME).exists());
    }
}
