//! Locations on disk and the Figma personal access token.

use std::{fs, io::Write, path::PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

pub fn dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "framelens", "framelens")
}

/// Where the app kept its data when it was called Figma Lite.
fn legacy_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "figma-lite", "figma-lite")
}

/// `FRAMELENS_<name>`, falling back to the old `FIGMA_LITE_<name>`.
pub fn env_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("FRAMELENS_{name}"))
        .or_else(|| std::env::var_os(format!("FIGMA_LITE_{name}")))
        .filter(|v| !v.is_empty())
}

/// Moves the token, settings and cache left by the app's former name
/// (Figma Lite), so nothing has to be fetched or entered again. Does nothing
/// once the new folders exist.
pub fn migrate_legacy_dirs() {
    let (Some(old), Some(new)) = (legacy_dirs(), dirs()) else {
        return;
    };
    for (from, to) in [
        (old.config_dir(), new.config_dir()),
        (old.cache_dir(), new.cache_dir()),
    ] {
        move_dir(from, to);
    }
}

fn move_dir(from: &std::path::Path, to: &std::path::Path) {
    if from == to || !from.exists() || to.exists() {
        return;
    }
    if let Some(parent) = to.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::rename(from, to) {
        Ok(()) => eprintln!("framelens: moved {} to {}", from.display(), to.display()),
        Err(e) => eprintln!("framelens: could not move {}: {e}", from.display()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenSource {
    Env,
    File,
}

/// `FIGMA_TOKEN` wins over the saved token file.
pub fn load_token() -> Option<(String, TokenSource)> {
    if let Ok(t) = std::env::var("FIGMA_TOKEN") {
        let t = t.trim().to_owned();
        if !t.is_empty() {
            return Some((t, TokenSource::Env));
        }
    }
    let t = fs::read_to_string(token_path()?).ok()?;
    let t = t.trim().to_owned();
    (!t.is_empty()).then_some((t, TokenSource::File))
}

pub fn token_path() -> Option<PathBuf> {
    Some(dirs()?.config_dir().join("token"))
}

/// Saves the token readable by the current user only.
pub fn save_token(token: &str) -> Result<PathBuf> {
    let path = token_path().context("cannot determine a config directory")?;
    fs::create_dir_all(path.parent().expect("token path has a parent"))?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    f.write_all(token.trim().as_bytes())?;
    Ok(path)
}

/// Light, dark, or following the system.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }
}

/// User preferences, in `settings.json` in the config directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// Serve the open file to AI agents over MCP on localhost.
    pub mcp: bool,
    pub mcp_port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            mcp: true,
            mcp_port: 3850,
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    Some(dirs()?.config_dir().join("settings.json"))
}

/// Missing or invalid fields fall back to their defaults one by one, so a
/// single bad value does not reset the others (e.g. turn MCP back on).
pub fn load_settings() -> Settings {
    let value = settings_path()
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    settings_from(value)
}

fn settings_from(value: Option<serde_json::Value>) -> Settings {
    let mut s = Settings::default();
    let Some(serde_json::Value::Object(m)) = value else {
        return s;
    };
    if let Some(v) = m
        .get("theme")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
    {
        s.theme = v;
    }
    if let Some(v) = m.get("mcp").and_then(serde_json::Value::as_bool) {
        s.mcp = v;
    }
    if let Some(v) = m
        .get("mcp_port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p != 0)
    {
        s.mcp_port = v;
    }
    s
}

pub fn save_settings(settings: &Settings) -> Result<()> {
    let path = settings_path().context("cannot determine a config directory")?;
    fs::create_dir_all(path.parent().expect("settings path has a parent"))?;
    fs::write(&path, serde_json::to_vec_pretty(settings)?)
        .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_folder_moves_once() {
        let base = std::env::temp_dir().join(format!("framelens-mv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (old, new) = (base.join("old"), base.join("nested/new"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("token"), "t").unwrap();
        move_dir(&old, &new);
        assert_eq!(fs::read_to_string(new.join("token")).unwrap(), "t");
        assert!(!old.exists());
        // An existing new folder is never overwritten.
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("token"), "stale").unwrap();
        move_dir(&old, &new);
        assert_eq!(fs::read_to_string(new.join("token")).unwrap(), "t");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn bad_settings_fields_fall_back_one_by_one() {
        let s = settings_from(Some(
            json!({"theme": "neon", "mcp": false, "mcp_port": 99999}),
        ));
        assert_eq!(s.theme, Theme::System);
        assert!(!s.mcp, "a bad theme must not turn MCP back on");
        assert_eq!(s.mcp_port, 3850);
        let s = settings_from(Some(json!({"theme": "dark", "mcp_port": 4000})));
        assert_eq!((s.theme, s.mcp, s.mcp_port), (Theme::Dark, true, 4000));
        assert_eq!(settings_from(None), Settings::default());
    }
}
