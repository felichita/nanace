//! What the dialogs share: the frame, running a request, small controls.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::*;

use crate::api::Client;
use crate::p2p::P2p;
use crate::session::Session;
use crate::ui::{icon_button, note, overlay};
use crate::{Desktop, signin};

/// The dialog open over the window, with a view of its own.
pub struct Modal {
    title: SharedString,
    width: f32,
    view: AnyView,
    /// Set while the dialog changes something: it cannot be closed then.
    busy: Rc<Cell<bool>>,
}

/// The state every dialog has.
pub struct Form {
    desktop: WeakEntity<Desktop>,
    pub p2p: Arc<P2p>,
    /// Follows the window's session.
    pub session: Arc<Session>,
    pub error: Option<SharedString>,
    busy: Rc<Cell<bool>>,
    _subscription: Subscription,
}

impl Form {
    pub fn new<D: Dialog>(
        desktop: &WeakEntity<Desktop>,
        session: Arc<Session>,
        p2p: Arc<P2p>,
        cx: &mut Context<D>,
    ) -> Self {
        let subscription = cx.observe(
            &desktop.upgrade().expect("a dialog is shown by its window"),
            |this, desktop, cx| {
                if let Some(session) = desktop.read(cx).session.clone() {
                    this.form().session = session;
                }
                cx.notify();
            },
        );
        Self {
            desktop: desktop.clone(),
            p2p,
            session,
            error: None,
            busy: Rc::default(),
            _subscription: subscription,
        }
    }

    pub fn busy(&self) -> bool {
        self.busy.get()
    }

    /// Changes the window behind the dialog.
    pub fn window(&self, cx: &mut App, change: impl FnOnce(&mut Desktop, &mut Context<Desktop>)) {
        self.desktop.update(cx, change).ok();
    }

    /// Reloads the window's teams and pages after a change.
    pub fn refresh(&self, cx: &mut App) {
        self.window(cx, |desktop, cx| desktop.refresh(cx));
    }

    pub fn close(&self, cx: &mut App) {
        self.window(cx, |desktop, cx| {
            desktop.modal = None;
            cx.notify();
        });
    }

    /// A form for a dialog shown inside this one.
    pub fn child<D: Dialog>(&self, cx: &mut Context<D>) -> Self {
        Self::new(&self.desktop, self.session.clone(), self.p2p.clone(), cx)
    }

    pub fn render_error(&self, cx: &App) -> Option<Div> {
        self.error.clone().map(|err| note(err, true, cx))
    }
}

pub trait Dialog: Render + Sized {
    fn form(&mut self) -> &mut Form;

    /// Loads something with a blocking `work` off the main thread.
    fn load<T: Send + 'static, E: Into<String>>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session) -> Result<T, E> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let task = self.form().session.run(cx, work);
        finish(cx, None, task, done);
    }

    /// Changes something: one at a time, and the dialog stays open meanwhile.
    fn run<T: Send + 'static, E: Into<String>>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session) -> Result<T, E> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if !self.form().busy() {
            let task = self.form().session.run(cx, work);
            self.run_task(cx, task, done);
        }
    }

    /// Like `run`, with a fresh interactive session: the user confirms the
    /// change by signing in again.
    fn run_confirmed<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session, &Client) -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.form().busy() {
            return;
        }
        let session = self.form().session.clone();
        let task = cx.spawn(async move |_, cx| {
            // Checked before the user is sent to the browser.
            session.client.writable()?;
            let server = session.client.server().to_owned();
            let fresh = signin::interactive(server, session.ws.email.clone(), cx).await?;
            cx.background_executor()
                .spawn(async move { work(&session, &fresh) })
                .await
        });
        self.run_task(cx, task, done);
    }

    fn run_task<T: 'static>(
        &mut self,
        cx: &mut Context<Self>,
        task: Task<Result<T, String>>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.form().busy.replace(true) {
            return;
        }
        self.form().error = None;
        cx.notify();
        let busy = self.form().busy.clone();
        finish(cx, Some(busy), task, done);
    }
}

/// Hands the result of `task` to the dialog, or shows its error.
fn finish<D: Dialog, T: 'static>(
    cx: &mut Context<D>,
    busy: Option<Rc<Cell<bool>>>,
    task: Task<Result<T, String>>,
    done: impl FnOnce(&mut D, T, &mut Context<D>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let result = task.await;
        if let Some(busy) = busy {
            busy.set(false);
        }
        this.update(cx, |this, cx| {
            match result {
                Ok(value) => done(this, value, cx),
                Err(err) => this.form().error = Some(err.into()),
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
}

impl Desktop {
    pub fn open_modal<D: Dialog>(
        &mut self,
        title: impl Into<SharedString>,
        width: f32,
        cx: &mut Context<Self>,
        build: impl FnOnce(Form, &mut Context<D>) -> D,
    ) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let (desktop, p2p) = (cx.weak_entity(), self.p2p.clone());
        let view = cx.new(|cx| {
            let form = Form::new(&desktop, session, p2p, cx);
            build(form, cx)
        });
        self.palette = None;
        self.modal = Some(Modal {
            title: title.into(),
            width,
            busy: view.update(cx, |view, _| view.form().busy.clone()),
            view: view.into(),
        });
        cx.notify();
    }

    pub fn close_modal(&mut self) {
        if self.modal.as_ref().is_some_and(|modal| !modal.busy.get()) {
            self.modal = None;
        }
    }

    pub fn render_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.modal.as_ref()?;
        let content = modal.view.clone();
        Some(frame(modal.title.clone(), modal.width, content, Self::close_modal, cx))
    }
}

/// A titled box over the window, which `close` takes away.
pub fn frame(
    title: impl Into<SharedString>,
    width: f32,
    content: impl IntoElement,
    close: fn(&mut Desktop),
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let title = title.into();
    let panel = v_flex()
        .mt(px(72.))
        .w(px(width))
        .px_5()
        .pt_4()
        .pb_5()
        .gap_2()
        .text_size(px(14.))
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.clone()),
                )
                .child(
                    icon_button(SharedString::from(format!("close-{title}")), IconName::X).on_click(cx.listener(
                        move |this, _, _, cx| {
                            close(this);
                            cx.notify();
                        },
                    )),
                ),
        )
        .child(content);
    let outside = cx.listener(move |this, _: &MouseDownEvent, _, cx| {
        close(this);
        cx.notify();
    });
    overlay(panel, outside, cx).into_any_element()
}

/// The buttons at the bottom of a dialog.
pub fn footer() -> Div {
    h_flex().justify_end().gap_2()
}

/// Picks one of `options`. `pick` gets the index.
pub fn choice(
    id: impl Into<ElementId>,
    options: Vec<SharedString>,
    selected: usize,
    disabled: bool,
    pick: impl Fn(&usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let button = Button::new(id)
        .ghost()
        .small()
        .label(options.get(selected).cloned().unwrap_or_default());
    if disabled {
        return button.disabled(true).into_any_element();
    }
    let pick = Rc::new(pick);
    button
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            options.iter().enumerate().fold(menu, |menu, (ix, option)| {
                let pick = pick.clone();
                menu.item(
                    PopupMenuItem::new(option.clone())
                        .checked(ix == selected)
                        .on_click(move |_, window, cx| pick(&ix, window, cx)),
                )
            })
        })
        .into_any_element()
}
