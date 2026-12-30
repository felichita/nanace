//! The trash: restore pages or delete them for good.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    v_flex,
};
use gpui_kit::*;

use crate::Desktop;
use crate::api::TrashItem;
use crate::dialog::{footer, frame};
use crate::ui::{hint, icon, icon_button, palette, relative_time, search_field, two_lines};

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
        self.load_trash(window, cx);
        cx.notify();
    }

    fn load_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(
            window,
            cx,
            |s| s.client.trash(s.org()),
            |this, result, _, cx| {
                if let Some(trash) = &mut this.trash {
                    trash.items = Some(result.map_err(Into::into));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Closes the question if it is open, else the trash.
    pub fn close_trash_layer(&mut self) {
        if self.trash.as_mut().is_none_or(|t| t.confirm.take().is_none()) {
            self.trash = None;
        }
    }

    fn purge(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(trash) = &mut self.trash {
            trash.confirm = None;
        }
        if !self.check_writable(cx) {
            return;
        }
        // Its "Undo" may be about this page.
        self.toast = None;
        self.request(
            window,
            cx,
            move |s| s.client.purge(s.org(), &id),
            |this, result, window, cx| {
                if let Err(err) = result {
                    this.show_toast(format!("Could not delete: {err}"), None, cx);
                }
                this.load_trash(window, cx);
            },
        )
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
                        let about = format!(
                            "{} · deleted {} by {}",
                            session.team_name(&item.team_id),
                            relative_time(&item.deleted_at),
                            item.deleted_by_email
                        );
                        h_flex()
                            .h(px(44.))
                            .flex_none()
                            .px_2()
                            .gap_2()
                            .rounded(px(6.))
                            .hover(|s| s.bg(colors.hover))
                            .child(icon(IconName::FileText, 16., colors.ink_3))
                            .child(two_lines(item.title.clone(), about, cx))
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
                search_field(&trash.filter, 14., cx)
                    .mb_3()
                    .px_2()
                    .rounded(px(6.))
                    .bg(colors.hover),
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
                hint(
                    "Pages in Trash are hidden from search, the graph and Claude. Restoring brings back the page with its links.",
                    cx,
                )
                .mt_3(),
            );
        let confirm =
            trash.confirm.as_ref().map(|item| {
                let id = item.id.clone();
                let content =
                    v_flex()
                        .gap_4()
                        .child(div().text_color(colors.ink_2).child(format!(
                            "“{}” will be permanently deleted. This cannot be undone.",
                            item.title
                        )))
                        .child(
                            footer()
                                .child(
                                    Button::new("cancel")
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_trash_layer();
                                            cx.notify();
                                        })),
                                )
                                .child(Button::new("purge").danger().label("Delete forever").on_click(
                                    cx.listener(move |this, _, window, cx| this.purge(id.clone(), window, cx)),
                                )),
                        );
                frame("Delete forever?", 400., content, Self::close_trash_layer, cx)
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .child(frame("Trash", 560., content, Self::close_trash_layer, cx))
                .children(confirm),
        )
    }
}
