//! Members of a teamspace and of the whole workspace.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::api::{Member, OrgMember, Team};
use crate::dialog::{Dialog, Form, avatar, choice, hint, two_lines};
use crate::icon_button;
use crate::ui::palette;

/// Role names on the server and what the app calls them. Agents are service
/// accounts: they create pages and edit only their own.
const TEAM_ROLES: [(&str, &str); 4] = [
    ("reader", "Reader"),
    ("agent", "Agent"),
    ("writer", "Editor"),
    ("admin", "Owner"),
];
const ORG_ROLES: [(&str, &str); 2] = [("member", "Member"), ("admin", "Workspace admin")];
const WRITER: usize = 2;

fn labels(roles: &[(&str, &'static str)]) -> Vec<SharedString> {
    roles.iter().map(|(_, label)| (*label).into()).collect()
}

fn position(roles: &[(&str, &str)], role: &str) -> usize {
    // An unknown role has no label rather than a wrong one.
    roles.iter().position(|(name, _)| *name == role).unwrap_or(usize::MAX)
}

pub struct TeamMembers {
    form: Form,
    team: Team,
    members: Option<Vec<Member>>,
    email: Entity<InputState>,
    /// Role of the next person invited, an index into `TEAM_ROLES`.
    role: usize,
    _subscription: Subscription,
}

impl Dialog for TeamMembers {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl TeamMembers {
    pub fn new(form: Form, team: Team, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("Email address"));
        let subscription = cx.subscribe_in(&email, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.invite(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let mut this = Self {
            form,
            team,
            members: None,
            email,
            role: WRITER,
            _subscription: subscription,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let team = self.team.id.clone();
        self.load(
            cx,
            move |s| s.client.members(s.org(), &team),
            |this, members, _| this.members = Some(members),
        );
    }

    fn put(&mut self, email: String, role: usize, cx: &mut Context<Self>) {
        let team = self.team.id.clone();
        self.run(
            cx,
            move |s| s.client.put_member(s.org(), &team, &email, TEAM_ROLES[role].0),
            |this, (), cx| {
                this.reload(cx);
                this.form.refresh(cx);
            },
        );
    }

    fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_owned();
        if !email.contains('@') || self.form.busy() {
            return;
        }
        self.email.update(cx, |input, cx| input.set_value("", window, cx));
        self.put(email, self.role, cx);
    }

    fn remove(&mut self, user: String, cx: &mut Context<Self>) {
        let team = self.team.id.clone();
        self.run(
            cx,
            move |s| s.client.remove_member(s.org(), &team, &user),
            |this, (), cx| {
                this.reload(cx);
                this.form.refresh(cx);
            },
        );
    }
}

impl Render for TeamMembers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let manage = self.form.session.ws.org.admin || self.team.my_role.as_deref() == Some("admin");
        let busy = self.form.busy();
        let rows: Vec<AnyElement> = self
            .members
            .iter()
            .flatten()
            .enumerate()
            .map(|(ix, m)| {
                let (email, user) = (m.email.clone(), m.user_id.clone());
                let name = m.display_name.clone().unwrap_or_else(|| m.email.clone());
                let second = m.display_name.as_ref().map(|_| m.email.clone()).unwrap_or_default();
                h_flex()
                    .min_h(px(40.))
                    .px_1()
                    .gap_3()
                    .rounded(px(6.))
                    .hover(|s| s.bg(colors.hover))
                    .child(avatar(&name, cx))
                    .child(two_lines(name, second, cx))
                    .child(choice(
                        ("role", ix),
                        labels(&TEAM_ROLES),
                        position(&TEAM_ROLES, &m.role),
                        !manage || busy,
                        cx.listener(move |this, role: &usize, _, cx| this.put(email.clone(), *role, cx)),
                    ))
                    .when(manage, |el| {
                        el.child(
                            icon_button(("remove", ix), IconName::Trash)
                                .disabled(busy)
                                .tooltip("Remove from teamspace")
                                .on_click(cx.listener(move |this, _, _, cx| this.remove(user.clone(), cx))),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_2()
            .when(manage, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.email)))
                        .child(choice(
                            "invite-role",
                            labels(&TEAM_ROLES),
                            self.role,
                            busy,
                            cx.listener(|this, role: &usize, _, cx| {
                                this.role = *role;
                                cx.notify();
                            }),
                        ))
                        .child(
                            Button::new("invite")
                                .primary()
                                .label("Invite")
                                .disabled(busy || !self.email.read(cx).value().contains('@'))
                                .on_click(cx.listener(|this, _, window, cx| this.invite(window, cx))),
                        ),
                )
            })
            .children(self.form.render_error(cx))
            .when(self.members.is_none() && self.form.error.is_none(), |el| {
                el.child(hint("Loading…", cx))
            })
            .child(
                v_flex()
                    .id("members")
                    .max_h(px(400.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(!manage, |el| {
                el.child(hint("Only teamspace admins can change members.", cx))
            })
    }
}

/// Everyone in the workspace. Organization admins only.
pub struct OrgMembers {
    form: Form,
    members: Option<Vec<OrgMember>>,
    /// Asked about before they are removed.
    confirm: Option<OrgMember>,
}

impl Dialog for OrgMembers {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl OrgMembers {
    pub fn new(form: Form, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            form,
            members: None,
            confirm: None,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(
            cx,
            |s| s.client.org_members(s.org()),
            |this, members, _| this.members = Some(members),
        );
    }

    fn set_role(&mut self, user: String, role: usize, cx: &mut Context<Self>) {
        self.run(
            cx,
            move |s| s.client.set_org_role(s.org(), &user, ORG_ROLES[role].0),
            |this, (), cx| {
                this.reload(cx);
                // Demoting yourself takes away the admin views.
                this.form.refresh(cx);
            },
        );
    }

    fn remove(&mut self, user: String, cx: &mut Context<Self>) {
        self.confirm = None;
        self.run(
            cx,
            move |s| s.client.remove_org_member(s.org(), &user),
            |this, (), cx| this.reload(cx),
        );
    }
}

impl Render for OrgMembers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let ws = &self.form.session.ws;
        let busy = self.form.busy();
        let rows: Vec<AnyElement> = self
            .members
            .iter()
            .flatten()
            .enumerate()
            .map(|(ix, m)| {
                let (asked, user) = (m.clone(), m.user_id.clone());
                let me = m.user_id == ws.user_id;
                let name = m.display_name.clone().unwrap_or_else(|| m.email.clone());
                let teams = if m.teams.is_empty() {
                    "No teamspaces".to_owned()
                } else {
                    m.teams.join(", ")
                };
                let second = match m.display_name {
                    Some(_) => format!("{} · {teams}", m.email),
                    None => teams,
                };
                let shown = if me { format!("{name} (you)") } else { name.clone() };
                h_flex()
                    .min_h(px(44.))
                    .px_1()
                    .gap_3()
                    .rounded(px(6.))
                    .hover(|s| s.bg(colors.hover))
                    .child(avatar(&name, cx))
                    .child(two_lines(shown, second, cx))
                    .child(choice(
                        ("org-role", ix),
                        labels(&ORG_ROLES),
                        position(&ORG_ROLES, &m.role),
                        busy,
                        cx.listener(move |this, role: &usize, _, cx| this.set_role(user.clone(), *role, cx)),
                    ))
                    .when(!me, |el| {
                        el.child(
                            icon_button(("remove-org", ix), IconName::Trash)
                                .disabled(busy)
                                .tooltip("Remove from workspace")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm = Some(asked.clone());
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let confirm = self.confirm.clone().map(|m| {
            let user = m.user_id.clone();
            v_flex()
                .p_3()
                .gap_3()
                .rounded(px(8.))
                .border_1()
                .border_color(colors.danger.opacity(0.4))
                .child(format!(
                    "Remove from workspace? {} will lose access to {} and every teamspace in it.",
                    m.email, ws.org.name
                ))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("keep")
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("remove-now")
                                .danger()
                                .label("Remove")
                                .on_click(cx.listener(move |this, _, _, cx| this.remove(user.clone(), cx))),
                        ),
                )
        });
        v_flex()
            .gap_2()
            .child(hint(
                "Removing someone from the workspace removes them from every teamspace; their access ends immediately.",
                cx,
            ))
            .children(self.form.render_error(cx))
            .children(confirm)
            .when(self.members.is_none() && self.form.error.is_none(), |el| {
                el.child(hint("Loading…", cx))
            })
            .child(
                v_flex()
                    .id("org-members")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .children(rows),
            )
    }
}
