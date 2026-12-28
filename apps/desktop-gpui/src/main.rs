//! GPUI prototype of the nanace desktop app. It exists to compare GPUI with
//! the Tauri app, whose features it repeats.
//!
//! A sign-in is kept in the OS keychain, as a token of this app, until the
//! user signs out. `NANACE_PROTOTYPE_SAVED_SESSION=1` instead opens the
//! workspace of the Tauri app's sign-in, read-only.
//!
//! For measurements, `NANACE_PROTOTYPE_EMAIL` (with `NANACE_API_URL`) signs in
//! at startup and `NANACE_PROTOTYPE_PAGE` opens that page id after 12 seconds.
//! `NANACE_PROTOTYPE_HOME` replaces the home directory in tests.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
// Registering with Claude and reading its memory are the Tauri app's own code.
// Parts of it are not used here.
#[allow(dead_code)]
#[path = "../../desktop/src-tauri/src/claude.rs"]
mod claude;
mod claude_dialog;
mod connect;
mod dialog;
mod editing;
mod force;
mod graph;
mod home;
mod import;
mod members;
#[path = "../../desktop/src-tauri/src/memory.rs"]
mod memory;
mod p2p;
mod p2p_dialog;
mod page;
mod palette;
mod session;
mod settings;
mod sidebar;
mod signin;
mod trash;
mod ui;
mod wiki;

use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, StyledExt as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use markdown_editor::{BlockEditorEvent, BlockEditorState, ImagePolicy};

use api::{ApiError, Client, Links, Page, READ_ONLY, Team};
use dialog::Modal;
use graph::{GraphView, OpenPage};
use p2p::P2p;
use p2p_dialog::Prompts;
use palette::Palette;
use session::Session;
use settings::slugify;
use trash::Trash;
use ui::{crumb, drag_area, icon_button};

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8080";
const MEASURED_PAGE_DELAY: Duration = Duration::from_secs(12);
/// How often tokens that are due for renewal are looked for.
const CLAUDE_CHECK: Duration = Duration::from_secs(6 * 3600);
const TOAST_TIME: Duration = Duration::from_secs(6);
const UNTITLED: &str = "Untitled";

/// Runs the few things that need Tokio: the sign-in listener and the P2P
/// daemon.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a Tokio runtime")
    });
    &RUNTIME
}

#[derive(Clone, Copy, PartialEq)]
enum SignIn {
    /// The one kept from last time, if any.
    Kept,
    Google,
    Email,
    /// The Tauri app's sign-in, read-only.
    Saved,
}

#[derive(Clone, Copy, PartialEq)]
enum Route {
    Home,
    Graph,
    Page,
}

enum ToastAction {
    Restore(String),
}

struct Toast {
    message: SharedString,
    action: Option<ToastAction>,
}

enum Status {
    Idle,
    Loading,
    Saving,
    Saved,
    /// Saving stopped; the text stays in the editor until the user reloads.
    Failed(SharedString),
}

struct Desktop {
    server: Entity<InputState>,
    email: Entity<InputState>,
    sign_in_error: Option<SharedString>,
    /// Why the user is back at the sign-in screen, when nothing went wrong.
    sign_in_note: Option<SharedString>,
    signing_in: Option<SignIn>,
    /// Signed in, but in no workspace yet.
    newcomer: Option<Client>,
    workspace_name: Entity<InputState>,
    session: Option<Arc<Session>>,

    route: Route,
    sidebar_open: bool,
    sidebar_width: f32,
    resizing: bool,
    collapsed: HashSet<String>,
    graph: Option<(Entity<GraphView>, Subscription)>,
    palette: Option<Palette>,
    trash: Option<Trash>,
    modal: Option<Modal>,
    p2p: Arc<P2p>,
    prompts: Prompts,
    claude_watch: Option<Task<()>>,
    toast: Option<Toast>,
    toast_timer: Option<Task<()>>,

    /// The open page as the server last returned it.
    page: Option<Page>,
    links: Links,
    /// The editor's own rendering of `page.content`. Edits are detected against
    /// it, so opening a page never saves the editor's normalized markdown.
    baseline: String,
    title: Entity<InputState>,
    tags: Vec<String>,
    new_tag: Entity<InputState>,
    /// Where the mouse went down in the page text.
    pressed: Option<Point<Pixels>>,
    editor: Entity<BlockEditorState>,
    scroll: ScrollHandle,
    status: Status,
    /// Opened once pending edits are saved, so leaving a page never drops them.
    open_next: Option<String>,
    save_timer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server_url = std::env::var("NANACE_API_URL")
            .ok()
            .or_else(connect::saved_server)
            .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
        let auto_email = std::env::var("NANACE_PROTOTYPE_EMAIL").ok();
        let server = cx.new(|cx| InputState::new(window, cx).default_value(server_url));
        let email = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Email (dev sign-in)")
                .default_value(auto_email.clone().unwrap_or_default())
        });
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(UNTITLED));
        let new_tag = cx.new(|cx| InputState::new(window, cx).placeholder("Add a tag"));
        let scroll = ScrollHandle::new();
        let editor = cx.new(|cx| {
            // Remote images would tell a page's author who opened it, and when.
            let mut state = BlockEditorState::new(window, cx).with_image_policy(ImagePolicy::Placeholder);
            state.set_scroll_handle(scroll.clone());
            state
        });
        let this = cx.weak_entity();
        let workspace_name = cx.new(|cx| InputState::new(window, cx).placeholder("My Company"));
        let subscriptions = vec![
            cx.observe_window_appearance(window, |_, window, cx| ui::apply_theme(window, cx)),
            cx.intercept_keystrokes(move |event, window, cx| {
                this.update(cx, |this, cx| {
                    if this.on_key(&event.keystroke, window, cx) {
                        cx.stop_propagation();
                    }
                })
                .ok();
            }),
            cx.subscribe(&email, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.sign_in(SignIn::Email, cx);
                }
            }),
            cx.subscribe(&workspace_name, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_workspace(cx);
                }
            }),
            cx.subscribe_in(&new_tag, window, |this, input, event: &InputEvent, window, cx| {
                let done = match event {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => true,
                    InputEvent::Change => input.read(cx).value().contains(','),
                    InputEvent::Focus => false,
                };
                if done {
                    this.add_tag(window, cx);
                }
            }),
            cx.subscribe_in(&title, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_save(window, cx);
                }
            }),
            cx.subscribe_in(
                &editor,
                window,
                |this, _, event: &BlockEditorEvent, window, cx| match event {
                    BlockEditorEvent::Changed { .. } => this.schedule_save(window, cx),
                    BlockEditorEvent::LinkClicked { url } => this.follow_link(url, window, cx),
                    _ => {}
                },
            ),
        ];
        let mut this = Self {
            server,
            email,
            sign_in_error: None,
            sign_in_note: None,
            signing_in: None,
            newcomer: None,
            workspace_name,
            session: None,
            route: Route::Home,
            sidebar_open: true,
            sidebar_width: 248.,
            resizing: false,
            collapsed: HashSet::new(),
            graph: None,
            palette: None,
            trash: None,
            modal: None,
            p2p: Arc::new(P2p::new()),
            prompts: Prompts::default(),
            claude_watch: None,
            toast: None,
            toast_timer: None,
            page: None,
            links: Links::default(),
            baseline: String::new(),
            title,
            tags: Vec::new(),
            new_tag,
            pressed: None,
            editor,
            scroll,
            status: Status::Idle,
            open_next: None,
            save_timer: None,
            _subscriptions: subscriptions,
        };
        if std::env::var_os("NANACE_PROTOTYPE_SAVED_SESSION").is_some() {
            this.sign_in(SignIn::Saved, cx);
        } else if auto_email.is_some() {
            this.sign_in(SignIn::Email, cx);
        } else {
            this.sign_in(SignIn::Kept, cx);
        }
        if let Ok(id) = std::env::var("NANACE_PROTOTYPE_PAGE") {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(MEASURED_PAGE_DELAY).await;
                this.update_in(cx, |this, window, cx| this.open(id, window, cx)).ok();
            })
            .detach();
        }
        this
    }

    fn sign_in(&mut self, how: SignIn, cx: &mut Context<Self>) {
        if self.signing_in.is_some() {
            return;
        }
        self.signing_in = Some(how);
        self.sign_in_error = None;
        self.sign_in_note = None;
        cx.notify();
        let server = self.server.read(cx).value().to_string();
        let email = self.email.read(cx).value().to_string();
        let request = cx.spawn(async move |_, cx| {
            let google = match how {
                SignIn::Google => Some(signin::google(server.clone(), cx).await?),
                _ => None,
            };
            cx.background_executor()
                .spawn(async move {
                    let client = match (google, how) {
                        (Some(session), _) => session.keep()?,
                        (None, SignIn::Saved) => Client::saved_session(&server)?,
                        (None, SignIn::Kept) => match Client::kept(&server)? {
                            Some(client) => client,
                            None => return Ok(Entered::Nowhere),
                        },
                        (None, _) => Client::dev_login(&server, &email)?.keep()?,
                    };
                    let entered = enter(client.clone()).inspect_err(|err| match (how, err) {
                        // Expired or revoked.
                        (SignIn::Kept, ApiError::Status(401, _)) => client.forget(),
                        // Offline, for example: it is good for the next time.
                        (SignIn::Kept, _) => {}
                        _ => client.end(),
                    })?;
                    if how != SignIn::Saved {
                        // Worth no more than typing the address again.
                        let _ = connect::save_server(client.server());
                    }
                    Ok::<_, String>(entered)
                })
                .await
        });
        self.finish_sign_in(request, cx);
    }

    fn finish_sign_in(&self, request: Task<Result<Entered, String>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.signing_in = None;
                match result {
                    Ok(Entered::Workspace(session)) => {
                        this.newcomer = None;
                        this.session = Some(Arc::new(session));
                        this.watch_p2p(cx);
                        this.watch_claude(cx);
                    }
                    Ok(Entered::NoWorkspace(client)) => this.newcomer = Some(client),
                    Ok(Entered::Nowhere) => {}
                    Err(err) => this.sign_in_error = Some(err.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the workspace of someone who had none: a new one called `name`,
    /// or one they were invited to since.
    fn first_workspace(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(client) = self.newcomer.clone().filter(|_| self.signing_in.is_none()) else {
            return;
        };
        self.signing_in = Some(SignIn::Kept);
        self.sign_in_error = None;
        let request = cx.background_executor().spawn(async move {
            if let Some(name) = name {
                // Workspace ids are unique on the server.
                let suffix = signin::random_secret()?.to_lowercase();
                let suffix: String = suffix.chars().filter(char::is_ascii_alphanumeric).take(4).collect();
                client.create_org(&format!("{}-{suffix}", slugify(&name)), &name)?;
            }
            Ok(enter(client)?)
        });
        self.finish_sign_in(request, cx);
        cx.notify();
    }

    fn create_workspace(&mut self, cx: &mut Context<Self>) {
        let name = self.workspace_name.read(cx).value().trim().to_owned();
        if !name.is_empty() {
            self.first_workspace(Some(name), cx);
        }
    }

    /// Renews Claude's tokens while the window is open: one that is not used
    /// or renewed for a month expires.
    fn watch_claude(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|s| !s.client.readonly) else {
            return;
        };
        self.claude_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let renewal = cx.update(|cx| session.run(cx, |s| connect::renew(&s.client)));
                let expired = renewal.await.is_ok_and(|expired| !expired.is_empty());
                let text = "Claude's access to nanace expired. Use “Connect to Claude” to renew it.";
                let shown = this.update(cx, |this, cx| {
                    if expired {
                        this.show_toast(text, None, cx);
                    }
                });
                if shown.is_err() {
                    return;
                }
                cx.background_executor().timer(CLAUDE_CHECK).await;
            }
        }));
    }

    /// Runs `work` for the session off the main thread, then `done` with what
    /// came of it. Dropping the task cancels both.
    fn request<T: Send + 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session) -> Result<T, ApiError> + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, String>, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let Some(session) = &self.session else {
            return Task::ready(());
        };
        let task = session.run(cx, work);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| done(this, result, window, cx))
                .ok();
        })
    }

    /// Reloads teams and page lists, as after a page was added or renamed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(org) = self.session.as_ref().map(|s| s.org().to_owned()) {
            self.load_org(org, cx);
        }
    }

    fn load_org(&mut self, org: String, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let request = session.run(cx, move |s| {
            let (client, ws) = (s.client.clone(), s.client.workspace(Some(&org))?);
            Ok::<_, ApiError>(Session { client, ws })
        });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| match result {
                // Signed out meanwhile: do not bring the session back.
                Ok(session) if this.session.is_some() => {
                    this.session = Some(Arc::new(session));
                    cx.notify();
                }
                Ok(_) => {}
                Err(err) => this.show_toast(format!("Could not load pages: {err}"), None, cx),
            })
            .ok();
        })
        .detach();
    }

    fn switch_org(&mut self, org: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save_first(window, cx) {
            self.enter_org(org, cx);
        }
    }

    /// Shows the start page of `org`, without anything of the one before.
    fn enter_org(&mut self, org: String, cx: &mut Context<Self>) {
        self.close_page();
        self.graph = None;
        self.route = Route::Home;
        self.load_org(org, cx);
        cx.notify();
    }

    /// Leaves the page, if one is open, and saves its edits.
    fn go(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        if self.unsaved(cx).is_some() && !matches!(self.status, Status::Failed(_)) {
            self.save(window, cx);
        }
        self.route = route;
        cx.notify();
    }

    fn open_graph(&mut self, focus: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let teams = session
            .ws
            .teams
            .iter()
            .map(|(t, _)| (t.id.clone(), t.name.clone().into()))
            .collect();
        let graph = cx.new(|cx| GraphView::new(session.client.clone(), session.org().to_owned(), teams, focus, cx));
        let subscription = cx.subscribe_in(&graph, window, |this, _, event: &OpenPage, window, cx| {
            this.open(event.0.clone(), window, cx);
        });
        cx.observe(&graph, |_, _, cx| cx.notify()).detach();
        self.graph = Some((graph, subscription));
        self.go(Route::Graph, window, cx);
    }

    /// Tells why nothing happens instead of failing later. True if allowed.
    fn check_writable(&mut self, cx: &mut Context<Self>) -> bool {
        let writable = self.session.as_ref().is_some_and(|s| !s.client.readonly);
        if !writable {
            self.show_toast(READ_ONLY, None, cx);
        }
        writable
    }

    /// Creates a page in `team`, else in the open page's team, else in the
    /// first one the user can write to.
    fn new_page(&mut self, team: Option<String>, title: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if !self.check_writable(cx) {
            return;
        }
        let open = self.page.as_ref().map(|p| p.team_id.clone());
        let team = team
            .into_iter()
            .chain(open)
            .chain(session.ws.teams.iter().map(|(t, _)| t.id.clone()))
            .find(|id| session.may_write(id));
        let Some(team) = team else {
            self.show_toast("You cannot add pages to any teamspace", None, cx);
            return;
        };
        let title = title.unwrap_or_else(|| UNTITLED.to_owned());
        self.request(
            window,
            cx,
            move |s| s.client.create(s.org(), &team, &title, "", &[]),
            |this, result, window, cx| this.open_result(result, "create a page", window, cx),
        )
        .detach();
    }

    /// Opens a page the server just added to the workspace.
    fn open_result(&mut self, result: Result<Page, String>, what: &str, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(page) => {
                self.refresh(cx);
                self.open(page.id, window, cx);
            }
            Err(err) => self.show_toast(format!("Could not {what}: {err}"), None, cx),
        }
    }

    fn trash_page(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if !self.check_writable(cx) {
            return;
        }
        // Restoring the page should bring back the latest edits too.
        let open = self.page.as_ref().is_some_and(|p| p.id == id);
        if open && !matches!(self.status, Status::Failed(_)) && self.save_first(window, cx) {
            return;
        }
        let title = session.page(&id).map_or_else(|| "page".to_owned(), |p| p.title.clone());
        let deleted = id.clone();
        self.request(
            window,
            cx,
            move |s| s.client.delete(s.org(), &deleted),
            move |this, result, _, cx| {
                if let Err(err) = result {
                    this.show_toast(format!("Could not delete: {err}"), None, cx);
                    return;
                }
                if this.page.as_ref().is_some_and(|p| p.id == id) {
                    this.close_page();
                    if this.route == Route::Page {
                        this.route = Route::Home;
                    }
                }
                this.refresh(cx);
                this.show_toast(format!("Moved “{title}” to Trash"), Some(ToastAction::Restore(id)), cx);
            },
        )
        .detach();
    }

    fn restore_page(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_writable(cx) {
            return;
        }
        self.request(
            window,
            cx,
            move |s| s.client.restore(s.org(), &id),
            |this, result, window, cx| {
                if result.is_ok() {
                    this.trash = None;
                }
                this.open_result(result, "restore", window, cx);
            },
        )
        .detach();
    }

    /// Forgets the session of this window; a saved sign-in of the installed
    /// app is left alone.
    fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save_first(window, cx) {
            self.leave(cx);
        }
    }

    /// Back to the sign-in screen, without a session.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.close_page();
        let client = self.newcomer.take();
        let client = self.session.take().map(|s| s.client.clone()).or(client);
        let p2p = self.p2p.clone();
        cx.background_executor()
            .spawn(async move {
                // The daemon acts as the signed-in user; it stops with the
                // session. Its token and setting stay for the next one.
                p2p.stop();
                if let Some(client) = client {
                    client.end();
                }
            })
            .detach();
        self.prompts = Prompts::default();
        self.claude_watch = None;
        self.graph = None;
        self.palette = None;
        self.trash = None;
        self.modal = None;
        self.toast = None;
        self.route = Route::Home;
        cx.notify();
    }

    /// Opens another organization, or the sign-in screen if none is left.
    fn org_deleted(&mut self, cx: &mut Context<Self>) {
        let next = self.session.as_ref().and_then(|s| {
            let other = s.ws.orgs.iter().find(|o| o.id != s.ws.org.id);
            other.map(|o| o.id.clone())
        });
        match next {
            Some(org) => {
                self.modal = None;
                self.enter_org(org, cx);
                self.show_toast("The workspace was deleted", None, cx);
            }
            None => {
                self.leave(cx);
                self.sign_in_note = Some("The workspace was deleted. This account is in no other one.".into());
            }
        }
    }

    fn account_deleted(&mut self, cx: &mut Context<Self>) {
        // The daemon's token went with the account.
        if let Some(session) = &self.session {
            let p2p = self.p2p.clone();
            session.run(cx, move |s| p2p.disable(&s.client)).detach();
        }
        self.leave(cx);
        self.sign_in_note = Some("Your account was deleted.".into());
    }

    fn open_members(&mut self, team: Team, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("{} members", team.name);
        self.open_modal(title, 520., cx, |form, cx| {
            members::TeamMembers::new(form, team, window, cx)
        });
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_modal("Workspace settings", 760., cx, |form, cx| {
            settings::SettingsDialog::new(form, window, cx)
        });
    }

    fn open_claude(&mut self, cx: &mut Context<Self>) {
        self.open_modal("Connect to Claude", 560., cx, claude_dialog::ClaudeDialog::new);
    }

    fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_modal("Import Claude memory", 620., cx, |form, cx| {
            import::ImportDialog::new(form, window, cx)
        });
    }

    fn open_p2p(&mut self, cx: &mut Context<Self>) {
        self.open_modal("Agents (P2P)", 620., cx, p2p_dialog::P2pDialog::new);
    }

    fn open_delete_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_modal("Delete my account", 460., cx, |form, cx| {
            settings::DeleteAccount::new(form, window, cx)
        });
    }

    fn show_toast(&mut self, message: impl Into<SharedString>, action: Option<ToastAction>, cx: &mut Context<Self>) {
        self.toast = Some(Toast {
            message: message.into(),
            action,
        });
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_TIME).await;
            this.update(cx, |this, cx| {
                this.toast = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Window-wide shortcuts, seen before the focused element. True if used.
    fn on_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.session.is_none() {
            return false;
        }
        let command = key.modifiers.secondary(cx) && !key.modifiers.shift && !key.modifiers.alt;
        match key.key.as_str() {
            // A question from another agent is answered or closed first.
            "escape" if self.hide_prompt() => {}
            "f" | "t" if command && self.modal.is_some() => {}
            "f" if command => {
                if self.palette.take().is_none() {
                    self.open_palette(window, cx);
                }
            }
            "\\" if command => self.sidebar_open = !self.sidebar_open,
            "t" if command => self.new_page(None, None, window, cx),
            _ if self.palette.is_some() => return self.palette_key(key, window, cx),
            "escape" if self.modal.is_some() => self.close_modal(),
            "escape" if self.trash.is_some() => self.close_trash_layer(),
            _ => return false,
        }
        cx.notify();
        true
    }

    fn render_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = |id: &'static str, label: &'static str, how: SignIn| {
            Button::new(id)
                .label(label)
                .disabled(self.signing_in.is_some())
                .on_click(cx.listener(move |this, _, _, cx| this.sign_in(how, cx)))
        };
        let google = match self.signing_in {
            Some(SignIn::Google) => "Signing in; finish in your browser…",
            Some(_) => "Signing in…",
            None => "Continue with Google",
        };
        let form = v_flex()
            .child(button("google", google, SignIn::Google).primary())
            .child(button("saved", "Open the app's sign-in, read-only", SignIn::Saved))
            .child(Input::new(&self.email))
            .child(button("sign-in", "Continue with email", SignIn::Email))
            .child(ui::hint("Server", cx))
            .child(Input::new(&self.server))
            .children(self.sign_in_note.clone().map(|text| ui::note(text, false, cx)));
        self.render_welcome("Welcome to nanace", form, cx)
    }

    /// The first screen of an account without a workspace.
    fn render_onboarding(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.signing_in.is_some();
        let text = "A workspace holds teamspaces of pages. You can invite people to each teamspace.";
        let form = v_flex()
            .child(ui::note(text, false, cx))
            .child(Input::new(&self.workspace_name))
            .child(
                Button::new("create-workspace")
                    .label("Continue")
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.create_workspace(cx))),
            )
            .child(
                Button::new("check-invitation")
                    .label("I was invited, check again")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.first_workspace(None, cx))),
            )
            .child(
                Button::new("leave")
                    .label("Sign out")
                    .ghost()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.leave(cx))),
            );
        self.render_welcome("Create a workspace", form, cx)
    }

    fn render_welcome(&self, title: &'static str, form: Div, cx: &App) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(320.))
                    .gap_3()
                    .child(div().text_xl().font_semibold().child(title))
                    .child(form.gap_3())
                    .when_some(self.sign_in_error.clone(), |el, err| {
                        el.child(div().text_sm().text_color(cx.theme().danger).child(err))
                    }),
            )
            .into_any_element()
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let toast = self.toast.as_ref()?;
        let restore = toast.action.as_ref().map(|ToastAction::Restore(id)| id.clone());
        Some(
            h_flex().absolute().bottom_5().w_full().justify_center().child(
                h_flex()
                    .occlude()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .rounded(px(8.))
                    .bg(rgb(0x2f2f2f))
                    .text_color(white())
                    .text_size(px(14.))
                    .shadow_lg()
                    .child(toast.message.clone())
                    .when_some(restore, |el, id| {
                        el.child(
                            div()
                                .id("undo")
                                .text_color(rgb(0x7fb6ff))
                                .child("Undo")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toast = None;
                                    this.restore_page(id.clone(), window, cx);
                                })),
                        )
                    }),
            ),
        )
    }

    /// Page header: what is open on the left, actions on the right. Drags the
    /// window.
    fn topbar(&self, left: impl IntoElement, right: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        let closed = !self.sidebar_open;
        // Room for the macOS window buttons.
        let inset = if closed && cfg!(target_os = "macos") { 84. } else { 12. };
        drag_area(
            h_flex()
                .flex_none()
                .h(px(44.))
                .pl(px(inset))
                .pr_3()
                .gap_2()
                .text_size(px(14.)),
        )
        .when(closed, |el| {
            el.child(
                icon_button("open-sidebar", IconName::ChevronsRight)
                    .tooltip(format!("Open sidebar ({})", ui::shortcut("\\")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open = true;
                        cx.notify();
                    })),
            )
        })
        .child(h_flex().flex_1().min_w_0().gap_1().child(left))
        .child(h_flex().flex_none().gap_1().child(right))
        .into_any_element()
    }

    fn render_graph(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((graph, _)) = &self.graph else {
            return div().into_any_element();
        };
        let summary = graph.read(cx).summary();
        let colors = ui::palette(cx);
        v_flex()
            .size_full()
            .child(self.topbar(
                crumb(IconName::Network, "Graph", cx),
                div().px_2().text_color(colors.ink_3).child(summary),
                cx,
            ))
            .child(div().flex_1().min_h_0().child(graph.clone()))
            .into_any_element()
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.session.is_some() {
            self.render_workspace(window, cx)
        } else if self.newcomer.is_some() {
            self.render_onboarding(cx)
        } else {
            self.render_sign_in(cx)
        };
        // macOS draws its window buttons over the content, and some Linux
        // desktops draw a title bar of their own.
        let title_bar = cfg!(windows)
            || cfg!(target_os = "linux") && matches!(window.window_decorations(), Decorations::Client { .. });
        v_flex()
            .size_full()
            .when(title_bar, |el| el.child(TitleBar::new()))
            .child(div().flex_1().min_h_0().w_full().child(content))
    }
}

impl Desktop {
    fn render_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = ui::palette(cx);
        let main = match self.route {
            Route::Home => self.render_home(window, cx),
            Route::Graph => self.render_graph(cx),
            Route::Page => self.render_page(cx),
        };
        h_flex()
            .relative()
            .size_full()
            .items_start()
            .bg(colors.surface)
            .text_color(colors.ink)
            .text_size(px(14.))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.resizing {
                    this.resizing = event.dragging();
                    this.sidebar_width = event.position.x.as_f32().clamp(200., 420.);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.resizing = false))
            .when(self.sidebar_open, |el| {
                el.child(self.render_sidebar(cx)).child(
                    div()
                        .id("resize-sidebar")
                        .h_full()
                        .w(px(4.))
                        .flex_none()
                        .border_l_1()
                        .border_color(colors.line)
                        .cursor_col_resize()
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.resizing = true)),
                )
            })
            .child(div().h_full().flex_1().min_w_0().child(main))
            .children(self.render_trash(cx))
            .children(self.render_modal(cx))
            .children(self.render_palette(cx))
            .children(self.render_prompt(cx))
            .children(self.render_toast(cx))
            .into_any_element()
    }
}

/// Where a sign-in led.
enum Entered {
    Workspace(Session),
    /// The account is in no workspace yet.
    NoWorkspace(Client),
    /// There was no sign-in to use.
    Nowhere,
}

fn enter(client: Client) -> Result<Entered, ApiError> {
    match client.workspace(None) {
        Ok(ws) => Ok(Entered::Workspace(Session { client, ws })),
        Err(ApiError::NoWorkspace) => Ok(Entered::NoWorkspace(client)),
        Err(err) => Err(err),
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            markdown_editor::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(820.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Nanace".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(13.))),
                }),
                // Without them GNOME would show no window buttons.
                window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
                app_id: Some("nanace-desktop".into()),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                ui::apply_theme(window, cx);
                cx.new(|cx| Desktop::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
