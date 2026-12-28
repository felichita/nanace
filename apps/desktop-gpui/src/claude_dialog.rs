//! "Connect to Claude": gives Claude Code and Claude Desktop access.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::claude::{ClaudeStatus, Target, TargetStatus};
use crate::dialog::{Dialog, Form, choice, hint, note};
use crate::ui::{icon, palette, relative_time};
use crate::{connect, signin};

struct App {
    target: Target,
    name: &'static str,
    icon: IconName,
    missing: &'static str,
    after: &'static str,
}

const APPS: [App; 2] = [
    App {
        target: Target::Code,
        name: "Claude Code",
        icon: IconName::Terminal,
        missing: "The claude CLI was not found. Install Claude Code first.",
        after: "Start a new Claude Code session to use it.",
    },
    App {
        target: Target::Desktop,
        name: "Claude Desktop",
        icon: IconName::Monitor,
        missing: "Claude Desktop is not installed; the setting is saved for when you install it.",
        after: "Restart Claude Desktop to use it.",
    },
];

pub struct ClaudeDialog {
    form: Form,
    status: Option<ClaudeStatus>,
    chosen: [bool; 2],
    /// Index of the workspace Claude searches by default.
    org: usize,
    allow_writes: bool,
    /// Apps connected just now.
    done: [bool; 2],
}

impl Dialog for ClaudeDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

/// Claude Desktop can be set up before it is installed.
fn usable(app: &App, status: &TargetStatus) -> bool {
    app.target == Target::Desktop || status.installed
}

fn of(status: &ClaudeStatus, target: Target) -> &TargetStatus {
    match target {
        Target::Code => &status.code,
        Target::Desktop => &status.desktop,
    }
}

impl ClaudeDialog {
    pub fn new(form: Form, cx: &mut Context<Self>) -> Self {
        let ws = &form.session.ws;
        let org = ws.orgs.iter().position(|o| o.id == ws.org.id).unwrap_or(0);
        let mut this = Self {
            form,
            status: None,
            chosen: [false; 2],
            org,
            allow_writes: false,
            done: [false; 2],
        };
        this.load(
            cx,
            |_| Ok(connect::status()),
            |this, status, _| {
                this.chosen = APPS.each_ref().map(|app| {
                    let status = of(&status, app.target);
                    usable(app, status) && !status.connected
                });
                this.status = Some(status);
            },
        );
        this
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let session = self.form.session.clone();
        let (Some(org), Ok(p2p)) = (
            session.ws.orgs.get(self.org).map(|o| o.id.clone()),
            self.form.desktop.read_with(cx, |desktop, _| desktop.p2p.clone()),
        ) else {
            return;
        };
        let (chosen, writes) = (self.chosen, self.allow_writes);
        self.done = [false; 2];
        let task = cx.spawn(async move |_, cx| {
            // Checked before the user is sent to the browser.
            session.client.writable().map_err(|err| err.to_string())?;
            let server = session.client.server().to_owned();
            let fresh = signin::interactive(server, session.ws.email.clone(), cx).await?;
            cx.background_executor()
                .spawn(async move {
                    let targets: Vec<Target> = APPS
                        .iter()
                        .zip(chosen)
                        .filter_map(|(app, on)| on.then_some(app.target))
                        .collect();
                    connect::connect(&fresh, &targets, &org, writes, &p2p)
                })
                .await
        });
        self.run_task(cx, task, move |this, status, _| {
            this.status = Some(status);
            this.done = chosen;
            this.chosen = [false; 2];
        });
    }

    fn disconnect(&mut self, target: Target, cx: &mut Context<Self>) {
        let client = self.form.session.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { connect::disconnect(&client, target) });
        self.done = [false; 2];
        self.run_task(cx, task, |this, status, _| this.status = Some(status));
    }

    fn render_app(&self, ix: usize, status: &TargetStatus, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let app = &APPS[ix];
        let (on, usable, busy) = (self.chosen[ix], usable(app, status), self.form.busy());
        let state = if status.connected {
            let elsewhere = status
                .api_url
                .as_deref()
                .filter(|url| *url != self.form.session.client.server());
            let mut text = match elsewhere {
                Some(url) => format!("Connected to {url}"),
                None => "Connected".to_owned(),
            };
            text += if status.writes { " · can edit" } else { " · read-only" };
            let renewed = status
                .rotated_at
                .and_then(|at| jiff::Timestamp::from_second(i64::try_from(at).ok()?).ok());
            if let Some(at) = renewed {
                text += &format!(" · token renewed {}", relative_time(&at.to_string()));
            }
            text
        } else {
            "Not connected".to_owned()
        };
        h_flex()
            .id(app.name)
            .gap_3()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(if on { colors.accent } else { colors.line })
            .when(usable, |el| el.hover(|s| s.bg(colors.hover)))
            .when(!usable, |el| el.opacity(0.6))
            .child(
                Checkbox::new(("target", ix))
                    .checked(on)
                    .disabled(!usable || busy)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        this.chosen[ix] = *on;
                        cx.notify();
                    })),
            )
            .child(icon(app.icon, 18., colors.ink_2))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(app.name))
                    .child(hint(state, cx))
                    .when(!status.installed, |el| el.child(hint(app.missing, cx))),
            )
            .when(status.connected, |el| {
                let target = app.target;
                el.child(
                    Button::new(("disconnect", ix))
                        .ghost()
                        .small()
                        .label("Disconnect")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.disconnect(target, cx))),
                )
            })
            .into_any_element()
    }
}

impl Render for ClaudeDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let busy = self.form.busy();
        let session = self.form.session.clone();
        let done = self.done.contains(&true);
        let after: Vec<&str> = APPS
            .iter()
            .zip(self.done)
            .filter_map(|(app, done)| done.then_some(app.after))
            .collect();
        let ready = self.status.as_ref().is_some_and(|s| s.mcp_binary.is_some());
        let apps: Vec<AnyElement> = match &self.status {
            Some(status) => (0..APPS.len())
                .map(|ix| self.render_app(ix, of(status, APPS[ix].target), cx))
                .collect(),
            None => Vec::new(),
        };
        v_flex()
            .gap_3()
            .child(div().text_color(colors.ink_2).child(
                "Claude can search and read the pages of a workspace through MCP, from any project or chat. By default \
                 it is read-only; you can also let Claude save notes.",
            ))
            .when(self.status.is_some() && !ready, |el| {
                el.child(note(
                    "The MCP server was not found next to this program or in the installed app.",
                    true,
                    cx,
                ))
            })
            .children(apps)
            .when(session.ws.orgs.len() > 1, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .text_color(colors.ink_2)
                        .child("Workspace Claude searches by default")
                        .child(choice(
                            "claude-org",
                            session.ws.orgs.iter().map(|o| o.name.clone().into()).collect(),
                            self.org,
                            busy,
                            cx.listener(|this, org: &usize, _, cx| {
                                this.org = *org;
                                cx.notify();
                            }),
                        )),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.line)
                    .child(
                        Checkbox::new("allow-writes")
                            .label("Allow Claude to create and edit pages")
                            .checked(self.allow_writes)
                            .disabled(busy)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.allow_writes = *on;
                                cx.notify();
                            })),
                    )
                    .child(hint(
                        "Claude writes as you, only in teamspaces where you can edit, and can never delete pages. Every \
                         change is in the audit log.",
                        cx,
                    )),
            )
            .child(hint(
                format!(
                    "Each app gets its own access token, stored in a file only you can read. The installed nanace app \
                     renews it every 7 days; an unused token expires after 30 days. Connecting asks you to sign in once \
                     and revokes earlier tokens. The server is {}.",
                    session.client.server()
                ),
                cx,
            ))
            .children(self.form.render_error(cx))
            .when(done, |el| {
                el.child(note(format!("Connected. {}", after.join(" ")), false, cx))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(busy, |el| {
                        el.child(hint("Working; confirm in the browser if it opens…", cx).mr_auto())
                    })
                    .child(
                        Button::new("close-claude")
                            .label(if done { "Done" } else { "Cancel" })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.form.close(cx))),
                    )
                    .child(
                        Button::new("connect")
                            .primary()
                            .label("Connect")
                            .disabled(busy || !ready || !self.chosen.contains(&true))
                            .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
            )
    }
}
