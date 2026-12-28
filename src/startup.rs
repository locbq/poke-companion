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
    let distinct_sibling = pet::find_distinct_gui_sibling();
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

pub fn linux_autostart_path(home: &Path) -> PathBuf {
    home.join(".config")
        .join("autostart")
        .join(LINUX_AUTOSTART_FILENAME)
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

fn quote_desktop_exec_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t' | '\n' | '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$'
                    | '*' | '?' | '#' | '(' | ')' | '`'
            )
        });
    if !needs_quotes {
        return arg.to_string();
    }
    let escaped = arg
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$");
    format!("\"{escaped}\"")
}

pub fn render_linux_desktop_entry(target: &StartupTarget) -> String {
    let mut exec_parts = vec![quote_desktop_exec_arg(&target.program.to_string_lossy())];
    for arg in &target.args {
        exec_parts.push(quote_desktop_exec_arg(arg));
    }
    let exec_line = exec_parts.join(" ");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Poke Companion\n\
         Comment=Floating Pokemon companion for AI coding tools\n\
         Exec={exec_line}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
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
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(macos_startup_status_in(home))
}

pub fn linux_startup_status_in(home: &Path) -> StartupStatus {
    let path = linux_autostart_path(home);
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

pub fn enable_linux_startup_in(home: &Path, target: &StartupTarget) -> Result<StartupStatus> {
    let path = linux_autostart_path(home);
    let desktop = render_linux_desktop_entry(target);
    write_file_atomic(&path, &desktop)?;
    Ok(linux_startup_status_in(home))
}

pub fn disable_linux_startup_in(home: &Path) -> Result<StartupStatus> {
    let path = linux_autostart_path(home);
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(linux_startup_status_in(home))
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
            return linux_startup_status_in(&home);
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
        enable_linux_startup_in(&home, &target)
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
        disable_linux_startup_in(&home)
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
