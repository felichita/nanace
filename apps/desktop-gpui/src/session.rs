//! The signed-in user, the open organization, and what the user may do in it.

use std::sync::Arc;

use gpui_kit::{App, SharedString, Task};
use nanace_core::validate::is_protected_title;

use crate::api::{Client, PageSummary, Team, Workspace};

pub struct Session {
    pub client: Client,
    pub ws: Workspace,
}

impl Session {
    pub fn org(&self) -> &str {
        &self.ws.org.id
    }

    pub fn pages(&self) -> impl Iterator<Item = &PageSummary> {
        self.ws.teams.iter().flat_map(|(_, pages)| pages)
    }

    /// Runs a blocking `work` off the main thread.
    pub fn run<T: Send + 'static, E: Into<String>>(
        self: &Arc<Self>,
        cx: &App,
        work: impl FnOnce(&Self) -> Result<T, E> + Send + 'static,
    ) -> Task<Result<T, String>> {
        let session = self.clone();
        cx.background_executor()
            .spawn(async move { work(&session).map_err(Into::into) })
    }

    pub fn page(&self, id: &str) -> Option<&PageSummary> {
        self.pages().find(|p| p.id == id)
    }

    pub fn team(&self, id: &str) -> Option<&Team> {
        self.ws.teams.iter().map(|(team, _)| team).find(|t| t.id == id)
    }

    /// For duplicate titles, the most recent page wins.
    pub fn page_by_title(&self, title: &str) -> Option<String> {
        let title = title.trim().to_lowercase();
        self.pages()
            .filter(|p| p.title.to_lowercase() == title)
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
            .map(|p| p.id.clone())
    }

    fn role(&self, team_id: &str) -> Option<&str> {
        self.team(team_id)?.my_role.as_deref()
    }

    /// Whether the user's role lets them add and delete pages in the team.
    pub fn may_write(&self, team_id: &str) -> bool {
        matches!(self.role(team_id), Some("writer" | "admin"))
    }

    /// The teams the user can add pages to.
    pub fn writable_teams(&self) -> impl Iterator<Item = &Team> {
        let teams = self.ws.teams.iter().map(|(team, _)| team);
        teams.filter(|team| self.may_write(&team.id))
    }

    /// The same rule as the server: writers edit, only admins touch
    /// `Policy:` and `Wiki:` pages.
    pub fn may_change(&self, team_id: &str, title: &str) -> bool {
        self.may_write(team_id) && (!is_protected_title(title) || self.role(team_id) == Some("admin"))
    }

    /// Name of the team, if the user is in it.
    pub fn team_name(&self, id: &str) -> SharedString {
        self.team(id).map(|t| t.name.clone()).unwrap_or_default().into()
    }
}
