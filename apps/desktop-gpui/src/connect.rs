//! Connects Claude to the server, with the same files and entries as the
//! installed app, which goes on renewing the tokens.

use std::path::PathBuf;

use crate::api::Client;
use crate::claude::{self, ClaudeStatus, Paths, RotationState, Target};
use crate::p2p::P2p;

const TOKEN_DAYS: u32 = 30;
const INSTALLED_APP: &str = "/Applications/nanace.app/Contents/MacOS";

/// Replaces the home and settings directories in tests of the prototype.
fn test_home() -> Option<PathBuf> {
    std::env::var_os("NANACE_PROTOTYPE_HOME").map(PathBuf::from)
}

pub fn home() -> PathBuf {
    test_home().or_else(std::env::home_dir).unwrap_or_default()
}

/// Where applications keep their settings.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = test_home() {
        dir
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home().join(".config"), PathBuf::from)
    }
}

/// A program shipped with the app: next to this one, or in the installed app.
pub fn bundled(name: &str) -> Option<PathBuf> {
    let here = std::env::current_exe().ok().map(|exe| exe.with_file_name(name));
    here.into_iter()
        .chain([PathBuf::from(INSTALLED_APP).join(name)])
        .find(|path| path.is_file())
}

/// The server the installed app uses.
pub fn installed_server() -> Option<String> {
    let bytes = std::fs::read(config_dir().join("dev.nanace.desktop/settings.json")).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    settings.get("server_url")?.as_str().map(str::to_owned)
}

fn paths() -> Paths {
    Paths {
        home: home(),
        config_dir: config_dir(),
        token_dir: config_dir().join("dev.nanace.desktop").join("claude"),
    }
}

fn rotation_file() -> PathBuf {
    config_dir().join("dev.nanace.desktop").join("claude-rotation.json")
}

pub fn status() -> ClaudeStatus {
    ClaudeStatus {
        mcp_binary: bundled("nanace-mcp").map(|path| path.display().to_string()),
        ..claude::status(&paths(), &RotationState::load(&rotation_file()))
    }
}

/// Gives each target its own token for `org`. `session` is a fresh
/// interactive sign-in.
pub fn connect(
    session: &Client,
    targets: &[Target],
    org: &str,
    allow_writes: bool,
    p2p: &P2p,
) -> Result<ClaudeStatus, String> {
    let binary = bundled("nanace-mcp").ok_or("The MCP server was not found next to this program or in the app.")?;
    let paths = paths();
    let mut rotation = RotationState::load(&rotation_file());
    for &target in targets {
        // Every earlier token for this target goes, with rotated copies.
        session
            .revoke_tokens_named(target.token_name())
            .map_err(|err| err.to_string())?;
        let scope = if allow_writes { "write" } else { "read" };
        let token = session
            .create_token(target.token_name(), scope, TOKEN_DAYS)
            .map_err(|err| err.to_string())?;
        let connected = claude::write_token(&paths, target, &token).and_then(|file| {
            let mut env = claude::server_env(session.server(), &file, org, allow_writes);
            env.extend(p2p_env(session.server(), &paths, target, p2p));
            match target {
                Target::Code => claude::connect_code(&paths, &binary, &env),
                Target::Desktop => claude::connect_desktop(&paths, &binary, &env),
            }
        });
        if let Err(err) = connected {
            session.revoke_token(&token);
            return Err(err);
        }
        rotation.set(target, Some(claude::now_secs()));
        rotation.save(&rotation_file())?;
    }
    Ok(status())
}

/// This window's daemon if it is on, else what the entry already says, so
/// connecting here does not cut Claude off from the installed app's daemon.
fn p2p_env(server: &str, paths: &Paths, target: Target, p2p: &P2p) -> claude::Env {
    p2p.mcp_env(server).unwrap_or_else(|| {
        claude::current_entry(paths, target)
            .map(|(_, env)| env)
            .unwrap_or_default()
            .into_iter()
            .filter(|(key, _)| key == "NANACE_ALLOW_P2P" || key.starts_with("NANACE_P2P_"))
            .collect()
    })
}

/// Removes the entry and revokes its token.
pub fn disconnect(client: &Client, target: Target) -> Result<ClaudeStatus, String> {
    client.writable().map_err(|err| err.to_string())?;
    let paths = paths();
    let token = claude::existing_token(&paths, target);
    let same_server = claude::current_entry(&paths, target)
        .is_some_and(|(_, env)| env.get("NANACE_API_URL").map(String::as_str) == Some(client.server()));
    match target {
        Target::Code => claude::disconnect_code(&paths)?,
        Target::Desktop => claude::disconnect_desktop(&paths)?,
    }
    // A token of another server is none of this one's business.
    if let Some(token) = token.filter(|_| same_server) {
        client.revoke_token(&token);
    }
    let mut rotation = RotationState::load(&rotation_file());
    rotation.set(target, None);
    rotation.save(&rotation_file())?;
    Ok(status())
}

/// Removes the entries for `server` after the account behind them is gone.
pub fn forget(server: &str) {
    let (paths, status) = (paths(), status());
    if status.code.api_url.as_deref() == Some(server) {
        let _ = claude::disconnect_code(&paths);
    }
    if status.desktop.api_url.as_deref() == Some(server) {
        let _ = claude::disconnect_desktop(&paths);
    }
}
