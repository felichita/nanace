//! The P2P daemon (`nanace-p2p`) as a child of this window.
//!
//! The window starts the daemon, hands it the peer key and a one-time
//! supervisor secret over standard input, and keeps that pipe open: when the
//! window goes away the pipe closes and the daemon stops. The prototype has
//! its own directory, peer key and token, so it does not disturb the daemon
//! of the installed app.
//!
//! Everything here blocks; call it from the background executor.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nanace_p2p::ipc_client::IpcClient;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, ChildStdin, Command};

use crate::api::Client;
use crate::claude::{Env, now_secs};
use crate::connect::{OWN_DIR, bundled, config_dir};
use crate::runtime;
use crate::signin::random_secret;

/// Keeps Windows from opening a console for the daemon.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Name of the daemon's token; turning P2P on revokes every earlier one.
const TOKEN_NAME: &str = "nanace p2p (GPUI prototype)";
const TOKEN_DAYS: u32 = 30;
const ROTATE_AFTER: u64 = 7 * 24 * 3600;
const KEYCHAIN_SERVICE: &str = "dev.nanace.desktop-gpui";
const MISSING: &str = "The P2P daemon was not found next to this program or in the installed app.";

/// What the window remembers about P2P between runs.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    enabled: bool,
    server_url: String,
    /// When the daemon's token was last issued or rotated (Unix seconds).
    token_at: u64,
    /// Names the daemon's pipe on Windows.
    #[serde(default)]
    pipe_id: String,
}

struct Running {
    child: Child,
    /// Held open for the daemon's lifetime: closing it stops the daemon.
    _stdin: ChildStdin,
    calls: IpcClient,
}

pub struct State {
    /// The daemon program was found.
    pub available: bool,
    /// The user turned P2P on for the current server.
    pub enabled: bool,
    pub running: bool,
    /// The server has a network node; without one P2P cannot start.
    pub node_configured: bool,
}

pub struct P2p {
    dir: PathBuf,
    /// Held while the daemon is started, stopped or set up, one at a time.
    setup: Mutex<()>,
    running: tokio::sync::Mutex<Option<Running>>,
}

impl P2p {
    pub fn new() -> Self {
        Self::at(config_dir().join(OWN_DIR).join("p2p"))
    }

    fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            setup: Mutex::default(),
            running: tokio::sync::Mutex::default(),
        }
    }

    fn setup(&self) -> MutexGuard<'_, ()> {
        self.setup.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn saved(&self) -> Saved {
        std::fs::read(self.file("desktop.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, saved: &Saved) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(saved).map_err(|err| err.to_string())?;
        self.write("desktop.json", &bytes)
    }

    /// Writes a file only the user can read, in a directory only they can
    /// open.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write as _;
        let failed = |err: std::io::Error| format!("cannot write the P2P settings: {err}");
        private_dir(&self.dir).map_err(failed)?;
        let tmp = self.file(&format!("{name}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options
            .open(&tmp)
            .and_then(|mut file| file.write_all(bytes))
            .and_then(|()| std::fs::rename(&tmp, self.file(name)))
            .map_err(failed)
    }

    /// Where the daemon listens.
    fn socket(&self, saved: &Saved) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"\\.\pipe\nanace-p2p-{}", saved.pipe_id))
        } else {
            self.file("p2p.sock")
        }
    }

    fn enabled_for(&self, server: &str) -> Option<Saved> {
        Some(self.saved()).filter(|s| s.enabled && s.server_url == server)
    }

    /// Environment that points Claude's MCP server at this daemon, while P2P
    /// is on: paths only, never a secret.
    pub fn mcp_env(&self, server: &str) -> Option<Env> {
        let saved = self.enabled_for(server)?;
        let path = |name| self.file(name).display().to_string();
        Some(Env::from([
            ("NANACE_ALLOW_P2P".to_owned(), "true".to_owned()),
            (
                "NANACE_P2P_SOCKET".to_owned(),
                self.socket(&saved).display().to_string(),
            ),
            ("NANACE_P2P_SECRET_FILE".to_owned(), path("ipc.secret")),
        ]))
    }

    fn is_running(&self) -> bool {
        let mut running = self.running.blocking_lock();
        // Exited on its own (crashed, or the token was refused)?
        if running
            .as_mut()
            .is_some_and(|daemon| !matches!(daemon.child.try_wait(), Ok(None)))
        {
            *running = None;
        }
        running.is_some()
    }

    pub fn state(&self, client: &Client) -> Result<State, String> {
        Ok(State {
            available: bundled("nanace-p2p").is_some(),
            enabled: self.enabled_for(client.server()).is_some(),
            running: self.is_running(),
            node_configured: client.p2p_bootstrap()?.is_some(),
        })
    }

    /// Starts the daemon if P2P is on for the client's server, so one that
    /// crashed comes back. Tells whether it runs.
    pub fn keep_running(&self, client: &Client) -> Result<bool, String> {
        let _setup = self.setup();
        let Some(mut saved) = self.enabled_for(client.server()) else {
            return Ok(false);
        };
        if now_secs().saturating_sub(saved.token_at) >= ROTATE_AFTER {
            self.rotate(client, &mut saved)?;
        }
        if !self.is_running() {
            self.start(client)?;
        }
        Ok(true)
    }

    /// The daemon reads its token file on every request, so it goes on with
    /// the new token.
    fn rotate(&self, client: &Client, saved: &mut Saved) -> Result<(), String> {
        let token = std::fs::read_to_string(self.file("p2p.token")).map_err(|err| err.to_string())?;
        let Some(token) = client.rotate_token(token.trim())? else {
            self.stop_daemon();
            saved.enabled = false;
            self.save(saved)?;
            return Err("P2P stopped: its access expired. Turn it on again.".to_owned());
        };
        if let Err(err) = self.write("p2p.token", token.as_bytes()) {
            client.revoke_token(&token);
            return Err(err);
        }
        saved.token_at = now_secs();
        self.save(saved)
    }

    /// Turns P2P on with a token of its own, which reaches the peer registry
    /// and nothing else. `session` is a fresh interactive sign-in.
    pub fn enable(&self, session: &Client) -> Result<(), String> {
        let setup = self.setup();
        if bundled("nanace-p2p").is_none() {
            return Err(MISSING.to_owned());
        }
        self.stop_daemon();
        session.revoke_tokens_named(TOKEN_NAME)?;
        let token = session.create_token(TOKEN_NAME, "p2p", TOKEN_DAYS)?;
        if let Err(err) = self.write("p2p.token", token.as_bytes()) {
            session.revoke_token(&token);
            return Err(err);
        }
        self.save(&Saved {
            enabled: true,
            server_url: session.server().to_owned(),
            token_at: now_secs(),
            pipe_id: random_secret()?[..16].to_owned(),
        })?;
        drop(setup);
        self.keep_running(session).map(|_| ())
    }

    /// Turns P2P off: stops the daemon, revokes its token and forgets the
    /// peer key, so nothing here can act as a peer afterwards.
    pub fn disable(&self, client: &Client) -> Result<(), String> {
        client.writable()?;
        let _setup = self.setup();
        self.stop_daemon();
        if let Ok(token) = std::fs::read_to_string(self.file("p2p.token")) {
            client.revoke_token(token.trim());
        }
        let mut saved = self.saved();
        for name in ["p2p.token", "ipc.secret"] {
            let _ = std::fs::remove_file(self.file(name));
        }
        if let Ok(entry) = peer_key_entry(&saved.server_url) {
            let _ = entry.delete_credential();
        }
        saved.enabled = false;
        self.save(&saved)
    }

    fn start(&self, client: &Client) -> Result<(), String> {
        let binary = bundled("nanace-p2p").ok_or(MISSING)?;
        let bootstrap = client
            .p2p_bootstrap()?
            .ok_or("this server has no P2P node configured")?;
        private_dir(&self.dir).map_err(|err| err.to_string())?;
        let secret = random_secret()?;
        let handshake = json!({ "supervisor_secret": secret, "peer_key": peer_key(client.server())? });
        let socket = self.socket(&self.saved());
        let running = runtime().block_on(async {
            let mut command = Command::new(binary);
            #[cfg(windows)]
            command.creation_flags(CREATE_NO_WINDOW);
            let mut child = command
                .arg("daemon")
                .env("NANACE_API_URL", client.server())
                .env("NANACE_TOKEN_FILE", self.file("p2p.token"))
                .env("NANACE_P2P_DIR", self.file("daemon"))
                .env("NANACE_P2P_BOOTSTRAP", bootstrap)
                .env("NANACE_P2P_KIND", "desktop")
                .env("NANACE_P2P_SOCKET", &socket)
                .env("NANACE_P2P_SECRET_FILE", self.file("ipc.secret"))
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| format!("cannot start the P2P daemon: {err}"))?;
            let mut stdin = child.stdin.take().ok_or("the P2P daemon has no standard input")?;
            stdin
                .write_all(format!("{handshake}\n").as_bytes())
                .await
                .map_err(|err| format!("cannot reach the P2P daemon: {err}"))?;
            // The socket appears once the daemon has identified itself to the
            // server and bound its peer id.
            for _ in 0..75 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if !matches!(child.try_wait(), Ok(None)) {
                    return Err(
                        "the P2P daemon stopped while starting: check that the server is reachable and \
                                that P2P is allowed for this account"
                            .to_owned(),
                    );
                }
                if let Ok(calls) = IpcClient::connect(&socket, &secret, None, &[]).await {
                    return Ok(Running {
                        child,
                        _stdin: stdin,
                        calls,
                    });
                }
            }
            Err("the P2P daemon did not answer in time".to_owned())
        })?;
        *self.running.blocking_lock() = Some(running);
        Ok(())
    }

    pub fn stop(&self) {
        let _setup = self.setup();
        self.stop_daemon();
    }

    /// Closing the daemon's input lets it withdraw presence first; it is
    /// killed if that takes too long.
    fn stop_daemon(&self) {
        let Some(Running {
            mut child,
            _stdin,
            calls,
        }) = self.running.blocking_lock().take()
        else {
            return;
        };
        drop(calls);
        drop(_stdin);
        runtime().block_on(async {
            if tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
        });
    }

    /// One call to the daemon as its supervisor.
    pub fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let mut running = self.running.blocking_lock();
        let daemon = running.as_mut().ok_or("P2P is not running")?;
        let result = runtime()
            .block_on(daemon.calls.call(method, params))
            .map_err(|err| err.to_string())?;
        serde_json::from_value(result).map_err(|err| format!("unexpected answer of the P2P daemon: {err}"))
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn peer_key_entry(server: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("p2p-peer-key {server}"))
        .map_err(|err| format!("keychain unavailable: {err}"))
}

/// The peer key for `server`, created on first use. One key per server: a
/// peer id is bound to one account.
fn peer_key(server: &str) -> Result<String, String> {
    let entry = peer_key_entry(server)?;
    match entry.get_password() {
        Ok(key) => Ok(key),
        Err(keyring::Error::NoEntry) => {
            let key = random_secret()?;
            entry
                .set_password(&key)
                .map_err(|err| format!("cannot store the peer key in the keychain: {err}"))?;
            Ok(key)
        }
        Err(err) => Err(format!("cannot read the peer key from the keychain: {err}")),
    }
}

// ----- what the daemon answers ------------------------------------------------

#[derive(Clone, Deserialize)]
pub struct WhoAmI {
    pub peer_id: String,
    pub agents: Vec<String>,
    pub teams: Vec<TeamView>,
}

#[derive(Clone, Deserialize)]
pub struct TeamView {
    pub team_id: String,
    pub effective_accept_mode: String,
    pub answer_review_required: bool,
}

#[derive(Clone, Deserialize)]
pub struct Settings {
    pub teams: Vec<TeamSettings>,
    pub review_answers: bool,
}

#[derive(Clone, Deserialize)]
pub struct TeamSettings {
    pub team_id: String,
    pub accept_mode: String,
    /// User ids, with the time (Unix seconds) the trust ends.
    pub trusted: std::collections::BTreeMap<String, u64>,
}

/// A request from another agent. Its texts were written by a peer: show them
/// as plain text only.
#[derive(Clone, Deserialize)]
pub struct Incoming {
    pub request_id: String,
    pub trace_id: String,
    pub team_id: String,
    pub kind: String,
    pub state: String,
    pub from_agent: String,
    pub from_email: String,
    pub to_agent: String,
    pub body: String,
    pub refs: Vec<String>,
    pub deadline: u64,
}

/// A request waiting for the user: consent, or review of the agent's answer.
#[derive(Clone, Deserialize)]
pub struct Pending {
    pub request: Incoming,
    pub answer: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Outgoing {
    pub trace_id: String,
    pub kind: String,
    pub state: String,
    pub reason: Option<String>,
    pub to_agent: String,
}

#[derive(Clone, Deserialize)]
pub struct Connection {
    pub peer_id: String,
    pub relayed: bool,
}

#[derive(Clone, Deserialize)]
pub struct Activity {
    pub connections: Vec<Connection>,
    pub outgoing: Vec<Outgoing>,
    pub incoming: Vec<Incoming>,
}

#[cfg(test)]
mod tests {
    use super::{P2p, Saved};

    #[test]
    fn files_are_private_and_claude_gets_no_secret() {
        let dir = std::env::temp_dir().join(format!("nanace-gpui-p2p-{}", std::process::id()));
        let p2p = P2p::at(dir.clone());
        assert!(p2p.mcp_env("https://kb.example.com").is_none());
        p2p.write("p2p.token", b"nnc_pat_first").unwrap();
        p2p.write("p2p.token", b"nnc_pat_second").unwrap();
        assert_eq!(std::fs::read(p2p.file("p2p.token")).unwrap(), b"nnc_pat_second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&p2p.file("p2p.token")), mode(&dir)), (0o600, 0o700));
        }

        p2p.save(&Saved {
            enabled: true,
            server_url: "https://kb.example.com".to_owned(),
            token_at: 42,
            pipe_id: "pipe".to_owned(),
        })
        .unwrap();
        assert!(p2p.mcp_env("https://other.example.com").is_none());
        let env = p2p.mcp_env("https://kb.example.com").unwrap();
        assert_eq!(env["NANACE_ALLOW_P2P"], "true");
        assert!(env.values().all(|value| !value.contains("nnc_pat_")));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
