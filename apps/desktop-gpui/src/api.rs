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
    user_id: String,
    email: String,
    memberships: Vec<Membership>,
}

#[derive(Deserialize)]
struct Membership {
    org_id: String,
    org_slug: String,
    org_name: String,
    org_role: String,
}

#[derive(Clone, PartialEq)]
pub struct Org {
    pub id: String,
    pub slug: String,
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
    pub user_id: String,
    pub email: String,
    pub orgs: Vec<Org>,
    /// The open organization, one of `orgs`.
    pub org: Org,
    /// The teams the user belongs to, with their pages by title.
    pub teams: Vec<(Team, Vec<PageSummary>)>,
    /// Every team of the organization the server lists for the user, also
    /// those an organization admin is not in.
    pub all_teams: Vec<Team>,
}

#[derive(Clone, Deserialize)]
pub struct Member {
    pub user_id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub role: String,
}

#[derive(Clone, Deserialize)]
pub struct OrgMember {
    pub user_id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub role: String,
    pub teams: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor_email: Option<String>,
    pub action: String,
    pub details: Value,
    pub created_at: String,
}

#[derive(Clone, Deserialize)]
pub struct TeamPolicy {
    /// Set when the team has a policy page, valid or not.
    pub version: Option<String>,
    pub enabled: bool,
    pub policy: Option<PolicyRules>,
    pub errors: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct PolicyRules {
    pub max_accept_mode: String,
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
    pub tags: Vec<String>,
    pub deleted_at: String,
    pub deleted_by_email: String,
}

#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
    server: String,
    token: String,
    /// Set for the desktop app's own sign-in: the prototype must not change
    /// anything with it.
    pub readonly: bool,
    /// The token was issued for this window, so signing out revokes it.
    temporary: bool,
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
            temporary: false,
        }
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// A short-lived session from a Google sign-in that ended with `code`.
    pub fn exchange(server: &str, code: &str, verifier: &str) -> Result<Self, ApiError> {
        Self::sign_in(
            server,
            "/auth/exchange",
            json!({ "code": code, "code_verifier": verifier }),
        )
    }

    fn sign_in(server: &str, path: &str, body: Value) -> Result<Self, ApiError> {
        #[derive(Deserialize)]
        struct Login {
            access_token: String,
        }
        let mut client = Self::new(server, String::new(), false);
        client.token = read::<Login>(client.agent.post(client.url(path)).send_json(body))?.access_token;
        Ok(client)
    }

    /// Whether the server has Google sign-in configured.
    pub fn google_enabled(server: &str) -> Result<bool, ApiError> {
        let client = Self::new(server, String::new(), true);
        let resp = client
            .agent
            .get(client.url("/auth/google/login"))
            .call()
            .map_err(|err| ApiError::Transport(format!("cannot reach the server: {err}")))?;
        Ok(resp.status().as_u16() != 404)
    }

    /// Trades an interactive session for a write token of this window, valid
    /// for a day and kept in memory only.
    pub fn into_window_token(self) -> Result<Self, ApiError> {
        let token = self.create_token("nanace desktop (GPUI prototype)", "write", 1)?;
        let mut client = Self::new(&self.server, token, false);
        client.temporary = true;
        Ok(client)
    }

    /// Ends the window's own token; other tokens are left alone.
    pub fn end(&self) {
        if self.temporary {
            self.revoke_token(&self.token);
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
        Self::sign_in(server, "/auth/dev-login", json!({ "email": email }))
    }

    /// Creates a personal access token; needs an interactive session.
    pub fn create_token(&self, name: &str, scope: &str, days: u32) -> Result<String, ApiError> {
        #[derive(Deserialize)]
        struct Created {
            token: String,
        }
        self.writable()?;
        let body = json!({ "name": name, "scope": scope, "expires_in_days": days });
        Ok(self.post::<Created>("/me/tokens", body)?.token)
    }

    /// Revokes every active token named `name`, with copies that were rotated
    /// since; needs an interactive session.
    pub fn revoke_tokens_named(&self, name: &str) -> Result<(), ApiError> {
        #[derive(Deserialize)]
        struct Token {
            id: String,
            name: String,
            revoked_at: Option<String>,
        }
        self.writable()?;
        for token in self.get::<Vec<Token>>("/me/tokens")? {
            if token.name == name && token.revoked_at.is_none() {
                self.remove(&format!("/me/tokens/{}", token.id))?;
            }
        }
        Ok(())
    }

    /// Revokes `token` with itself, as well as it can.
    pub fn revoke_token(&self, token: &str) {
        let other = Self::new(&self.server, token.to_owned(), false);
        let _ = other.remove("/me/tokens/current");
    }

    /// Replaces `token`. `None` means it is no longer valid.
    pub fn rotate_token(&self, token: &str) -> Result<Option<String>, ApiError> {
        #[derive(Deserialize)]
        struct Rotated {
            token: String,
        }
        let other = Self::new(&self.server, token.to_owned(), false);
        match other.post::<Rotated>("/me/tokens/current/rotate", Value::Null) {
            Ok(rotated) => Ok(Some(rotated.token)),
            Err(ApiError::Status(401 | 409, _)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Erases the account of `user_id`, if this fresh interactive session is
    /// theirs: a Google sign-in could have picked another account.
    pub fn delete_account(&self, user_id: &str) -> Result<(), ApiError> {
        if self.get::<Me>("/me")?.user_id != user_id {
            return Err(ApiError::Transport(
                "You signed in as a different account than the one this window uses; nothing was deleted.".into(),
            ));
        }
        self.change("DELETE", "/me", None)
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
    pub fn writable(&self) -> Result<(), ApiError> {
        if self.readonly {
            return Err(ApiError::Transport(
                "this window only reads your data; sign out and sign in here to change things".into(),
            ));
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
                    slug: m.org_slug,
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
        let all_teams: Vec<Team> = self.get(&format!("/orgs/{}/teams", current.id))?;
        for team in all_teams.clone() {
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
            user_id: me.user_id,
            email: me.email,
            orgs,
            org: current,
            teams,
            all_teams,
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

    pub fn create(&self, org: &str, team: &str, title: &str, content: &str, tags: &[String]) -> Result<Page, ApiError> {
        self.writable()?;
        self.post(
            &format!("/orgs/{org}/teams/{team}/contexts"),
            json!({ "title": title, "content": content, "tags": tags }),
        )
    }

    pub fn members(&self, org: &str, team: &str) -> Result<Vec<Member>, ApiError> {
        self.get(&format!("/orgs/{org}/teams/{team}/members"))
    }

    /// Adds a member or changes their role.
    pub fn put_member(&self, org: &str, team: &str, email: &str, role: &str) -> Result<(), ApiError> {
        let body = json!({ "email": email, "role": role });
        self.change("PUT", &format!("/orgs/{org}/teams/{team}/members"), Some(body))
    }

    pub fn remove_member(&self, org: &str, team: &str, user: &str) -> Result<(), ApiError> {
        self.change("DELETE", &format!("/orgs/{org}/teams/{team}/members/{user}"), None)
    }

    pub fn org_members(&self, org: &str) -> Result<Vec<OrgMember>, ApiError> {
        self.get(&format!("/orgs/{org}/members"))
    }

    pub fn set_org_role(&self, org: &str, user: &str, role: &str) -> Result<(), ApiError> {
        let body = json!({ "role": role });
        self.change("PUT", &format!("/orgs/{org}/members/{user}"), Some(body))
    }

    pub fn remove_org_member(&self, org: &str, user: &str) -> Result<(), ApiError> {
        self.change("DELETE", &format!("/orgs/{org}/members/{user}"), None)
    }

    pub fn create_team(&self, org: &str, slug: &str, name: &str) -> Result<Team, ApiError> {
        self.writable()?;
        self.post(&format!("/orgs/{org}/teams"), json!({ "slug": slug, "name": name }))
    }

    pub fn rename_org(&self, org: &str, name: &str) -> Result<(), ApiError> {
        self.change("PATCH", &format!("/orgs/{org}"), Some(json!({ "name": name })))
    }

    /// Deletes the organization with everything in it; `confirm` is its slug.
    pub fn delete_org(&self, org: &str, confirm: &str) -> Result<(), ApiError> {
        self.change("DELETE", &format!("/orgs/{org}"), Some(json!({ "confirm": confirm })))
    }

    /// Newest first; `before` is the id of the last entry already shown.
    pub fn audit_logs(&self, org: &str, limit: usize, before: Option<i64>) -> Result<Vec<AuditEntry>, ApiError> {
        let before = before.map(|id| format!("&before_id={id}")).unwrap_or_default();
        self.get(&format!("/orgs/{org}/audit-logs?limit={limit}{before}"))
    }

    pub fn p2p_policy(&self, org: &str, team: &str) -> Result<TeamPolicy, ApiError> {
        self.get(&format!("/orgs/{org}/teams/{team}/p2p/policy"))
    }

    /// Title and content of a new team policy page.
    pub fn p2p_policy_template(&self) -> Result<(String, String), ApiError> {
        #[derive(Deserialize)]
        struct Template {
            title: String,
            content: String,
        }
        self.get::<Template>("/p2p/policy-template")
            .map(|t| (t.title, t.content))
    }

    /// The network node P2P daemons of this server use, if it has one.
    pub fn p2p_bootstrap(&self) -> Result<Option<String>, ApiError> {
        #[derive(Deserialize)]
        struct Config {
            bootstrap: Option<String>,
        }
        Ok(self.get::<Config>("/p2p/config")?.bootstrap)
    }

    /// A change whose answer carries nothing of interest.
    fn change(&self, method: &str, path: &str, body: Option<Value>) -> Result<(), ApiError> {
        self.writable()?;
        let (url, bearer) = (self.url(path), self.bearer());
        let body = body.unwrap_or(Value::Null);
        check(match method {
            "PUT" => self.agent.put(url).header("Authorization", bearer).send_json(body),
            "PATCH" => self.agent.patch(url).header("Authorization", bearer).send_json(body),
            _ if body.is_null() => self.agent.delete(url).header("Authorization", bearer).call(),
            _ => self
                .agent
                .delete(url)
                .header("Authorization", bearer)
                .force_send_body()
                .send_json(body),
        })
        .map(|_| ())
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

    /// Saves an edit of `base`, unless the page changed on the server since.
    pub fn save(&self, org: &str, base: &Page, edit: &Edit) -> Result<Page, ApiError> {
        self.writable()?;
        read(
            self.agent
                .put(self.url(&format!("/orgs/{org}/contexts/{}", base.id)))
                .header("Authorization", self.bearer())
                .send_json(json!({
                    "title": edit.title,
                    "content": edit.content,
                    "tags": edit.tags,
                    "base_updated_at": base.updated_at,
                })),
        )
        .map_err(|err| match err {
            ApiError::Status(409, _) => ApiError::Conflict,
            err => err,
        })
    }
}

/// What the user changed about a page.
pub struct Edit {
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
}

type Response = ureq::http::Response<ureq::Body>;

fn check(resp: Result<Response, ureq::Error>) -> Result<Response, ApiError> {
    let mut resp = resp.map_err(|err| ApiError::Transport(format!("cannot reach the server: {err}")))?;
    let status = resp.status().as_u16();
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
