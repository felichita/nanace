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
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::api::ApiError;
use crate::ui::{initial, palette};
use crate::{Desktop, Session, icon_button};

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
    pub desktop: WeakEntity<Desktop>,
    /// Follows the window's session.
    pub session: Arc<Session>,
    pub error: Option<SharedString>,
    busy: Rc<Cell<bool>>,
    _subscription: Subscription,
}

impl Form {
    pub fn new<D: Dialog>(desktop: &Entity<Desktop>, session: Arc<Session>, cx: &mut Context<D>) -> Self {
        let subscription = cx.observe(desktop, |this, desktop, cx| {
            if let Some(session) = desktop.read(cx).session.clone() {
                this.form().session = session;
            }
            cx.notify();
        });
        Self {
            desktop: desktop.downgrade(),
            session,
            error: None,
            busy: Rc::default(),
            _subscription: subscription,
        }
    }

    pub fn busy(&self) -> bool {
        self.busy.get()
    }

    /// Reloads the window's teams and pages after a change.
    pub fn refresh(&self, cx: &mut App) {
        self.desktop.update(cx, |desktop, cx| desktop.refresh(cx)).ok();
    }

    pub fn close(&self, cx: &mut App) {
        self.desktop
            .update(cx, |desktop, cx| {
                desktop.modal = None;
                cx.notify();
            })
            .ok();
    }

    pub fn render_error(&self, cx: &App) -> Option<Div> {
        self.error.clone().map(|err| note(err, true, cx))
    }
}

pub trait Dialog: Render + Sized {
    fn form(&mut self) -> &mut Form;

    /// Loads something with a blocking `work` off the main thread.
    fn load<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session) -> Result<T, ApiError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let session = self.form().session.clone();
        let task = cx
            .background_executor()
            .spawn(async move { work(&session).map_err(|err| err.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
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

    /// Changes something: one at a time, and the dialog stays open meanwhile.
    fn run<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Session) -> Result<T, ApiError> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let session = self.form().session.clone();
        let task = cx
            .background_executor()
            .spawn(async move { work(&session).map_err(|err| err.to_string()) });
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
        cx.spawn(async move |this, cx| {
            let result = task.await;
            busy.set(false);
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
        let desktop = cx.entity();
        let view = cx.new(|cx| {
            let form = Form::new(&desktop, session, cx);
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
        let close = cx.listener(|this, _: &(), _, cx| {
            this.close_modal();
            cx.notify();
        });
        Some(frame(modal.title.clone(), modal.width, modal.view.clone(), close, cx))
    }
}

/// A titled box over a dimmed window; a click outside closes it.
pub fn frame(
    title: SharedString,
    width: f32,
    content: impl IntoElement,
    close: impl Fn(&(), &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = palette(cx);
    let close = Rc::new(close);
    let outside = close.clone();
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(black().opacity(0.4))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| outside(&(), window, cx))
        .child(
            v_flex()
                .mx_auto()
                .mt(px(72.))
                .w(px(width))
                .px_5()
                .pt_4()
                .pb_5()
                .gap_2()
                .rounded(px(12.))
                .bg(colors.popover)
                .border_1()
                .border_color(colors.line)
                .shadow_xl()
                .text_size(px(14.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                            icon_button(SharedString::from(format!("close-{title}")), IconName::X)
                                .on_click(move |_, window, cx| close(&(), window, cx)),
                        ),
                )
                .child(content),
        )
        .into_any_element()
}

/// A coloured line of text, for errors and results.
pub fn note(text: impl Into<SharedString>, error: bool, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .px_3()
        .py_2()
        .rounded(px(6.))
        .text_size(px(13.))
        .map(|el| {
            if error {
                el.bg(colors.danger.opacity(0.1)).text_color(colors.danger)
            } else {
                el.bg(colors.chip).text_color(colors.ink_2)
            }
        })
        .child(text.into())
}

/// Small grey text under a control.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .text_color(palette(cx).ink_3)
        .child(text.into())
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

/// The first letter of a person's name in a circle.
pub fn avatar(name: &str, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .size(px(28.))
        .justify_center()
        .rounded_full()
        .bg(palette(cx).active)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(initial(name))
}

/// A line of a list with a grey second line under its name.
pub fn two_lines(first: impl Into<SharedString>, second: impl Into<SharedString>, cx: &App) -> Div {
    let second = second.into();
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().child(first.into()))
        .when(!second.is_empty(), |el| el.child(hint(second, cx).truncate()))
}
