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
    email: String,
    memberships: Vec<Membership>,
}

#[derive(Deserialize)]
struct Membership {
    org_id: String,
    org_name: String,
    org_role: String,
}

#[derive(Clone, PartialEq)]
pub struct Org {
    pub id: String,
    pub name: String,
    pub admin: bool,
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
    pub team_id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub updated_at: String,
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
    pub email: String,
    pub orgs: Vec<Org>,
    /// The open organization, one of `orgs`.
    pub org: Org,
    /// The teams the user belongs to, with their pages by title.
    pub teams: Vec<(Team, Vec<PageSummary>)>,
}

#[derive(Clone, Deserialize)]
pub struct LinkedPage {
    pub id: String,
    pub title: String,
    pub score: Option<f32>,
}

#[derive(Clone, Default, Deserialize)]
pub struct Links {
    pub outgoing: Vec<LinkedPage>,
    pub backlinks: Vec<LinkedPage>,
    pub related: Vec<LinkedPage>,
}

#[derive(Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub team_id: String,
    pub title: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Link,
    Semantic,
}

#[derive(Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub score: Option<f32>,
}

#[derive(Deserialize)]
pub struct Graph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub truncated: bool,
}

#[derive(Clone, Deserialize)]
pub struct SearchHit {
    pub context_id: String,
    pub team_id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Clone, Deserialize)]
pub struct TrashItem {
    pub id: String,
    pub team_id: String,
    pub title: String,
    pub deleted_at: String,
    pub deleted_by_email: String,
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

    fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        read(
            self.agent
                .get(self.url(path))
                .header("Authorization", self.bearer())
                .call(),
        )
    }

    fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T, ApiError> {
        read(
            self.agent
                .post(self.url(path))
                .header("Authorization", self.bearer())
                .send_json(body),
        )
    }

    /// Every call that changes something goes through this first.
    fn writable(&self) -> Result<(), ApiError> {
        if self.readonly {
            return Err(ApiError::Transport("this session is read-only".into()));
        }
        Ok(())
    }

    /// Organization `org`, or the first one, with the caller's teams and
    /// their pages.
    pub fn workspace(&self, org: Option<&str>) -> Result<Workspace, ApiError> {
        let me: Me = self.get("/me")?;
        let mut orgs: Vec<Org> = Vec::new();
        for m in me.memberships {
            if !orgs.iter().any(|o| o.id == m.org_id) {
                orgs.push(Org {
                    id: m.org_id,
                    name: m.org_name,
                    admin: m.org_role == "admin",
                });
            }
        }
        orgs.sort_by_cached_key(|o| o.name.to_lowercase());
        let current = orgs
            .iter()
            .find(|o| Some(o.id.as_str()) == org)
            .or(orgs.first())
            .cloned()
            .ok_or_else(|| ApiError::Transport("this account is in no workspace yet".into()))?;
        let mut teams = Vec::new();
        for team in self.get::<Vec<Team>>(&format!("/orgs/{}/teams", current.id))? {
            if team.my_role.is_none() {
                continue;
            }
            let mut pages: Vec<PageSummary> = Vec::new();
            loop {
                let batch: Vec<PageSummary> = self.get(&format!(
                    "/orgs/{}/teams/{}/contexts?limit={PAGE_SIZE}&offset={}",
                    current.id,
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
            email: me.email,
            orgs,
            org: current,
            teams,
        })
    }

    pub fn page(&self, org: &str, id: &str) -> Result<Page, ApiError> {
        self.get(&format!("/orgs/{org}/contexts/{id}"))
    }

    pub fn links(&self, org: &str, id: &str) -> Result<Links, ApiError> {
        self.get(&format!("/orgs/{org}/contexts/{id}/links"))
    }

    pub fn graph(&self, org: &str, team: Option<&str>, min_score: f32) -> Result<Graph, ApiError> {
        let team = team.map(|id| format!("&team_id={id}")).unwrap_or_default();
        self.get(&format!("/orgs/{org}/graph?min_score={min_score:.2}{team}"))
    }

    pub fn search(&self, org: &str, query: &str) -> Result<Vec<SearchHit>, ApiError> {
        self.post(&format!("/orgs/{org}/search"), json!({ "query": query, "limit": 8 }))
    }

    pub fn trash(&self, org: &str) -> Result<Vec<TrashItem>, ApiError> {
        self.get(&format!("/orgs/{org}/trash"))
    }

    pub fn create(&self, org: &str, team: &str, title: &str) -> Result<Page, ApiError> {
        self.writable()?;
        self.post(
            &format!("/orgs/{org}/teams/{team}/contexts"),
            json!({ "title": title, "content": "", "tags": [] }),
        )
    }

    /// Moves a page to the trash.
    pub fn delete(&self, org: &str, id: &str) -> Result<(), ApiError> {
        self.writable()?;
        self.remove(&format!("/orgs/{org}/contexts/{id}"))
    }

    pub fn restore(&self, org: &str, id: &str) -> Result<Page, ApiError> {
        self.writable()?;
        self.post(&format!("/orgs/{org}/trash/{id}/restore"), Value::Null)
    }

    /// Deletes a page in the trash for good.
    pub fn purge(&self, org: &str, id: &str) -> Result<(), ApiError> {
        self.writable()?;
        self.remove(&format!("/orgs/{org}/trash/{id}"))
    }

    fn remove(&self, path: &str) -> Result<(), ApiError> {
        check(
            self.agent
                .delete(self.url(path))
                .header("Authorization", self.bearer())
                .call(),
        )
        .map(|_| ())
    }

    pub fn save(&self, org: &str, base: &Page, title: &str, content: &str) -> Result<Page, ApiError> {
        self.writable()?;
        read(
            self.agent
                .put(self.url(&format!("/orgs/{org}/contexts/{}", base.id)))
                .header("Authorization", self.bearer())
                .send_json(json!({
                    "title": title,
                    "content": content,
                    "tags": base.tags,
                    "base_updated_at": base.updated_at,
                })),
        )
    }
}

type Response = ureq::http::Response<ureq::Body>;

fn check(resp: Result<Response, ureq::Error>) -> Result<Response, ApiError> {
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
    Ok(resp)
}

fn read<T: DeserializeOwned>(resp: Result<Response, ureq::Error>) -> Result<T, ApiError> {
    check(resp)?
        .body_mut()
        .read_json()
        .map_err(|err| ApiError::Transport(format!("unexpected response: {err}")))
}
