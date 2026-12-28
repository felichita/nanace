//! "Agents (P2P)": settings and activity of messaging between agents, and
//! the prompts that wait for the user's consent.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::api::{Team, TeamPolicy};
use crate::claude::now_secs;
use crate::dialog::{Dialog, Form, choice, frame, hint, note};
use crate::p2p::{Activity, Pending, Settings, State, WhoAmI};
use crate::ui::{icon, palette, team_icon};
use crate::{Desktop, signin};

const REFRESH: Duration = Duration::from_secs(5);
/// How often the window looks for requests that wait for the user.
const WATCH: Duration = Duration::from_secs(3);
const TRUST_HOURS: [u64; 3] = [1, 8, 24];
const TEN_YEARS: u64 = 10 * 365 * 86400;

const MODES: [(&str, &str); 4] = [
    ("off", "Do not accept requests"),
    ("ask", "Ask me every time"),
    ("trusted", "Accept from people I trust, ask for others"),
    ("team", "Accept from the whole team"),
];

fn mode_label(mode: &str) -> &'static str {
    MODES
        .iter()
        .find(|(name, _)| *name == mode)
        .map_or("Unknown", |(_, label)| label)
}

/// Modes a member may choose: everything up to what the team policy allows.
fn allowed_modes(max: Option<&str>) -> &'static [(&'static str, &'static str)] {
    let last = MODES.iter().position(|(name, _)| Some(*name) == max).unwrap_or(0);
    &MODES[..=last]
}

fn state_label(state: &str) -> &str {
    match state {
        "queued" => "waiting to be delivered",
        "delivered" => "delivered, no answer yet",
        "rejected" => "refused",
        "pending_consent" => "waiting for you",
        "inbox" => "with your agent",
        "pending_review" => "answer waiting for you",
        "answer_queued" => "answer being sent",
        other => other,
    }
}

fn time_left(deadline: u64, now: u64) -> String {
    let minutes = (deadline.saturating_sub(now) + 30) / 60;
    if minutes >= 120 {
        format!("{} hours", (minutes + 30) / 60)
    } else {
        format!("{minutes} min")
    }
}

/// What the dialog shows, loaded together.
struct Loaded {
    state: State,
    /// The daemon's side, while it runs.
    daemon: Option<(WhoAmI, Settings, Activity)>,
    policies: Vec<(String, TeamPolicy)>,
    /// Emails of members a team of the user trusts, by user id.
    people: Vec<(String, String)>,
}

pub struct P2pDialog {
    form: Form,
    loaded: Option<Loaded>,
    activity: bool,
    _refresh: Task<()>,
}

impl Dialog for P2pDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl P2pDialog {
    pub fn new(form: Form, cx: &mut Context<Self>) -> Self {
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this: &mut Self, cx| this.reload(cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(REFRESH).await;
            }
        });
        Self {
            form,
            loaded: None,
            activity: false,
            _refresh: refresh,
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Ok(p2p) = self.form.desktop.read_with(cx, |desktop, _| desktop.p2p.clone()) else {
            return;
        };
        let session = self.form.session.clone();
        let task = cx.background_executor().spawn(async move {
            let state = p2p.state(&session.client)?;
            let daemon = if state.running {
                Some((
                    p2p.call::<WhoAmI>("whoami", json!({}))?,
                    p2p.call::<Settings>("settings", json!({}))?,
                    p2p.call::<Activity>("activity", json!({}))?,
                ))
            } else {
                None
            };
            let mut policies = Vec::new();
            let mut people = Vec::new();
            if let Some((_, settings, _)) = &daemon {
                for (team, _) in &session.ws.teams {
                    let policy = session.client.p2p_policy(session.org(), &team.id);
                    policies.push((team.id.clone(), policy.map_err(|err| err.to_string())?));
                    let trusts = settings
                        .teams
                        .iter()
                        .any(|t| t.team_id == team.id && !t.trusted.is_empty());
                    if trusts {
                        let members = session.client.members(session.org(), &team.id).unwrap_or_default();
                        people.extend(members.into_iter().map(|m| (m.user_id, m.email)));
                    }
                }
            }
            Ok::<_, String>(Loaded {
                state,
                daemon,
                policies,
                people,
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(loaded) => this.loaded = Some(loaded),
                    // An error of an action the user took is worth more.
                    Err(err) if this.form.error.is_none() => this.form.error = Some(err.into()),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn enable(&mut self, cx: &mut Context<Self>) {
        let Ok(p2p) = self.form.desktop.read_with(cx, |desktop, _| desktop.p2p.clone()) else {
            return;
        };
        let session = self.form.session.clone();
        let task = cx.spawn(async move |_, cx| {
            // Checked before the user is sent to the browser.
            session.client.writable().map_err(|err| err.to_string())?;
            let server = session.client.server().to_owned();
            let fresh = signin::interactive(server, session.ws.email.clone(), cx).await?;
            cx.background_executor().spawn(async move { p2p.enable(&fresh) }).await
        });
        self.run_task(cx, task, |this, (), cx| this.changed(cx));
    }

    fn disable(&mut self, cx: &mut Context<Self>) {
        let Ok(p2p) = self.form.desktop.read_with(cx, |desktop, _| desktop.p2p.clone()) else {
            return;
        };
        let client = self.form.session.client.clone();
        let task = cx.background_executor().spawn(async move { p2p.disable(&client) });
        self.run_task(cx, task, |this, (), cx| this.changed(cx));
    }

    fn daemon(&mut self, method: &'static str, params: Value, cx: &mut Context<Self>) {
        let Ok(p2p) = self.form.desktop.read_with(cx, |desktop, _| desktop.p2p.clone()) else {
            return;
        };
        let task = cx
            .background_executor()
            .spawn(async move { p2p.call::<IgnoredAny>(method, params).map(|_| ()) });
        self.run_task(cx, task, |this, (), cx| this.changed(cx));
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        self.form.desktop.update(cx, |desktop, cx| desktop.watch_p2p(cx)).ok();
    }

    /// Only the owner turns P2P on for a team, with its policy page.
    fn create_policy(&mut self, team: String, cx: &mut Context<Self>) {
        self.run(
            cx,
            move |s| {
                let (title, content) = s.client.p2p_policy_template()?;
                s.client
                    .create(s.org(), &team, &title, &content, &["policy".to_owned()])
            },
            |this, _, cx| {
                this.form.refresh(cx);
                this.reload(cx);
            },
        );
    }

    fn render_team(
        &self,
        ix: usize,
        team: &Team,
        loaded: &Loaded,
        who: &WhoAmI,
        settings: &Settings,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let busy = self.form.busy();
        let policy = loaded
            .policies
            .iter()
            .find(|(id, _)| *id == team.id)
            .map(|(_, policy)| policy);
        let mine = settings.teams.iter().find(|t| t.team_id == team.id);
        let effective = who
            .teams
            .iter()
            .find(|t| t.team_id == team.id)
            .map(|t| t.effective_accept_mode.as_str());
        let owner = team.my_role.as_deref() == Some("admin");
        let on = policy.is_some_and(|p| p.enabled);
        let control = if on {
            let max = policy
                .and_then(|p| p.policy.as_ref())
                .map(|p| p.max_accept_mode.as_str());
            let modes = allowed_modes(max);
            let options = [SharedString::from("Not taking part")]
                .into_iter()
                .chain(modes.iter().map(|(_, label)| (*label).into()))
                .collect();
            let selected = mine.map_or(0, |m| {
                modes
                    .iter()
                    .position(|(name, _)| *name == m.accept_mode)
                    .map_or(usize::MAX, |ix| ix + 1)
            });
            let (team, org) = (team.id.clone(), self.form.session.org().to_owned());
            choice(
                ("p2p-team", ix),
                options,
                selected,
                busy,
                cx.listener(move |this, picked: &usize, _, cx| match picked.checked_sub(1) {
                    None => this.daemon("leave_team", json!({ "team_id": team }), cx),
                    Some(mode) => {
                        let params = json!({ "org_id": org, "team_id": team, "accept_mode": modes[mode].0 });
                        this.daemon("set_team", params, cx);
                    }
                }),
            )
        } else {
            hint("P2P is off in this team", cx).into_any_element()
        };
        let now = now_secs();
        let trusted: Vec<AnyElement> = mine
            .iter()
            .flat_map(|m| &m.trusted)
            .filter(|(_, until)| **until > now)
            .enumerate()
            .map(|(row, (user, until))| {
                let email = loaded.people.iter().find(|(id, _)| id == user);
                let mut text = email.map_or_else(|| "a teammate".to_owned(), |(_, email)| email.clone());
                // A far-future time means "until I remove them".
                if *until < now + TEN_YEARS {
                    text += &format!(" · {} left", time_left(*until, now));
                }
                let params = json!({ "team_id": team.id, "user_id": user, "trusted": false });
                h_flex()
                    .gap_1()
                    .pl_2()
                    .rounded(px(4.))
                    .bg(colors.chip)
                    .text_size(px(12.))
                    .child(text)
                    .child(
                        icon_button_small(ElementId::from(SharedString::from(format!("untrust-{ix}-{row}"))))
                            .tooltip("Stop trusting")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.daemon("set_trusted", params.clone(), cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_1p5()
            .px_3()
            .py_2()
            .rounded(px(8.))
            .border_1()
            .border_color(colors.line)
            .child(
                h_flex()
                    .gap_2()
                    .child(team_icon(&team.id, &team.name, 18.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(team.name.clone()),
                    )
                    .child(control),
            )
            .when_some(policy.filter(|p| !p.enabled), |el, policy| {
                let reason = policy
                    .errors
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "The team's policy turns P2P off.".to_owned());
                let team = team.id.clone();
                el.child(hint(reason, cx))
                    .when(owner && policy.version.is_none(), |el| {
                        el.child(
                            h_flex().child(
                                Button::new(("policy", ix))
                                    .small()
                                    .label("Create “Policy: P2P” from the template")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| this.create_policy(team.clone(), cx))),
                            ),
                        )
                    })
                    .when(!owner, |el| {
                        el.child(hint("Only the teamspace owner can change this.", cx))
                    })
            })
            .when_some(
                effective.filter(|mode| mine.is_some_and(|m| m.accept_mode != *mode)),
                |el, mode| el.child(hint(format!("In effect now: {}.", mode_label(mode).to_lowercase()), cx)),
            )
            .when(!trusted.is_empty(), |el| {
                el.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(hint("Trusted:", cx))
                        .children(trusted),
                )
            })
            .into_any_element()
    }

    fn render_activity(&self, activity: &Activity, cx: &App) -> Div {
        let colors = palette(cx);
        let connections: Vec<Div> = activity
            .connections
            .iter()
            .map(|c| {
                let how = if c.relayed { "through the relay" } else { "direct" };
                h_flex()
                    .gap_2()
                    .child(icon(IconName::Radio, 13., colors.ink_3))
                    .child(div().min_w_0().truncate().text_size(px(12.)).child(c.peer_id.clone()))
                    .child(hint(how, cx).flex_none())
            })
            .collect();
        let row = |out: bool, kind: &str, who: &str, state: String, trace: &str| {
            let arrow = if out {
                IconName::ArrowUpRight
            } else {
                IconName::ArrowDownLeft
            };
            h_flex()
                .gap_2()
                .text_size(px(13.))
                .child(icon(arrow, 13., colors.ink_3))
                .child(hint(kind.to_owned(), cx).w(px(48.)).flex_none())
                .child(div().flex_1().min_w_0().truncate().child(who.to_owned()))
                .child(div().text_color(colors.ink_2).child(state))
                .child(hint(trace.to_owned(), cx))
        };
        let sent = activity.outgoing.iter().map(|o| {
            let state = match &o.reason {
                Some(reason) => format!("{} ({reason})", state_label(&o.state)),
                None => state_label(&o.state).to_owned(),
            };
            row(true, &o.kind, &o.to_agent, state, &o.trace_id)
        });
        let received = activity.incoming.iter().map(|i| {
            let state = state_label(&i.state).to_owned();
            row(false, &i.kind, &i.from_email, state, &i.trace_id)
        });
        let exchanges: Vec<Div> = sent.chain(received).collect();
        v_flex()
            .gap_1()
            .child(hint("Connections", cx))
            .when(connections.is_empty(), |el| {
                el.child("Not connected to any peer right now.")
            })
            .children(connections)
            .child(hint("Recent exchanges (what happened, never what was said)", cx).mt_3())
            .when(exchanges.is_empty(), |el| {
                el.child("Nothing was sent or received in the last day.")
            })
            .children(exchanges)
    }
}

fn icon_button_small(id: ElementId) -> Button {
    crate::icon_button(id, IconName::X).xsmall()
}

impl Render for P2pDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let busy = self.form.busy();
        let body = v_flex()
            .gap_3()
            .child(div().text_color(colors.ink_2).child(
                "Lets Claude on this computer ask and answer questions with your teammates' agents. Messages go between \
                 the computers; nanace records who talked to whom, never what was said. Nothing is accepted unless this \
                 window is open and you allowed it.",
            ))
            .children(self.form.render_error(cx));
        let Some(loaded) = &self.loaded else {
            return body.when(self.form.error.is_none(), |el| el.child(hint("Loading…", cx)));
        };
        let state = &loaded.state;
        if !state.available {
            let text = "The P2P daemon was not found next to this program or in the installed app.";
            return body.child(note(text, true, cx));
        }
        if !state.node_configured {
            let text = "This server has no P2P network node, so P2P cannot be turned on. Ask its administrator.";
            return body.child(note(text, false, cx));
        }
        let about = match &loaded.daemon {
            Some((who, ..)) if state.enabled => {
                let peer: String = who.peer_id.chars().take(16).collect();
                format!("Peer {peer}… · {} agent session(s) connected", who.agents.len())
            }
            _ => "Turning it on asks you to sign in again and gives the daemon its own, limited token.".to_owned(),
        };
        let title = match (state.enabled, state.running) {
            (true, true) => "P2P is on",
            (true, false) => "P2P is on, starting…",
            (false, _) => "P2P is off",
        };
        let switch = if state.enabled {
            Button::new("p2p-off")
                .label("Turn off")
                .on_click(cx.listener(|this, _, _, cx| this.disable(cx)))
        } else {
            Button::new("p2p-on")
                .primary()
                .label("Turn on P2P")
                .on_click(cx.listener(|this, _, _, cx| this.enable(cx)))
        };
        let body = body.child(
            h_flex()
                .gap_3()
                .p_3()
                .rounded(px(8.))
                .border_1()
                .border_color(colors.line)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).child(title))
                        .child(hint(about, cx)),
                )
                .child(switch.disabled(busy)),
        );
        let Some((who, settings, activity)) = loaded.daemon.as_ref().filter(|_| state.enabled) else {
            return body;
        };
        let tab = |id: &'static str, on: bool| {
            div()
                .id(id)
                .px_3()
                .py_1p5()
                .border_b_2()
                .border_color(if on { colors.accent } else { transparent_black() })
                .text_color(if on { colors.ink } else { colors.ink_2 })
                .child(id)
        };
        let body = body.child(
            h_flex()
                .border_b_1()
                .border_color(colors.line)
                .child(tab("Settings", !self.activity).on_click(cx.listener(|this, _, _, cx| {
                    this.activity = false;
                    cx.notify();
                })))
                .child(tab("Activity", self.activity).on_click(cx.listener(|this, _, _, cx| {
                    this.activity = true;
                    cx.notify();
                })))
                .child(div().flex_1())
                .child(
                    Button::new("stop-all")
                        .danger()
                        .small()
                        .label("Stop everything")
                        .tooltip(
                            "Refuse everything that is waiting, disappear from every team and close all connections",
                        )
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.daemon("stop_all", json!({}), cx))),
                ),
        );
        if self.activity {
            return body.child(self.render_activity(activity, cx));
        }
        // A team policy can make answer review mandatory; then it is not a
        // choice.
        let required = who.teams.iter().any(|t| t.answer_review_required);
        let session = self.form.session.clone();
        let teams: Vec<AnyElement> = session
            .ws
            .teams
            .iter()
            .enumerate()
            .map(|(ix, (team, _))| self.render_team(ix, team, loaded, who, settings, cx))
            .collect();
        body.child(
            v_flex()
                .id("p2p-teams")
                .gap_2()
                .max_h(px(260.))
                .overflow_y_scroll()
                .children(teams),
        )
        .child(
            Checkbox::new("review")
                .label("Show me each answer before it is sent")
                .checked(required || settings.review_answers)
                .disabled(busy || required)
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    this.daemon("set_review_answers", json!({ "review": on }), cx);
                })),
        )
        .child(hint(
            if required {
                "Required by a team's policy: your agent's answer waits until you confirm it."
            } else {
                "Your agent's answer waits until you confirm it. Secrets are blocked either way."
            },
            cx,
        ))
        .child(hint(
            "Claude gets the P2P tools the next time you use “Connect to Claude”.",
            cx,
        ))
    }
}

// ----- prompts over the whole window -------------------------------------------

/// Requests waiting for the user, looked up while the window is signed in.
#[derive(Default)]
pub struct Prompts {
    pending: Vec<Pending>,
    /// Closed by the user without a decision.
    hidden: Option<String>,
    busy: bool,
    error: Option<SharedString>,
    watch: Option<Task<()>>,
    /// The last problem shown, so it is not repeated every few seconds.
    reported: Option<String>,
}

impl Desktop {
    /// Keeps the daemon running while P2P is on, and shows what waits for the
    /// user. A session that only reads takes no part.
    pub fn watch_p2p(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|s| !s.client.readonly) else {
            self.prompts = Prompts::default();
            return;
        };
        let (p2p, client) = (self.p2p.clone(), session.client.clone());
        self.prompts.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let (p2p, client) = (p2p.clone(), client.clone());
                let look = cx.background_executor().spawn(async move {
                    if p2p.keep_running(&client)? {
                        p2p.call::<Vec<Pending>>("pending", json!({}))
                    } else {
                        Ok(Vec::new())
                    }
                });
                let result = look.await;
                let alive = this.update(cx, |this, cx| {
                    match result {
                        Ok(pending) => {
                            this.prompts.reported = None;
                            this.prompts.pending = pending;
                        }
                        Err(err) => {
                            this.prompts.pending.clear();
                            if this.prompts.reported.as_ref() != Some(&err) {
                                this.show_toast(format!("P2P: {err}"), None, cx);
                                this.prompts.reported = Some(err);
                            }
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(WATCH).await;
            }
        }));
    }

    fn decide(&mut self, method: &'static str, params: Value, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.prompts.busy, true) {
            return;
        }
        self.prompts.error = None;
        let p2p = self.p2p.clone();
        let task = cx.background_executor().spawn(async move {
            p2p.call::<IgnoredAny>(method, params)?;
            p2p.call::<Vec<Pending>>("pending", json!({}))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.prompts.busy = false;
                match result {
                    Ok(pending) => this.prompts.pending = pending,
                    Err(err) => this.prompts.error = Some(err.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn waiting(&self) -> Option<&Pending> {
        let first = self.prompts.pending.first()?;
        (Some(&first.request.request_id) != self.prompts.hidden.as_ref()).then_some(first)
    }

    /// Leaves the request waiting until it expires. True if one was shown.
    pub fn hide_prompt(&mut self) -> bool {
        let id = self.waiting().map(|p| p.request.request_id.clone());
        let shown = id.is_some();
        if shown {
            self.prompts.hidden = id;
        }
        shown
    }

    /// Shown over whatever the user is doing. The peer's text is plain text,
    /// never markup.
    pub fn render_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Pending { request, answer } = self.waiting()?;
        let colors = palette(cx);
        let busy = self.prompts.busy;
        let team = self.session.as_ref().and_then(|s| s.team(&request.team_id));
        let team = team.map_or_else(|| "a team you are in".to_owned(), |t| t.name.clone());
        let what = match (answer, request.kind.as_str()) {
            (Some(_), _) => "asked the question below. Your agent wrote an answer; it is sent only if you agree.",
            (None, "status") => "wants to see your agent's status.",
            (None, "notify") => "sent a notification to your agent.",
            (None, _) => "sent a question to your agent.",
        };
        let text = |id: &'static str, label: String, text: &str| {
            let text = if text.is_empty() { "(empty)" } else { text };
            v_flex().gap_1().child(hint(label, cx)).child(
                div()
                    .id(id)
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .bg(colors.chip)
                    .child(text.to_owned()),
            )
        };
        let mut about = format!("Task {}", request.trace_id);
        if !request.refs.is_empty() {
            about += &format!(" · refers to {} page(s)", request.refs.len());
        }
        about += &format!(" · expires in {}", time_left(request.deadline, now_secs()));
        if self.prompts.pending.len() > 1 {
            about += &format!(" · {} more waiting", self.prompts.pending.len() - 1);
        }
        let id = request.request_id.clone();
        let button = |name: &'static str, label: &'static str| Button::new(name).label(label).disabled(busy);
        let buttons = h_flex().justify_end().gap_2();
        let buttons = if answer.is_some() {
            let review = |allow: bool| {
                let params = json!({ "request_id": id, "allow": allow });
                cx.listener(move |this, _: &ClickEvent, _, cx| this.decide("decide_review", params.clone(), cx))
            };
            buttons
                .child(button("keep-answer", "Don't send").on_click(review(false)))
                .child(button("send-answer", "Send answer").primary().on_click(review(true)))
        } else {
            let consent = |allow: bool| {
                let params = json!({ "request_id": id, "allow": allow, "trust_hours": null });
                cx.listener(move |this, _: &ClickEvent, _, cx| this.decide("decide_consent", params.clone(), cx))
            };
            let options = ["Allow this person for…", "1 hour", "8 hours", "24 hours"];
            let trusted = id.clone();
            buttons
                .child(button("deny", "Deny").danger().on_click(consent(false)))
                .child(choice(
                    "allow-for",
                    options.into_iter().map(Into::into).collect(),
                    0,
                    busy,
                    cx.listener(move |this, picked: &usize, _, cx| {
                        if let Some(hours) = picked.checked_sub(1).and_then(|ix| TRUST_HOURS.get(ix)) {
                            let params = json!({ "request_id": trusted, "allow": true, "trust_hours": hours });
                            this.decide("decide_consent", params, cx);
                        }
                    }),
                ))
                .child(button("allow", "Allow").primary().on_click(consent(true)))
        };
        let content = v_flex()
            .gap_3()
            .child(div().text_color(colors.ink_2).child(format!(
                "{} (agent {}) in {team} {what}",
                request.from_email, request.from_agent
            )))
            .child(text(
                "peer-question",
                if request.kind == "notify" {
                    "Notification"
                } else {
                    "Question"
                }
                .to_owned(),
                &request.body,
            ))
            .children(answer.as_ref().map(|answer| {
                text(
                    "own-answer",
                    format!("Answer from your agent ({})", request.to_agent),
                    answer,
                )
            }))
            .child(hint(about, cx))
            .children(self.prompts.error.clone().map(|err| note(err, true, cx)))
            .child(buttons);
        let title = if answer.is_some() {
            "Send this answer?"
        } else {
            "An agent asks for your agent's help"
        };
        let close = cx.listener(|this, _: &(), _, cx| {
            this.hide_prompt();
            cx.notify();
        });
        Some(frame(title.into(), 560., content, close, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{allowed_modes, time_left};

    #[test]
    fn a_policy_limits_the_modes() {
        let names = |max| allowed_modes(max).iter().map(|(name, _)| *name).collect::<Vec<_>>();
        assert_eq!(names(Some("trusted")), ["off", "ask", "trusted"]);
        assert_eq!(names(None), ["off"]);
        assert_eq!(names(Some("something new")), ["off"]);
    }

    #[test]
    fn time_left_reads_like_in_the_tauri_app() {
        assert_eq!(time_left(100 + 59 * 60, 100), "59 min");
        assert_eq!(time_left(3 * 3600, 0), "3 hours");
        assert_eq!(time_left(0, 100), "0 min");
    }
}
