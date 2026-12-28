//! Interactive sign-in: Google through the browser when the server has it,
//! else the dev email login.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gpui_kit::AsyncApp;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;

use crate::api::Client;
use crate::runtime;

/// Receives the login code; shared with the Tauri app.
#[path = "../../desktop/src-tauri/src/loopback.rs"]
mod loopback;

const TIMEOUT: Duration = Duration::from_secs(300);

/// 32 random bytes, base64url.
pub fn random_secret() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| format!("no secure randomness: {err}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A fresh, short-lived session of the user.
pub async fn interactive(server: String, email: String, cx: &mut AsyncApp) -> Result<Client, String> {
    let has_google = cx.background_executor().spawn({
        let server = server.clone();
        async move { Client::google_enabled(&server) }
    });
    if has_google.await.map_err(|err| err.to_string())? {
        google(server, cx).await
    } else {
        cx.background_executor()
            .spawn(async move { Client::dev_login(&server, &email) })
            .await
            .map_err(|err| err.to_string())
    }
}

pub async fn google(server: String, cx: &mut AsyncApp) -> Result<Client, String> {
    let server = server.trim().trim_end_matches('/').to_owned();
    let listener = runtime()
        .block_on(TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|err| format!("failed to start the sign-in listener: {err}"))?;
    let port = listener.local_addr().map_err(|err| err.to_string())?.port();
    let verifier = random_secret()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let url = url::Url::parse_with_params(
        &format!("{server}/api/v1/auth/google/login"),
        [("redirect_port", port.to_string()), ("code_challenge", challenge)],
    )
    .map_err(|err| err.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The server URL must start with http:// or https://".to_owned());
    }
    cx.update(|cx| cx.open_url(url.as_str()));
    let session = cx
        .background_executor()
        .spawn(async move {
            let code = runtime().block_on(loopback::receive_code(listener, TIMEOUT))?;
            Client::exchange(&server, &code, &verifier).map_err(|err| err.to_string())
        })
        .await;
    cx.update(|cx| cx.activate(true));
    session
}
