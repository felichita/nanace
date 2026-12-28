//! GPUI prototype of the nanace desktop app: sign-in, page tree, and viewing
//! and editing one page. It exists to compare GPUI with the Tauri app.
//!
//! `NANACE_PROTOTYPE_SAVED_SESSION=1` (with `NANACE_API_URL`) opens the
//! workspace of the installed desktop app's sign-in, read-only.
//!
//! For measurements, `NANACE_PROTOTYPE_EMAIL` (with `NANACE_API_URL`) signs in
//! at startup and `NANACE_PROTOTYPE_PAGE` opens that page id after 12 seconds.

mod api;
mod wiki;

use std::{ops::Range, sync::Arc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use markdown_editor::{BlockEditor, BlockEditorEvent, BlockEditorState, EditorToolbar, ImagePolicy};
use nanace_core::validate::is_protected_title;

use api::{ApiError, Client, Page, PageSummary, Workspace};

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8080";
const SAVE_DELAY: Duration = Duration::from_millis(700);
const MEASURED_PAGE_DELAY: Duration = Duration::from_secs(12);

/// A line of the page tree.
#[derive(Clone)]
enum Row {
    Team(SharedString),
    Page(PageSummary),
}

struct Session {
    client: Client,
    org_id: String,
    org_name: SharedString,
    roles: Vec<(String, String)>,
    rows: Vec<Row>,
}

impl Session {
    fn new(client: Client, ws: Workspace) -> Self {
        let mut rows = Vec::new();
        let mut roles = Vec::new();
        for (team, pages) in ws.teams {
            rows.push(Row::Team(team.name.into()));
            roles.push((team.id, team.my_role.unwrap_or_default()));
            rows.extend(pages.into_iter().map(Row::Page));
        }
        Self {
            client,
            org_id: ws.org_id,
            org_name: ws.org_name.into(),
            roles,
            rows,
        }
    }

    fn page_by_title(&self, title: &str) -> Option<String> {
        self.rows.iter().find_map(|row| match row {
            Row::Page(p) if p.title.to_lowercase() == title.to_lowercase() => Some(p.id.clone()),
            _ => None,
        })
    }

    /// The same rule as the server: writers edit, only admins touch
    /// `Policy:` and `Wiki:` pages.
    fn may_edit(&self, team_id: &str, title: &str) -> bool {
        if self.client.readonly {
            return false;
        }
        match self.roles.iter().find(|(id, _)| id == team_id) {
            Some((_, role)) if role == "admin" => true,
            Some((_, role)) if role == "writer" => !is_protected_title(title),
            _ => false,
        }
    }
}

enum Status {
    Idle,
    Loading,
    Saving,
    Saved,
    /// Saving stopped; the text stays in the editor until the user reloads.
    Failed(SharedString),
}

struct App {
    server: Entity<InputState>,
    email: Entity<InputState>,
    sign_in_error: Option<SharedString>,
    signing_in: bool,
    session: Option<Arc<Session>>,

    /// The open page as the server last returned it.
    page: Option<Page>,
    /// The editor's own rendering of `page.content`. Edits are detected against
    /// it, so opening a page never saves the editor's normalized markdown.
    baseline: String,
    title: Entity<InputState>,
    editor: Entity<BlockEditorState>,
    scroll: ScrollHandle,
    status: Status,
    /// Opened once pending edits are saved, so leaving a page never drops them.
    open_next: Option<String>,
    save_timer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server_url = std::env::var("NANACE_API_URL").unwrap_or_else(|_| DEFAULT_SERVER_URL.to_owned());
        let auto_email = std::env::var("NANACE_PROTOTYPE_EMAIL").ok();
        let server = cx.new(|cx| InputState::new(window, cx).default_value(server_url));
        let email = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("you@example.com")
                .default_value(auto_email.clone().unwrap_or_default())
        });
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Untitled"));
        let scroll = ScrollHandle::new();
        let editor = cx.new(|cx| {
            // Remote images would tell a page's author who opened it, and when.
            let mut state = BlockEditorState::new(window, cx).with_image_policy(ImagePolicy::Placeholder);
            state.set_scroll_handle(scroll.clone());
            state
        });
        let subscriptions = vec![
            cx.subscribe_in(&email, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.sign_in(window, cx);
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
            signing_in: false,
            session: None,
            page: None,
            baseline: String::new(),
            title,
            editor,
            scroll,
            status: Status::Idle,
            open_next: None,
            save_timer: None,
            _subscriptions: subscriptions,
        };
        if auto_email.is_some() || saved_session() {
            this.sign_in(window, cx);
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

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.signing_in {
            return;
        }
        self.signing_in = true;
        self.sign_in_error = None;
        cx.notify();
        let server = self.server.read(cx).value().to_string();
        let email = self.email.read(cx).value().to_string();
        let request = cx.background_executor().spawn(async move {
            let client = if saved_session() {
                Client::saved_session(&server)?
            } else {
                Client::dev_login(&server, &email)?
            };
            let workspace = client.workspace()?;
            Ok::<_, ApiError>(Session::new(client, workspace))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.signing_in = false;
                match result {
                    Ok(session) => this.session = Some(Arc::new(session)),
                    Err(err) => this.sign_in_error = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn may_edit(&self) -> bool {
        match (&self.session, &self.page) {
            (Some(session), Some(page)) => session.may_edit(&page.team_id, &page.title),
            _ => false,
        }
    }

    /// The edited title and content, if they differ from the saved page.
    fn unsaved(&self, cx: &gpui_kit::App) -> Option<(String, String)> {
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
            edited
        };
        (title != page.title || content != page.content).then_some((title, content))
    }

    fn markdown(&self, cx: &gpui_kit::App) -> String {
        wiki::unlink_pages(&self.editor.read(cx).source())
    }

    fn open(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Saving) || self.unsaved(cx).is_some() {
            if !matches!(self.status, Status::Failed(_)) {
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
        cx.notify();
        let request = cx
            .background_executor()
            .spawn(async move { session.client.page(&session.org_id, &id) });
        // Kept in `save_timer` so that opening another page cancels this one.
        self.save_timer = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(page) => {
                        this.title
                            .update(cx, |s, cx| s.set_value(page.title.clone(), window, cx));
                        let source = wiki::link_pages(&page.content);
                        if let Err(err) = this.editor.update(cx, |s, cx| s.set_source(&source, cx)) {
                            this.status = Status::Failed(err);
                            cx.notify();
                            return;
                        }
                        this.page = Some(page);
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
        let (Some(session), Some(base), Some((title, content))) =
            (self.session.clone(), self.page.clone(), self.unsaved(cx))
        else {
            return;
        };
        if !session.may_edit(&base.team_id, &title) {
            self.open_next = None;
            self.status = Status::Failed("only the teamspace owner can use this title".into());
            cx.notify();
            return;
        }
        self.status = Status::Saving;
        cx.notify();
        let sent = self.markdown(cx);
        let request = cx
            .background_executor()
            .spawn(async move { session.client.save(&session.org_id, &base, &title, &content) });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(page) => {
                        this.page = Some(page);
                        this.baseline = sent;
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
            if let Some(id) = self.session.as_ref().and_then(|s| s.page_by_title(&title)) {
                self.open(id, window, cx);
            }
        } else if ["https://", "http://", "mailto:"].iter().any(|s| url.starts_with(s)) {
            cx.open_url(url);
        }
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
                    .child(div().text_xl().font_semibold().child("Sign in to nanace"))
                    .child(Input::new(&self.server))
                    .child(Input::new(&self.email))
                    .child(
                        Button::new("sign-in")
                            .primary()
                            .label("Sign in")
                            .disabled(self.signing_in)
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(window, cx))),
                    )
                    .when_some(self.sign_in_error.clone(), |el, err| {
                        el.child(div().text_sm().text_color(cx.theme().danger).child(err))
                    }),
            )
            .into_any_element()
    }

    fn render_rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        let open = self.page.as_ref().map(|p| p.id.as_str());
        range
            .map(|ix| {
                let row = div().id(ix).h(px(30.)).w_full().px_2().flex().items_center().text_sm();
                match &session.rows[ix] {
                    Row::Team(name) => row
                        .font_semibold()
                        .text_color(cx.theme().muted_foreground)
                        .child(name.clone())
                        .into_any_element(),
                    Row::Page(page) => {
                        let id = page.id.clone();
                        row.pl_5()
                            .rounded(cx.theme().radius)
                            .hover(|s| s.bg(cx.theme().accent))
                            .when(open == Some(page.id.as_str()), |el| el.bg(cx.theme().accent))
                            .child(div().truncate().child(page.title.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)))
                            .into_any_element()
                    }
                }
            })
            .collect()
    }

    fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let status = match &self.status {
            Status::Idle if !self.may_edit() => "Read-only".into(),
            Status::Idle => SharedString::default(),
            Status::Loading => "Loading…".into(),
            Status::Saving => "Saving…".into(),
            Status::Saved => "Saved".into(),
            Status::Failed(err) => format!("Not saved: {err}").into(),
        };
        let failed = matches!(self.status, Status::Failed(_));
        let Some(page) = &self.page else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .child(match &self.status {
                    Status::Failed(err) => err.clone(),
                    Status::Loading => status,
                    _ => "Select a page".into(),
                })
                .into_any_element();
        };
        let id = page.id.clone();
        let editable = self.may_edit();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(44.))
                    .px_4()
                    .gap_2()
                    .justify_end()
                    .text_sm()
                    .child(
                        div()
                            .text_color(if failed {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(status),
                    )
                    .when(failed, |el| {
                        el.child(
                            Button::new("reload")
                                .small()
                                .label("Discard and reload")
                                .on_click(cx.listener(move |this, _, window, cx| this.load(id.clone(), window, cx))),
                        )
                    }),
            )
            .child(
                div().px_8().pb_2().child(
                    Input::new(&self.title)
                        .appearance(false)
                        .disabled(!editable)
                        .h(px(44.))
                        .text_2xl()
                        .line_height(relative(1.4))
                        .font_bold(),
                ),
            )
            .when(editable, |el| {
                el.child(div().px_8().child(EditorToolbar::new(&self.editor)))
            })
            .child(
                div()
                    .id("page")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(BlockEditor::new(&self.editor).min_h_full().px_8()),
            )
            .into_any_element()
    }
}

impl Render for App {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(session) = self.session.clone() else {
            return self.render_sign_in(cx);
        };
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .h_full()
                    .w(px(248.))
                    .flex_none()
                    .bg(cx.theme().sidebar)
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .p_2()
                    .child(div().h(px(34.)).px_2().font_semibold().child(session.org_name.clone()))
                    .child(
                        uniform_list("pages", session.rows.len(), cx.processor(Self::render_rows))
                            .flex_1()
                            .min_h_0(),
                    ),
            )
            .child(div().h_full().flex_1().min_w_0().child(self.render_page(cx)))
            .into_any_element()
    }
}

fn saved_session() -> bool {
    std::env::var_os("NANACE_PROTOTYPE_SAVED_SESSION").is_some()
}

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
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
                title: Some("nanace (GPUI prototype)".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| App::new(window, cx))).detach_and_log_err(cx);
    });
}
