//! Workspace settings, the audit log, and deleting the account.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use serde_json::Value;

use crate::api::{AuditEntry, Team};
use crate::dialog::{Dialog, Form, hint};
use crate::members::{OrgMembers, TeamMembers};
use crate::ui::{icon, palette, relative_time, team_icon};
use crate::{connect, signin};

const AUDIT_PAGE: usize = 100;

/// An id for the server from a name: `Core Team` -> `core-team`.
fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(40);
    let slug = slug.trim_end_matches('-');
    if slug.len() >= 2 {
        return slug.to_owned();
    }
    // Names in other scripts leave nothing to build an id from.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{}-{:x}", if slug.is_empty() { "ws" } else { slug }, unique & 0xff_ffff)
}

/// The plain values of an audit entry's details on one line.
fn details(value: &Value) -> String {
    let parts: Vec<String> = value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| match value {
            Value::Null | Value::Object(_) | Value::Array(_) => None,
            Value::String(text) => Some(format!("{key}: {text}")),
            other => Some(format!("{key}: {other}")),
        })
        .collect();
    parts.join(" · ")
}

enum Section {
    General,
    Members(Entity<OrgMembers>),
    Audit,
    Team(String, Entity<TeamMembers>),
}

pub struct SettingsDialog {
    form: Form,
    section: Section,
    name: Entity<InputState>,
    /// The slug, typed to confirm deleting the workspace.
    confirm: Entity<InputState>,
    new_team: Entity<InputState>,
    saved: bool,
    audit: Vec<AuditEntry>,
    more_audit: bool,
    filter: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Dialog for SettingsDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl SettingsDialog {
    pub fn new(form: Form, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let org = form.session.ws.org.clone();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(org.name));
        let confirm = cx.new(|cx| InputState::new(window, cx).placeholder(org.slug));
        let new_team = cx.new(|cx| InputState::new(window, cx).placeholder("New teamspace"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by action or person"));
        let mut subscriptions: Vec<Subscription> = [&name, &confirm, &filter]
            .into_iter()
            .map(|input| cx.observe(input, |_, _, cx| cx.notify()))
            .collect();
        subscriptions.push(cx.observe(&new_team, |_, _, cx| cx.notify()));
        subscriptions.push(
            cx.subscribe_in(&new_team, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_team(window, cx);
                }
            }),
        );
        Self {
            form,
            section: Section::General,
            name,
            confirm,
            new_team,
            saved: false,
            audit: Vec::new(),
            more_audit: false,
            filter,
            _subscriptions: subscriptions,
        }
    }

    fn show_team(&mut self, team: Team, window: &mut Window, cx: &mut Context<Self>) {
        let Some(desktop) = self.form.desktop.upgrade() else {
            return;
        };
        let (id, session) = (team.id.clone(), self.form.session.clone());
        let view = cx.new(|cx| {
            let form = Form::new(&desktop, session, cx);
            TeamMembers::new(form, team, window, cx)
        });
        self.show(Section::Team(id, view), cx);
    }

    fn show_members(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.form.desktop.upgrade() else {
            return;
        };
        let session = self.form.session.clone();
        let view = cx.new(|cx| {
            let form = Form::new(&desktop, session, cx);
            OrgMembers::new(form, cx)
        });
        self.show(Section::Members(view), cx);
    }

    fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        self.form.error = None;
        self.saved = false;
        cx.notify();
    }

    fn load_audit(&mut self, cx: &mut Context<Self>) {
        let before = self.audit.last().map(|entry| entry.id);
        self.load(
            cx,
            move |s| s.client.audit_logs(s.org(), AUDIT_PAGE, before),
            move |this, entries, _| {
                // The section may have been opened twice meanwhile.
                if this.audit.last().map(|entry| entry.id) == before {
                    this.more_audit = entries.len() == AUDIT_PAGE;
                    this.audit.extend(entries);
                }
            },
        );
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        self.saved = false;
        self.run(
            cx,
            move |s| s.client.rename_org(s.org(), &name),
            |this, (), cx| {
                this.saved = true;
                this.form.refresh(cx);
            },
        );
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let confirm = self.confirm.read(cx).value().trim().to_owned();
        self.run(
            cx,
            move |s| s.client.delete_org(s.org(), &confirm),
            |this, (), cx| {
                this.form.desktop.update(cx, |desktop, cx| desktop.org_deleted(cx)).ok();
            },
        );
    }

    fn create_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_team.read(cx).value().trim().to_owned();
        if name.is_empty() || self.form.busy() {
            return;
        }
        self.new_team.update(cx, |input, cx| input.set_value("", window, cx));
        self.run(
            cx,
            move |s| s.client.create_team(s.org(), &slugify(&name), &name),
            |this, _, cx| this.form.refresh(cx),
        );
    }

    fn render_general(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let org = &self.form.session.ws.org;
        let busy = self.form.busy();
        let name = self.name.read(cx).value().trim().to_owned();
        let confirmed = self.confirm.read(cx).value().trim() == org.slug;
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(hint("Workspace name", cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.name)))
                            .child(
                                Button::new("rename")
                                    .label("Save")
                                    .disabled(busy || name.is_empty() || name == org.name)
                                    .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                            ),
                    )
                    .when(self.saved, |el| el.child(hint("Saved.", cx))),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.danger.opacity(0.3))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.danger)
                            .child("Delete workspace"),
                    )
                    .child(hint(
                        format!(
                            "Deletes every teamspace, page, link and the audit history of {}, for everyone. This cannot \
                             be undone. Type {} to confirm.",
                            org.name, org.slug
                        ),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.confirm)))
                            .child(
                                Button::new("delete-workspace")
                                    .danger()
                                    .label("Delete")
                                    .disabled(busy || !confirmed)
                                    .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                            ),
                    ),
            )
    }

    fn render_audit(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let rows: Vec<Div> = self
            .audit
            .iter()
            .filter(|e| {
                let actor = e.actor_email.as_deref().unwrap_or("system");
                e.action.contains(&filter) || actor.to_lowercase().contains(&filter)
            })
            .map(|e| {
                let details = details(&e.details);
                h_flex()
                    .items_start()
                    .gap_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(colors.line)
                    .text_size(px(13.))
                    .child(
                        div()
                            .w(px(72.))
                            .flex_none()
                            .text_color(colors.ink_3)
                            .child(relative_time(&e.created_at)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(e.action.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(colors.ink_2)
                                            .child(e.actor_email.clone().unwrap_or_else(|| "System".to_owned())),
                                    ),
                            )
                            .when(!details.is_empty(), |el| el.child(hint(details, cx).truncate())),
                    )
            })
            .collect();
        let empty = rows.is_empty();
        v_flex()
            .gap_3()
            .child(Input::new(&self.filter))
            .child(
                v_flex()
                    .id("audit")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |el| el.child(hint("No entries.", cx))),
            )
            .when(self.more_audit, |el| {
                el.child(
                    Button::new("older")
                        .label("Load older entries")
                        .on_click(cx.listener(|this, _, _, cx| this.load_audit(cx))),
                )
            })
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let session = self.form.session.clone();
        let row = |id: SharedString, active: bool| {
            h_flex()
                .id(id)
                .h(px(32.))
                .px_2()
                .gap_2()
                .rounded(px(6.))
                .when(active, |el| el.bg(colors.active))
                .when(!active, |el| el.hover(|s| s.bg(colors.hover)))
        };
        let teams: Vec<AnyElement> = session
            .ws
            .all_teams
            .iter()
            .map(|team| {
                let active = matches!(&self.section, Section::Team(id, _) if *id == team.id);
                let target = team.clone();
                row(team.id.clone().into(), active)
                    .child(team_icon(&team.id, &team.name, 18.))
                    .child(div().flex_1().min_w_0().truncate().child(team.name.clone()))
                    .when(team.my_role.is_none(), |el| el.child(hint("not a member", cx)))
                    .on_click(cx.listener(move |this, _, window, cx| this.show_team(target.clone(), window, cx)))
                    .into_any_element()
            })
            .collect();
        let fixed =
            |id: &'static str, name, active| row(id.into(), active).child(icon(name, 16., colors.ink_2)).child(id);
        let sections = v_flex()
            .w(px(220.))
            .flex_none()
            .gap(px(1.))
            .child(
                fixed("General", IconName::Settings2, matches!(self.section, Section::General))
                    .on_click(cx.listener(|this, _, _, cx| this.show(Section::General, cx))),
            )
            .child(
                fixed(
                    "Workspace members",
                    IconName::Users,
                    matches!(self.section, Section::Members(_)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_members(cx))),
            )
            .child(
                fixed(
                    "Audit log",
                    IconName::ScrollText,
                    matches!(self.section, Section::Audit),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.audit.clear();
                    this.show(Section::Audit, cx);
                    this.load_audit(cx);
                })),
            )
            .child(div().my_2().h(px(1.)).bg(colors.line))
            .child(v_flex().id("teams").max_h(px(280.)).overflow_y_scroll().children(teams))
            .child(
                v_flex()
                    .mt_3()
                    .pt_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(colors.line)
                    .child(Input::new(&self.new_team))
                    .child(
                        Button::new("create-team")
                            .label("Create teamspace")
                            .disabled(self.form.busy() || self.new_team.read(cx).value().trim().is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.create_team(window, cx))),
                    ),
            );
        let content = match &self.section {
            Section::General => self.render_general(cx).into_any_element(),
            Section::Members(view) => view.clone().into_any_element(),
            Section::Audit => self.render_audit(cx).into_any_element(),
            Section::Team(_, view) => view.clone().into_any_element(),
        };
        h_flex().items_start().gap_4().child(sections).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_3()
                .children(self.form.render_error(cx))
                .child(content),
        )
    }
}

/// Erases the user's account everywhere. Needs a fresh sign-in.
pub struct DeleteAccount {
    form: Form,
    confirm: Entity<InputState>,
    _subscription: Subscription,
}

impl Dialog for DeleteAccount {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl DeleteAccount {
    pub fn new(form: Form, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email = form.session.ws.email.clone();
        let confirm = cx.new(|cx| InputState::new(window, cx).placeholder(email));
        Self {
            form,
            _subscription: cx.observe(&confirm, |_, _, cx| cx.notify()),
            confirm,
        }
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let session = self.form.session.clone();
        let task = cx.spawn(async move |_, cx| {
            // Checked before the user is sent to the browser.
            session.client.writable().map_err(|err| err.to_string())?;
            let server = session.client.server().to_owned();
            let fresh = signin::interactive(server, session.ws.email.clone(), cx).await?;
            cx.background_executor()
                .spawn(async move {
                    fresh
                        .delete_account(&session.ws.user_id)
                        .map_err(|err| err.to_string())?;
                    // Its tokens are gone, so Claude's entries are dead.
                    connect::forget(session.client.server());
                    Ok(())
                })
                .await
        });
        self.run_task(cx, task, |this, (), cx| {
            this.form
                .desktop
                .update(cx, |desktop, cx| desktop.account_deleted(cx))
                .ok();
        });
    }
}

impl Render for DeleteAccount {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let email = self.form.session.ws.email.clone();
        let confirmed = self.confirm.read(cx).value().trim().eq_ignore_ascii_case(&email);
        let busy = self.form.busy();
        v_flex()
            .gap_3()
            .text_color(colors.ink_2)
            .child(format!("This permanently erases {email} from this nanace server:"))
            .child(
                v_flex()
                    .gap_1()
                    .pl_3()
                    .child("• you leave every workspace and teamspace, and your tokens and Claude connections stop working;")
                    .child("• workspaces where you are the only member are deleted with their pages;")
                    .child("• pages you wrote in shared teamspaces stay there, attributed to a deleted user."),
            )
            .child(
                "If you are the last admin of a workspace that has other members, make someone else an admin first. \
                 You will be asked to sign in again to confirm.",
            )
            .child(hint("Type your email to confirm", cx))
            .child(Input::new(&self.confirm))
            .children(self.form.render_error(cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(busy, |el| el.child(hint("Confirm your sign-in…", cx).mr_auto()))
                    .child(
                        Button::new("cancel")
                            .label("Cancel")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.form.close(cx))),
                    )
                    .child(
                        Button::new("delete-account")
                            .danger()
                            .label("Delete my account")
                            .disabled(busy || !confirmed)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{details, slugify};
    use serde_json::json;

    #[test]
    fn slugs_fit_the_server() {
        assert_eq!(slugify("  Core Team (EU) "), "core-team-eu");
        assert!(slugify(&"long name ".repeat(9)).len() <= 40);
        for name in ["Команда", "X", "!"] {
            let slug = slugify(name);
            assert!(slug.len() > 2, "{slug}");
            assert!(slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "{slug}");
        }
    }

    #[test]
    fn audit_details_are_one_line_of_plain_values() {
        let value = json!({ "a": "text", "b": 3, "c": null, "d": { "x": 1 }, "e": [1] });
        assert_eq!(details(&value), "a: text · b: 3");
        assert_eq!(details(&json!(null)), "");
    }
}
