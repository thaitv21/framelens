//! Locations on disk and the Figma personal access token.

use std::{fs, io::Write, path::PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;

pub fn dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "figma-lite", "figma-lite")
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
