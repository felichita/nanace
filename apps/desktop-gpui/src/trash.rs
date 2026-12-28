//! The trash: restore pages or delete them for good.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::api::TrashItem;
use crate::ui::{icon, palette, relative_time};
use crate::{Desktop, icon_button};

pub struct Trash {
    filter: Entity<InputState>,
    items: Option<Result<Vec<TrashItem>, SharedString>>,
    /// Asked about before it is deleted for good.
    confirm: Option<TrashItem>,
    _subscription: Subscription,
}

impl Desktop {
    pub fn open_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search pages in Trash"));
        filter.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.observe(&filter, |_, _, cx| cx.notify());
        self.trash = Some(Trash {
            filter,
            items: None,
            confirm: None,
            _subscription: subscription,
        });
        self.load_trash(cx);
        cx.notify();
    }

    fn load_trash(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let request = cx
            .background_executor()
            .spawn(async move { session.client.trash(session.org()) });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                if let Some(trash) = &mut this.trash {
                    trash.items = Some(result.map_err(|err| err.to_string().into()));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Closes the question if it is open, else the trash.
    pub fn close_trash_layer(&mut self) {
        if self.trash.as_mut().is_none_or(|t| t.confirm.take().is_none()) {
            self.trash = None;
        }
    }

    fn purge(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if let Some(trash) = &mut self.trash {
            trash.confirm = None;
        }
        if !self.check_writable(cx) {
            return;
        }
        // Its "Undo" may be about this page.
        self.toast = None;
        let request = cx
            .background_executor()
            .spawn(async move { session.client.purge(session.org(), &id) });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.show_toast(format!("Could not delete: {err}"), None, cx);
                }
                this.load_trash(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn render_trash(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (session, trash) = (self.session.clone()?, self.trash.as_ref()?);
        let colors = palette(cx);
        let filter = trash.filter.read(cx).value().trim().to_lowercase();
        let note = |text: SharedString| {
            v_flex()
                .p_8()
                .gap_2()
                .items_center()
                .text_color(colors.ink_3)
                .child(icon(IconName::Trash, 28., colors.ink_3))
                .child(text)
                .into_any_element()
        };
        let list: Vec<AnyElement> = match &trash.items {
            None => vec![note("Loading…".into())],
            Some(Err(err)) => vec![note(err.clone())],
            Some(Ok(items)) => {
                let rows: Vec<AnyElement> = items
                    .iter()
                    .filter(|t| t.title.to_lowercase().contains(&filter))
                    .enumerate()
                    .map(|(ix, item)| {
                        let (id, asked) = (item.id.clone(), item.clone());
                        let team = session.team(&item.team_id).map(|t| t.name.clone()).unwrap_or_default();
                        h_flex()
                            .h(px(44.))
                            .flex_none()
                            .px_2()
                            .gap_2()
                            .rounded(px(6.))
                            .hover(|s| s.bg(colors.hover))
                            .child(icon(IconName::FileText, 16., colors.ink_3))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(item.title.clone()))
                                    .child(div().truncate().text_size(px(12.)).text_color(colors.ink_3).child(
                                        format!(
                                            "{team} · deleted {} by {}",
                                            relative_time(&item.deleted_at),
                                            item.deleted_by_email
                                        ),
                                    )),
                            )
                            .child(
                                icon_button(("restore", ix), IconName::RotateCcw)
                                    .tooltip("Restore")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.restore_page(id.clone(), window, cx);
                                    })),
                            )
                            .child(
                                icon_button(("purge", ix), IconName::Trash)
                                    .tooltip("Delete forever")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(trash) = &mut this.trash {
                                            trash.confirm = Some(asked.clone());
                                        }
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    })
                    .collect();
                if rows.is_empty() {
                    vec![note(
                        if filter.is_empty() {
                            "Trash is empty"
                        } else {
                            "No matches in Trash"
                        }
                        .into(),
                    )]
                } else {
                    rows
                }
            }
        };
        let content = v_flex()
            .child(
                h_flex()
                    .mb_3()
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .bg(colors.hover)
                    .child(icon(IconName::Search, 14., colors.ink_3))
                    .child(div().flex_1().child(Input::new(&trash.filter).appearance(false))),
            )
            .child(
                v_flex()
                    .id("trash-items")
                    .min_h(px(120.))
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .children(list),
            )
            .child(
                div()
                    .mt_3()
                    .text_size(px(12.))
                    .text_color(colors.ink_3)
                    .child("Pages in Trash are hidden from search, the graph and Claude. Restoring brings back the page with its links."),
            );
        let confirm = trash.confirm.as_ref().map(|item| {
            let id = item.id.clone();
            let content = v_flex()
                .gap_4()
                .child(div().text_color(colors.ink_2).child(format!(
                    "“{}” will be permanently deleted. This cannot be undone.",
                    item.title
                )))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel")
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_trash_layer();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("purge")
                                .danger()
                                .label("Delete forever")
                                .on_click(cx.listener(move |this, _, _, cx| this.purge(id.clone(), cx))),
                        ),
                );
            self.dialog("Delete forever?", 400., content, cx)
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .child(self.dialog("Trash", 560., content, cx))
                .children(confirm),
        )
    }

    /// A titled box over a dimmed window; a click outside closes it.
    fn dialog(&self, title: &'static str, width: f32, content: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.close_trash_layer();
            cx.notify();
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.4))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| close(this, cx)))
            .child(
                v_flex()
                    .mx_auto()
                    .mt(relative(0.1))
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .justify_between()
                            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(
                                icon_button(title, IconName::X)
                                    .on_click(cx.listener(move |this, _, _, cx| close(this, cx))),
                            ),
                    )
                    .child(div().when(width > 500., |el| el.min_h(px(200.))).child(content)),
            )
            .into_any_element()
    }
}
