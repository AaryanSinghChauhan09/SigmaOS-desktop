// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! sigmaos-desktop — SigmaOS desktop session & shell helper.
//!
//! Manages the Hyprland-based session shipped by SigmaOS-ISO:
//! environment doctor, config validation, wallpaper, theme, lock/idle.
//!
//!   sigmaos-desktop doctor                 Session prerequisite checks
//!   sigmaos-desktop check-config [dir]     Validate hyprland config dir
//!   sigmaos-desktop wallpaper <img>        Set wallpaper via swww
//!   sigmaos-desktop theme <name>           Apply a colors.conf theme
//!   sigmaos-desktop lock | idle            Lock screen / start idle daemon
//!   sigmaos-desktop info                   Session environment summary

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
sigmaos-desktop — SigmaOS desktop session & shell helper

USAGE:
    sigmaos-desktop doctor                 Check session prerequisites
    sigmaos-desktop check-config [dir]     Validate hyprland config (default: ~/.config/hypr)
    sigmaos-desktop wallpaper <image>      Set wallpaper (swww)
    sigmaos-desktop theme <file>           Apply colors.conf theme file
    sigmaos-desktop lock                   Lock the session (hyprlock)
    sigmaos-desktop idle                   Start idle daemon (hypridle)
    sigmaos-desktop info                   Session environment summary
    sigmaos-desktop --help | --version

Config dir resolution: $SIGMAOS_HYPR_CONFIG, else $XDG_CONFIG_HOME/hypr,
else ~/.config/hypr.";

// ============================ plumbing ============================

fn which(bin: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| {
        let p = dir.join(bin);
        p.is_file()
    })
}

fn run_bin(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to execute {bin}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "{bin} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("SIGMAOS_HYPR_CONFIG") {
        return PathBuf::from(d);
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Path::new(&x).join("hypr");
    }
    Path::new(&std::env::var_os("HOME").unwrap_or_default()).join(".config/hypr")
}

// ============================ validation ============================

/// Problems found while validating a hyprland config directory.
#[derive(Debug, Default)]
struct ConfigReport {
    problems: Vec<String>,
    warnings: Vec<String>,
}

impl ConfigReport {
    fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Validate colors.conf: `$name = rgb(r,g,b)` or `rgba(...)` lines plus
/// comments/blanks; reject merge markers and malformed assignments.
fn validate_colors(text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.contains("<<<<<<<") || l.contains(">>>>>>>") || l.contains("=======") {
            problems.push(format!("colors.conf:{}: merge conflict marker", n + 1));
            continue;
        }
        let Some((name, val)) = l.split_once('=') else {
            problems.push(format!("colors.conf:{}: expected '$name = value'", n + 1));
            continue;
        };
        let name = name.trim();
        if !name.starts_with('$') || name.len() < 2 {
            problems.push(format!("colors.conf:{}: bad variable name '{name}'", n + 1));
            continue;
        }
        let val = val.trim();
        let inner = val
            .strip_prefix("rgb(")
            .or_else(|| val.strip_prefix("rgba("));
        let ok = inner
            .and_then(|i| i.strip_suffix(')'))
            .map(|i| {
                i.split(',').all(|p| {
                    let p = p.trim();
                    !p.is_empty() && p.chars().all(|c| c.is_ascii_hexdigit())
                })
            })
            .unwrap_or(false);
        if !ok {
            problems.push(format!("colors.conf:{}: malformed color '{val}'", n + 1));
        }
    }
    problems
}

/// Validate hyprland.conf-style files: brace/env balance is not
/// applicable (hyprland has no braces) — check for merge markers,
/// unterminated quotes, and obvious syntax (`key = value` or `key value`).
fn validate_hyprland_file(text: &str, fname: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.contains("<<<<<<<") || l.contains(">>>>>>>") {
            problems.push(format!("{fname}:{}: merge conflict marker", n + 1));
            continue;
        }
        let quotes = l.matches('"').count();
        if quotes % 2 != 0 {
            problems.push(format!("{fname}:{}: unterminated quote", n + 1));
        }
        // hyprland lines are `section {` handled in hyprland.conf only;
        // sub-configs use `key = value`, `bind = ...`, `$var = ...`.
        if !l.contains('=') && !l.starts_with("bind") && !l.ends_with('{') && !l.ends_with('}') {
            problems.push(format!("{fname}:{}: unrecognized directive '{l}'", n + 1));
        }
    }
    problems
}

fn check_config(dir: &Path) -> ConfigReport {
    let mut rep = ConfigReport::default();
    if !dir.is_dir() {
        rep.problems
            .push(format!("config dir {} does not exist", dir.display()));
        return rep;
    }
    let main = dir.join("hyprland.conf");
    if main.exists() {
        match fs::read_to_string(&main) {
            Ok(t) => rep
                .problems
                .extend(validate_hyprland_file(&t, "hyprland.conf")),
            Err(e) => rep.problems.push(format!("cannot read hyprland.conf: {e}")),
        }
    } else {
        rep.warnings
            .push("hyprland.conf not found (may be generated at session start)".into());
    }
    let colors = dir.join("colors.conf");
    if colors.exists() {
        match fs::read_to_string(&colors) {
            Ok(t) => rep.problems.extend(validate_colors(&t)),
            Err(e) => rep.problems.push(format!("cannot read colors.conf: {e}")),
        }
    } else {
        rep.warnings.push("colors.conf not found".into());
    }
    for extra in ["hyprland-binds.conf", "hypridle.conf", "hyprlock.conf"] {
        let p = dir.join(extra);
        if p.exists() {
            if let Ok(t) = fs::read_to_string(&p) {
                rep.problems.extend(validate_hyprland_file(&t, extra));
            }
        }
    }
    rep
}

// ============================ commands ============================

fn cmd_doctor() -> Result<(), String> {
    let mut fails = 0;
    let mut check = |label: &str, ok: bool| {
        println!("{} {}", if ok { "PASS" } else { "FAIL" }, label);
        if !ok {
            fails += 1;
        }
    };

    check(
        "wayland session",
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
    );
    check(
        "xdg runtime dir",
        std::env::var_os("XDG_RUNTIME_DIR").is_some(),
    );
    check("hyprland binary", which("Hyprland") || which("hyprland"));
    check("waybar", which("waybar"));
    check("swww", which("swww"));
    check("hyprlock", which("hyprlock"));
    check("hypridle", which("hypridle"));
    let dir = config_dir();
    check(
        &format!("hypr config dir ({})", dir.display()),
        dir.is_dir(),
    );
    let rep = check_config(&dir);
    check("config files valid", rep.ok());
    for w in &rep.warnings {
        println!("WARN {w}");
    }
    for p in &rep.problems {
        println!("FAIL {p}");
    }
    if fails > 0 {
        Err(format!("{fails} check(s) failed"))
    } else {
        Ok(())
    }
}

fn cmd_check_config(arg: Option<&str>) -> Result<(), String> {
    let dir = arg.map(PathBuf::from).unwrap_or_else(config_dir);
    let rep = check_config(&dir);
    for w in &rep.warnings {
        println!("WARN {w}");
    }
    for p in &rep.problems {
        println!("FAIL {p}");
    }
    if rep.ok() {
        println!("config OK: {}", dir.display());
        Ok(())
    } else {
        Err(format!(
            "{} problem(s) in {}",
            rep.problems.len(),
            dir.display()
        ))
    }
}

fn cmd_wallpaper(img: &str) -> Result<(), String> {
    if !Path::new(img).is_file() {
        return Err(format!("image not found: {img}"));
    }
    if !which("swww") {
        return Err("swww not installed — install swww for wallpaper support".into());
    }
    run_bin("swww", &["img", img])?;
    println!("wallpaper set: {img}");
    Ok(())
}

fn cmd_theme(file: &str) -> Result<(), String> {
    let src = PathBuf::from(file);
    if !src.is_file() {
        return Err(format!("theme file not found: {file}"));
    }
    let text = fs::read_to_string(&src).map_err(|e| format!("cannot read {file}: {e}"))?;
    let problems = validate_colors(&text);
    if !problems.is_empty() {
        return Err(format!(
            "theme has {} problem(s):\n{}",
            problems.len(),
            problems.join("\n")
        ));
    }
    let dir = config_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dst = dir.join("colors.conf");
    fs::write(&dst, &text).map_err(|e| format!("cannot write {}: {e}", dst.display()))?;
    // Ask a running compositor to reload if hyprctl exists.
    if which("hyprctl") {
        let _ = run_bin("hyprctl", &["reload"]);
    }
    println!("theme applied: {} -> {}", file, dst.display());
    Ok(())
}

fn cmd_spawn(bin: &str, label: &str) -> Result<(), String> {
    if !which(bin) {
        return Err(format!("{bin} not installed"));
    }
    let status = Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to run {bin}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} exited with {status}"))
    }
}

fn cmd_info() -> Result<(), String> {
    println!(
        "session: {}",
        std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into())
    );
    println!(
        "wayland display: {}",
        std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".into())
    );
    println!(
        "desktop: {}",
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unset".into())
    );
    println!("hypr config: {}", config_dir().display());
    if which("hyprctl") {
        if let Ok(active) = run_bin("hyprctl", &["activewindow"]) {
            println!("compositor: hyprland (active)");
            let _ = active;
        }
    }
    Ok(())
}

// ============================ main ============================

fn run_with(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("doctor") => cmd_doctor(),
        Some("check-config") => cmd_check_config(args.get(1).map(String::as_str)),
        Some("wallpaper") => {
            let img = args.get(1).ok_or("wallpaper requires an image path")?;
            cmd_wallpaper(img)
        }
        Some("theme") => {
            let f = args.get(1).ok_or("theme requires a colors.conf file")?;
            cmd_theme(f)
        }
        Some("lock") => cmd_spawn("hyprlock", "hyprlock"),
        Some("idle") => cmd_spawn("hypridle", "hypridle"),
        Some("info") => cmd_info(),
        Some("--help") | Some("-h") | Some("help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("--version") | Some("-V") => {
            println!("sigmaos-desktop 0.2.0");
            Ok(())
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
        None => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run_with(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "sigmaos-desktop: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_colors_accepts_valid_theme() {
        let t = "$background = rgb(1e1e2e)\n$accent = rgb(89b4fa)\n# comment\n$foreground = rgba(cdd6f4,ff)\n";
        assert!(validate_colors(t).is_empty());
    }

    #[test]
    fn validate_colors_rejects_bad_lines() {
        let t = "$background = rgb(1e1e2e)\nnot_a_var\n$bad = rgb(zz,1,2)\n<<<<<<< HEAD\n";
        let p = validate_colors(t);
        assert!(p.iter().any(|x| x.contains("expected")));
        assert!(p.iter().any(|x| x.contains("malformed")));
        assert!(p.iter().any(|x| x.contains("merge conflict")));
    }

    #[test]
    fn validate_hyprland_file_catches_markers_and_quotes() {
        let t = "monitor=,preferred,auto,1\nbind = $mainMod, Return, exec, foot\n# ok\n";
        assert!(validate_hyprland_file(t, "x.conf").is_empty());
        let bad = "exec \"unterminated\n<<<<<<< HEAD\n";
        let p = validate_hyprland_file(bad, "x.conf");
        assert!(p.iter().any(|x| x.contains("unterminated")));
        assert!(p.iter().any(|x| x.contains("merge conflict")));
    }

    #[test]
    fn check_config_reports_missing_dir() {
        let rep = check_config(Path::new("/nonexistent/dir"));
        assert!(!rep.ok());
        assert!(rep.problems[0].contains("does not exist"));
    }

    #[test]
    fn check_config_valid_dir() {
        let dir = std::env::temp_dir().join(format!("sdesktop-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("colors.conf"), "$a = rgb(112233)\n").unwrap();
        fs::write(
            dir.join("hyprland-binds.conf"),
            "bind = $mainMod, Q, killactive\n",
        )
        .unwrap();
        let rep = check_config(&dir);
        assert!(rep.ok(), "problems: {:?}", rep.problems);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn check_config_flags_invalid_colors() {
        let dir = std::env::temp_dir().join(format!("sdesktop-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("colors.conf"), "$a = notacolor\n").unwrap();
        let rep = check_config(&dir);
        assert!(!rep.ok());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_dir_env_override() {
        std::env::set_var("SIGMAOS_HYPR_CONFIG", "/tmp/custom-hypr");
        assert_eq!(config_dir(), PathBuf::from("/tmp/custom-hypr"));
        std::env::remove_var("SIGMAOS_HYPR_CONFIG");
    }

    #[test]
    fn theme_rejects_missing_file() {
        assert!(cmd_theme("/nonexistent/theme.conf").is_err());
    }

    #[test]
    fn wallpaper_rejects_missing_image() {
        assert!(cmd_wallpaper("/nonexistent/img.png").is_err());
    }

    #[test]
    fn usage_has_all_commands() {
        for c in [
            "doctor",
            "check-config",
            "wallpaper",
            "theme",
            "lock",
            "idle",
            "info",
        ] {
            assert!(USAGE.contains(c), "missing {c}");
        }
    }
}
