//! Connects Claude to the server and renews its tokens, with the same files
//! and entries as the Tauri app.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::api::Client;
use crate::claude::{self, ClaudeStatus, Paths, RotationState, Target};
use crate::p2p::P2p;

const TOKEN_DAYS: u32 = 30;
/// Claude's tokens are renewed once they are this old, in seconds.
const RENEW_AFTER: u64 = 7 * 24 * 3600;
/// Held while Claude's entries or tokens change, so that a renewal cannot
/// overwrite a fresh connection.
static CHANGING: Mutex<()> = Mutex::new(());
const INSTALLED_DIR: &str = "dev.nanace.desktop";
pub const OWN_DIR: &str = "dev.nanace.desktop-gpui";
const ROTATION: &str = "claude-rotation.json";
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

/// The server used last here, else the one of the Tauri app.
pub fn saved_server() -> Option<String> {
    [OWN_DIR, INSTALLED_DIR].into_iter().find_map(|dir| {
        let bytes = std::fs::read(config_dir().join(dir).join("settings.json")).ok()?;
        let settings: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        settings.get("server_url")?.as_str().map(str::to_owned)
    })
}

pub fn save_server(server: &str) -> std::io::Result<()> {
    let dir = config_dir().join(OWN_DIR);
    std::fs::create_dir_all(&dir)?;
    let settings = serde_json::json!({ "server_url": server });
    std::fs::write(dir.join("settings.json"), settings.to_string())
}

/// A file of the installed app's settings.
fn installed(name: &str) -> PathBuf {
    config_dir().join(INSTALLED_DIR).join(name)
}

fn load_rotation() -> RotationState {
    RotationState::load(&installed(ROTATION))
}

fn paths() -> Paths {
    Paths {
        home: home(),
        config_dir: config_dir(),
        token_dir: installed("claude"),
    }
}

fn changing() -> MutexGuard<'static, ()> {
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn status() -> ClaudeStatus {
    ClaudeStatus {
        mcp_binary: bundled("nanace-mcp").map(|path| path.display().to_string()),
        ..claude::status(&paths(), &load_rotation())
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
    let _changing = changing();
    let paths = paths();
    let mut rotation = load_rotation();
    for &target in targets {
        // Every earlier token for this target goes, with rotated copies.
        session.revoke_tokens_named(target.token_name())?;
        let scope = if allow_writes { "write" } else { "read" };
        let token = session.create_token(target.token_name(), scope, TOKEN_DAYS)?;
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
        rotation.save(&installed(ROTATION))?;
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
    client.writable()?;
    let _changing = changing();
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
    let mut rotation = load_rotation();
    rotation.set(target, None);
    rotation.save(&installed(ROTATION))?;
    Ok(status())
}

/// Renews the tokens of Claude's connections to this server that are due.
/// Returns those that cannot be renewed, so the user has to connect again.
pub fn renew(client: &Client) -> Result<Vec<Target>, String> {
    client.writable()?;
    let _changing = changing();
    let paths = paths();
    let mut rotation = load_rotation();
    let mut expired = Vec::new();
    for target in [Target::Code, Target::Desktop] {
        let now = claude::now_secs();
        let here = claude::current_entry(&paths, target)
            .is_some_and(|(_, env)| env.get("NANACE_API_URL").map(String::as_str) == Some(client.server()));
        let due = rotation
            .get(target)
            .is_none_or(|at| now.saturating_sub(at) >= RENEW_AFTER);
        let Some(token) = claude::existing_token(&paths, target).filter(|_| here && due) else {
            continue;
        };
        match client.rotate_token(&token) {
            Ok(Some(token)) => {
                if claude::replace_token(&paths, target, &token).is_ok() {
                    rotation.set(target, Some(now));
                    rotation.save(&installed(ROTATION))?;
                } else {
                    // The old token expires soon; do not leave an unused one.
                    client.revoke_token(&token);
                    expired.push(target);
                }
            }
            Ok(None) => expired.push(target),
            // The server cannot be reached: the next check tries again.
            Err(_) => {}
        }
    }
    Ok(expired)
}

/// Removes the entries for `server` after the account behind them is gone.
pub fn forget(server: &str) {
    let _changing = changing();
    let (paths, status) = (paths(), status());
    if status.code.api_url.as_deref() == Some(server) {
        let _ = claude::disconnect_code(&paths);
    }
    if status.desktop.api_url.as_deref() == Some(server) {
        let _ = claude::disconnect_desktop(&paths);
    }
}
