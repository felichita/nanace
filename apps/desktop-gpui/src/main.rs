//! GPUI prototype of the nanace desktop app. It exists to compare GPUI with
//! the Tauri app, whose features it repeats.
//!
//! Signing in with Google gives this window a write token of its own for a
//! day, kept in memory. `NANACE_PROTOTYPE_SAVED_SESSION=1` instead opens the
//! workspace of the installed desktop app's sign-in, read-only.
//!
//! For measurements, `NANACE_PROTOTYPE_EMAIL` (with `NANACE_API_URL`) signs in
//! at startup and `NANACE_PROTOTYPE_PAGE` opens that page id after 12 seconds.
//! `NANACE_PROTOTYPE_HOME` replaces the home directory in tests.

mod api;
// Registering with Claude and reading its memory are the Tauri app's own code.
// Renewing tokens stays with that app, so parts of it are not used here.
#[allow(dead_code)]
#[path = "../../desktop/src-tauri/src/claude.rs"]
mod claude;
mod claude_dialog;
mod connect;
mod dialog;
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
    ActiveTheme as _, Disableable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use markdown_editor::{BlockEditorEvent, BlockEditorState, ImagePolicy};
use nanace_core::validate::is_protected_title;

use api::{ApiError, Client, Edit, Links, Page, PageSummary, Team, Workspace};
use dialog::Modal;
use graph::{GraphView, OpenPage};
use p2p::P2p;
use p2p_dialog::Prompts;
use palette::Palette;
use trash::Trash;

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8080";
const SAVE_DELAY: Duration = Duration::from_millis(700);
const MEASURED_PAGE_DELAY: Duration = Duration::from_secs(12);
const TOAST_TIME: Duration = Duration::from_secs(6);
const READ_ONLY: &str = "This window only reads your data; sign out and sign in here to change things";
const MAX_TAGS: usize = 20;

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

#[derive(Clone, Copy)]
enum SignIn {
    Google,
    Email,
    /// The installed app's sign-in, read-only.
    Saved,
}

struct Session {
    client: Client,
    ws: Workspace,
}

impl Session {
    fn org(&self) -> &str {
        &self.ws.org.id
    }

    fn pages(&self) -> impl Iterator<Item = &PageSummary> {
        self.ws.teams.iter().flat_map(|(_, pages)| pages)
    }

    fn page(&self, id: &str) -> Option<&PageSummary> {
        self.pages().find(|p| p.id == id)
    }

    fn team(&self, id: &str) -> Option<&Team> {
        self.ws.teams.iter().map(|(team, _)| team).find(|t| t.id == id)
    }

    /// For duplicate titles, the most recent page wins.
    fn page_by_title(&self, title: &str) -> Option<String> {
        let title = title.trim().to_lowercase();
        self.pages()
            .filter(|p| p.title.to_lowercase() == title)
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
            .map(|p| p.id.clone())
    }

    /// Whether the user's role lets them add and delete pages in the team.
    fn may_write(&self, team_id: &str) -> bool {
        self.team(team_id)
            .is_some_and(|t| matches!(t.my_role.as_deref(), Some("writer" | "admin")))
    }

    /// The same rule as the server: writers edit, only admins touch
    /// `Policy:` and `Wiki:` pages.
    fn may_change(&self, team_id: &str, title: &str) -> bool {
        self.may_write(team_id)
            && (!is_protected_title(title)
                || self
                    .team(team_id)
                    .is_some_and(|t| t.my_role.as_deref() == Some("admin")))
    }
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
    signing_in: bool,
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
            .or_else(connect::installed_server)
            .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned());
        let auto_email = std::env::var("NANACE_PROTOTYPE_EMAIL").ok();
        let server = cx.new(|cx| InputState::new(window, cx).default_value(server_url));
        let email = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Email (dev sign-in)")
                .default_value(auto_email.clone().unwrap_or_default())
        });
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Untitled"));
        let new_tag = cx.new(|cx| InputState::new(window, cx).placeholder("Add a tag"));
        let scroll = ScrollHandle::new();
        let editor = cx.new(|cx| {
            // Remote images would tell a page's author who opened it, and when.
            let mut state = BlockEditorState::new(window, cx).with_image_policy(ImagePolicy::Placeholder);
            state.set_scroll_handle(scroll.clone());
            state
        });
        let this = cx.weak_entity();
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
            cx.subscribe_in(&email, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.sign_in(SignIn::Email, window, cx);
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
            signing_in: false,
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
            this.sign_in(SignIn::Saved, window, cx);
        } else if auto_email.is_some() {
            this.sign_in(SignIn::Email, window, cx);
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

    fn sign_in(&mut self, how: SignIn, window: &mut Window, cx: &mut Context<Self>) {
        if self.signing_in {
            return;
        }
        self.signing_in = true;
        self.sign_in_error = None;
        self.sign_in_note = None;
        cx.notify();
        let server = self.server.read(cx).value().to_string();
        let email = self.email.read(cx).value().to_string();
        let request = cx.spawn(async move |_, cx| {
            let google = match how {
                SignIn::Google => Some(signin::google(server.clone(), cx).await?),
                SignIn::Email | SignIn::Saved => None,
            };
            cx.background_executor()
                .spawn(async move {
                    let client = match (google, how) {
                        (Some(session), _) => session.into_window_token()?,
                        (None, SignIn::Saved) => Client::saved_session(&server)?,
                        (None, _) => Client::dev_login(&server, &email)?,
                    };
                    match client.workspace(None) {
                        Ok(ws) => Ok(Session { client, ws }),
                        Err(err) => {
                            client.end();
                            Err(err)
                        }
                    }
                })
                .await
                .map_err(|err: ApiError| err.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.signing_in = false;
                match result {
                    Ok(session) => {
                        this.session = Some(Arc::new(session));
                        this.watch_p2p(cx);
                    }
                    Err(err) => this.sign_in_error = Some(err.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn may_edit(&self) -> bool {
        match (&self.session, &self.page) {
            (Some(session), Some(page)) => !session.client.readonly && session.may_change(&page.team_id, &page.title),
            _ => false,
        }
    }

    /// The page as edited, if it differs from the saved one.
    fn unsaved(&self, cx: &App) -> Option<Edit> {
        let page = self.page.as_ref()?;
        if !self.may_edit() {
            return None;
        }
        let title = self.title.read(cx).value().trim().to_owned();
        let title = if title.is_empty() { "Untitled".to_owned() } else { title };
        let edited = self.markdown(cx);
        let content = if edited == self.baseline {
            page.content.clone()
        } else {
            let (front_matter, _) = wiki::split_front_matter(&page.content);
            let gap = if front_matter.is_empty() || front_matter.ends_with('\n') {
                ""
            } else {
                "\n\n"
            };
            format!("{front_matter}{gap}{edited}")
        };
        let changed = title != page.title || content != page.content || self.tags != page.tags;
        changed.then(|| Edit {
            title,
            content,
            tags: self.tags.clone(),
        })
    }

    fn markdown(&self, cx: &App) -> String {
        wiki::unlink_pages(&self.editor.read(cx).source())
    }

    fn open(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.route = Route::Page;
        cx.notify();
        if matches!(self.status, Status::Saving) || self.unsaved(cx).is_some() {
            if matches!(self.status, Status::Failed(_)) {
                self.show_toast("Your latest edits here were not saved yet", None, cx);
            } else {
                self.open_next = Some(id);
                self.save(window, cx);
            }
            return;
        }
        self.load(id, window, cx);
    }

    /// Replaces the editor with the server's copy of page `id`.
    fn load(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.save_timer = None;
        self.open_next = None;
        self.status = Status::Loading;
        self.page = None;
        self.links = Links::default();
        cx.notify();
        let request = cx.background_executor().spawn(async move {
            let page = session.client.page(session.org(), &id)?;
            // The page is still worth showing without them.
            let links = session.client.links(session.org(), &id).unwrap_or_default();
            Ok::<_, ApiError>((page, links))
        });
        // Kept in `save_timer` so that opening another page cancels this one.
        self.save_timer = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((page, links)) => {
                        this.title
                            .update(cx, |s, cx| s.set_value(page.title.clone(), window, cx));
                        let source = wiki::link_pages(wiki::split_front_matter(&page.content).1);
                        if let Err(err) = this.editor.update(cx, |s, cx| s.set_source(&source, cx)) {
                            this.status = Status::Failed(err);
                            cx.notify();
                            return;
                        }
                        this.tags = page.tags.clone();
                        this.page = Some(page);
                        this.links = links;
                        this.baseline = this.markdown(cx);
                        this.status = Status::Idle;
                        let readonly = !this.may_edit();
                        this.editor.update(cx, |s, cx| s.set_readonly(readonly, cx));
                        this.scroll.set_offset(Point::default());
                    }
                    Err(err) => this.status = Status::Failed(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unsaved(cx).is_none() || matches!(self.status, Status::Saving | Status::Failed(_)) {
            return;
        }
        self.save_timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update_in(cx, |this, window, cx| this.save(window, cx)).ok();
        }));
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Saving) {
            return;
        }
        let (Some(session), Some(base), Some(edit)) = (self.session.clone(), self.page.clone(), self.unsaved(cx))
        else {
            return;
        };
        if !session.may_change(&base.team_id, &edit.title) {
            self.open_next = None;
            self.status = Status::Failed("only the teamspace owner can use this title".into());
            cx.notify();
            return;
        }
        self.status = Status::Saving;
        cx.notify();
        let (sent, sent_tags) = (self.markdown(cx), edit.tags.clone());
        let request = cx
            .background_executor()
            .spawn(async move { session.client.save(session.org(), &base, &edit) });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(page) => {
                        let renamed = this.page.as_ref().is_some_and(|p| p.title != page.title);
                        // The server may tidy the tags.
                        if this.tags == sent_tags {
                            this.tags = page.tags.clone();
                        }
                        this.page = Some(page);
                        this.baseline = sent;
                        if renamed {
                            this.refresh(cx);
                        }
                        this.status = Status::Saved;
                        // Edits typed while the request was in flight.
                        if this.unsaved(cx).is_some() {
                            this.save(window, cx);
                        } else if let Some(next) = this.open_next.take() {
                            this.load(next, window, cx);
                        }
                    }
                    Err(err) => {
                        this.open_next = None;
                        this.status = Status::Failed(err.to_string().into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn follow_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(title) = wiki::page_title(url) {
            match self.session.as_ref().and_then(|s| s.page_by_title(&title)) {
                Some(id) => self.open(id, window, cx),
                // As in a wiki: a link to a missing page creates it.
                None if self.may_edit() => {
                    let team = self.page.as_ref().map(|p| p.team_id.clone());
                    self.new_page(team, Some(title), window, cx);
                }
                None => self.show_toast(format!("There is no page “{title}” yet"), None, cx),
            }
        } else if ["https://", "http://", "mailto:"].iter().any(|s| url.starts_with(s)) {
            cx.open_url(url);
        }
    }

    /// A plain click opens a link to a page; selecting its text does not.
    fn click_page_link(&mut self, up: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(down) = self.pressed.take() else {
            return;
        };
        let moved = up.position - down;
        let still = moved.x.abs() < px(3.) && moved.y.abs() < px(3.);
        if !still || up.button != MouseButton::Left || up.click_count != 1 || up.modifiers.modified() {
            return;
        }
        let link = self.editor.read(cx).link_at(up.position);
        if let Some((_, _, url)) = link.filter(|(_, _, url)| wiki::page_title(url).is_some()) {
            self.follow_link(&url, window, cx);
        }
    }

    fn add_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tag = self.new_tag.read(cx).value().trim_matches([',', ' ']).to_lowercase();
        self.new_tag.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value("", window, cx);
            }
        });
        if tag.is_empty() || self.tags.contains(&tag) || self.tags.len() >= MAX_TAGS || !self.may_edit() {
            return;
        }
        self.tags.push(tag);
        self.tags.sort();
        self.schedule_save(window, cx);
        cx.notify();
    }

    fn remove_tag(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tags.retain(|t| t != tag);
        self.schedule_save(window, cx);
        cx.notify();
    }

    // ----- the workspace --------------------------------------------------

    /// Reloads teams and page lists, as after a page was added or renamed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(org) = self.session.as_ref().map(|s| s.org().to_owned()) {
            self.load_org(org, cx);
        }
    }

    fn load_org(&mut self, org: String, cx: &mut Context<Self>) {
        let Some(client) = self.session.as_ref().map(|s| s.client.clone()) else {
            return;
        };
        let request = cx.background_executor().spawn(async move {
            let ws = client.workspace(Some(&org))?;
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
        if self.unsaved(cx).is_some() || matches!(self.status, Status::Saving) {
            self.save(window, cx);
            self.show_toast("Saving your edits first; try again in a moment", None, cx);
            return;
        }
        self.close_page();
        self.graph = None;
        self.route = Route::Home;
        self.load_org(org, cx);
        cx.notify();
    }

    fn close_page(&mut self) {
        self.page = None;
        self.links = Links::default();
        self.save_timer = None;
        self.open_next = None;
        self.status = Status::Idle;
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
        let title = title.unwrap_or_else(|| "Untitled".to_owned());
        let request = cx
            .background_executor()
            .spawn(async move { session.client.create(session.org(), &team, &title, "", &[]) });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(page) => {
                    this.refresh(cx);
                    this.open(page.id, window, cx);
                }
                Err(err) => this.show_toast(format!("Could not create a page: {err}"), None, cx),
            })
            .ok();
        })
        .detach();
    }

    fn trash_page(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if !self.check_writable(cx) {
            return;
        }
        // Restoring the page should bring back the latest edits too.
        if self.page.as_ref().is_some_and(|p| p.id == id)
            && !matches!(self.status, Status::Failed(_))
            && (matches!(self.status, Status::Saving) || self.unsaved(cx).is_some())
        {
            self.save(window, cx);
            self.show_toast("Saving your edits first; try again in a moment", None, cx);
            return;
        }
        let title = session.page(&id).map_or_else(|| "page".to_owned(), |p| p.title.clone());
        let request = cx.background_executor().spawn({
            let id = id.clone();
            async move { session.client.delete(session.org(), &id) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, _, cx| match result {
                Ok(()) => {
                    if this.page.as_ref().is_some_and(|p| p.id == id) {
                        this.close_page();
                        if this.route == Route::Page {
                            this.route = Route::Home;
                        }
                    }
                    this.refresh(cx);
                    this.show_toast(format!("Moved “{title}” to Trash"), Some(ToastAction::Restore(id)), cx);
                }
                Err(err) => this.show_toast(format!("Could not delete: {err}"), None, cx),
            })
            .ok();
        })
        .detach();
    }

    fn restore_page(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if !self.check_writable(cx) {
            return;
        }
        let request = cx
            .background_executor()
            .spawn(async move { session.client.restore(session.org(), &id) });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(page) => {
                    this.trash = None;
                    this.refresh(cx);
                    this.open(page.id, window, cx);
                }
                Err(err) => this.show_toast(format!("Could not restore: {err}"), None, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Forgets the session of this window; a saved sign-in of the installed
    /// app is left alone.
    fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unsaved(cx).is_some() || matches!(self.status, Status::Saving) {
            self.save(window, cx);
            self.show_toast("Saving your edits first; try again in a moment", None, cx);
            return;
        }
        self.leave(cx);
    }

    /// Back to the sign-in screen, without a session.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.close_page();
        let (session, p2p) = (self.session.take(), self.p2p.clone());
        cx.background_executor()
            .spawn(async move {
                // The daemon acts as the signed-in user; it stops with the
                // session. Its token and setting stay for the next one.
                p2p.stop();
                if let Some(session) = session {
                    session.client.end();
                }
            })
            .detach();
        self.prompts = Prompts::default();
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
                self.close_page();
                self.modal = None;
                self.graph = None;
                self.route = Route::Home;
                self.load_org(org, cx);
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
        if let Some(client) = self.session.as_ref().map(|s| s.client.clone()) {
            let p2p = self.p2p.clone();
            cx.background_executor()
                .spawn(async move { p2p.disable(&client) })
                .detach();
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
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(320.))
                    .gap_3()
                    .child(div().text_xl().font_semibold().child("Welcome to nanace"))
                    .child(
                        Button::new("google")
                            .primary()
                            .label(if self.signing_in {
                                "Signing in; finish in your browser…"
                            } else {
                                "Continue with Google"
                            })
                            .disabled(self.signing_in)
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(SignIn::Google, window, cx))),
                    )
                    .child(
                        Button::new("saved")
                            .label("Open the app's sign-in, read-only")
                            .disabled(self.signing_in)
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(SignIn::Saved, window, cx))),
                    )
                    .child(Input::new(&self.email))
                    .child(
                        Button::new("sign-in")
                            .label("Continue with email")
                            .disabled(self.signing_in)
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(SignIn::Email, window, cx))),
                    )
                    .child(dialog::hint("Server", cx))
                    .child(Input::new(&self.server))
                    .children(self.sign_in_note.clone().map(|text| dialog::note(text, false, cx)))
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
        let inset = if closed { 84. } else { 12. };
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
                    .tooltip("Open sidebar (⌘\\)")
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

/// Lets the user move the window by an empty part of `el`.
fn drag_area(el: Div) -> Div {
    el.on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.titlebar_double_click();
        } else {
            window.start_window_move();
        }
    })
}

fn icon_button(id: impl Into<ElementId>, icon: IconName) -> Button {
    use gpui_kit::component::Sizable as _;
    Button::new(id)
        .ghost()
        .small()
        .icon(gpui_kit::component::Icon::new(icon))
}

fn crumb(icon: IconName, label: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .min_w_0()
        .gap_1p5()
        .px_1p5()
        .child(ui::icon(icon, 14., ui::palette(cx).ink_2))
        .child(div().truncate().child(label.into()))
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.is_none() {
            return self.render_sign_in(cx);
        }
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
                    title: Some("Nanace (GPUI prototype)".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.), px(13.))),
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                ui::apply_theme(window, cx);
                cx.new(|cx| Desktop::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
