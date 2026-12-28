//! Blocking client for the parts of the REST API the prototype uses. Call it
//! from the background executor only.

use std::time::Duration;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

const PAGE_SIZE: usize = 200;

#[derive(Debug)]
pub enum ApiError {
    /// Someone else changed the page since it was loaded (HTTP 409).
    Conflict,
    Status(u16, String),
    Transport(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("someone else changed this page"),
            Self::Status(code, message) => write!(f, "{message} ({code})"),
            Self::Transport(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ApiError {}

#[derive(Deserialize)]
struct Me {
    memberships: Vec<Membership>,
}

#[derive(Deserialize)]
struct Membership {
    org_id: String,
    org_name: String,
}

#[derive(Clone, Deserialize)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub my_role: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct PageSummary {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Deserialize)]
pub struct Page {
    pub id: String,
    pub team_id: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    /// Echoed back as `base_updated_at`, so it stays the server's own string.
    pub updated_at: String,
}

pub struct Workspace {
    pub org_id: String,
    pub org_name: String,
    pub teams: Vec<(Team, Vec<PageSummary>)>,
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    server: String,
    token: String,
    /// Set for the desktop app's own sign-in: the prototype must not change
    /// real pages.
    pub readonly: bool,
}

impl Client {
    fn new(server: &str, token: String, readonly: bool) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            // The API never redirects; following one could leak the token.
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        Self {
            agent,
            server: server.trim().trim_end_matches('/').to_owned(),
            token,
            readonly,
        }
    }

    /// Uses the installed desktop app's sign-in for `server`, read-only. The
    /// OS may ask the user to allow it. The entry is never changed.
    pub fn saved_session(server: &str) -> Result<Self, ApiError> {
        let server = server.trim().trim_end_matches('/');
        let token = keyring::Entry::new("dev.nanace.desktop", server)
            .and_then(|entry| entry.get_password())
            .map_err(|err| ApiError::Transport(format!("no saved sign-in available: {err}")))?;
        Ok(Self::new(server, token, true))
    }

    /// Signs in with the server's dev login (`NANACE_DEV_LOGIN`). The session
    /// lives in memory only.
    pub fn dev_login(server: &str, email: &str) -> Result<Self, ApiError> {
        #[derive(Deserialize)]
        struct Login {
            access_token: String,
        }
        let mut client = Self::new(server, String::new(), false);
        let resp = client
            .agent
            .post(client.url("/auth/dev-login"))
            .send_json(json!({ "email": email }));
        client.token = read::<Login>(resp)?.access_token;
        Ok(client)
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.server)
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        read(
            self.agent
                .get(self.url(path))
                .header("Authorization", format!("Bearer {}", self.token))
                .call(),
        )
    }

    /// The first organization with the caller's teams and their pages.
    pub fn workspace(&self) -> Result<Workspace, ApiError> {
        let me: Me = self.get("/me")?;
        let org = me
            .memberships
            .into_iter()
            .next()
            .ok_or_else(|| ApiError::Transport("this account is in no workspace yet".into()))?;
        let mut teams = Vec::new();
        for team in self.get::<Vec<Team>>(&format!("/orgs/{}/teams", org.org_id))? {
            if team.my_role.is_none() {
                continue;
            }
            let mut pages: Vec<PageSummary> = Vec::new();
            loop {
                let batch: Vec<PageSummary> = self.get(&format!(
                    "/orgs/{}/teams/{}/contexts?limit={PAGE_SIZE}&offset={}",
                    org.org_id,
                    team.id,
                    pages.len()
                ))?;
                let last = batch.len() < PAGE_SIZE;
                pages.extend(batch);
                if last {
                    break;
                }
            }
            pages.sort_by_cached_key(|p| p.title.to_lowercase());
            teams.push((team, pages));
        }
        Ok(Workspace {
            org_id: org.org_id,
            org_name: org.org_name,
            teams,
        })
    }

    pub fn page(&self, org: &str, id: &str) -> Result<Page, ApiError> {
        self.get(&format!("/orgs/{org}/contexts/{id}"))
    }

    pub fn save(&self, org: &str, base: &Page, title: &str, content: &str) -> Result<Page, ApiError> {
        if self.readonly {
            return Err(ApiError::Transport("this session is read-only".into()));
        }
        read(
            self.agent
                .put(self.url(&format!("/orgs/{org}/contexts/{}", base.id)))
                .header("Authorization", format!("Bearer {}", self.token))
                .send_json(json!({
                    "title": title,
                    "content": content,
                    "tags": base.tags,
                    "base_updated_at": base.updated_at,
                })),
        )
    }
}

fn read<T: DeserializeOwned>(resp: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<T, ApiError> {
    let mut resp = resp.map_err(|err| ApiError::Transport(format!("cannot reach the server: {err}")))?;
    let status = resp.status().as_u16();
    if status == 409 {
        return Err(ApiError::Conflict);
    }
    if status >= 400 {
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        let message = body.get("message").and_then(Value::as_str).unwrap_or("request failed");
        return Err(ApiError::Status(status, message.to_owned()));
    }
    resp.body_mut()
        .read_json()
        .map_err(|err| ApiError::Transport(format!("unexpected response: {err}")))
}
