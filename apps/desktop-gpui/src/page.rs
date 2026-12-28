//! One page: header, title, tags, the editor, and what it is linked with.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Sizable as _, button::Button, h_flex, input::Input, v_flex};
use gpui_kit::{prelude::FluentBuilder as _, *};
use markdown_editor::{BlockEditor, EditorToolbar};
use nanace_core::validate::is_protected_title;

use crate::api::LinkedPage;
use crate::ui::{icon, palette, relative_time, team_icon};
use crate::{Desktop, Status, crumb, icon_button, wiki};

/// Text lines up with the editor's, which leaves room for block handles.
const GUTTER: f32 = 54.;

impl Desktop {
    fn render_connections(
        &self,
        name: IconName,
        title: &'static str,
        pages: &[LinkedPage],
        empty: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let rows: Vec<AnyElement> = pages
            .iter()
            .enumerate()
            .map(|(ix, page)| {
                let id = page.id.clone();
                h_flex()
                    .id((title, ix))
                    .h(px(28.))
                    .px_1p5()
                    .gap_1p5()
                    .rounded(px(6.))
                    .hover(|s| s.bg(colors.hover))
                    .child(icon(IconName::FileText, 14., colors.ink_3))
                    .child(div().flex_1().min_w_0().truncate().child(page.title.clone()))
                    .children(page.score.map(|score| {
                        div()
                            .text_size(px(12.))
                            .text_color(colors.ink_3)
                            .child(format!("{:.0}%", score * 100.))
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .mb_1()
                    .gap_1p5()
                    .px_1p5()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.ink_3)
                    .child(icon(name, 12., colors.ink_3))
                    .child(title),
            )
            .when(rows.is_empty(), |el| {
                el.child(div().px_1p5().text_size(px(13.)).text_color(colors.ink_3).child(empty))
            })
            .children(rows)
    }

    fn render_tags(&self, editable: bool, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let tags: Vec<AnyElement> = self
            .tags
            .iter()
            .enumerate()
            .map(|(ix, tag)| {
                let removed = tag.clone();
                h_flex()
                    .gap_1()
                    .px_2()
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(colors.chip)
                    .text_size(px(13.))
                    .text_color(colors.ink_2)
                    .child(tag.clone())
                    .when(editable, |el| {
                        el.child(
                            div()
                                .id(("remove-tag", ix))
                                .child(icon(IconName::X, 12., colors.ink_3))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.remove_tag(&removed, window, cx);
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        h_flex()
            .flex_wrap()
            .px(px(GUTTER))
            .mt_2()
            .mb_3()
            .gap_1()
            .children(tags)
            .when(editable, |el| {
                el.child(
                    div()
                        .w(px(120.))
                        .child(Input::new(&self.new_tag).appearance(false).small().px_1()),
                )
            })
    }

    pub fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(page) = &self.page else {
            let text = match &self.status {
                Status::Failed(err) => err.clone(),
                _ => "Loading…".into(),
            };
            return v_flex()
                .size_full()
                .child(self.topbar(div(), div(), cx))
                .child(
                    h_flex()
                        .flex_1()
                        .w_full()
                        .justify_center()
                        .text_color(colors.ink_3)
                        .child(text),
                )
                .into_any_element();
        };
        let id = page.id.clone();
        let editable = self.may_edit();
        let session = self.session.as_ref();
        let deletable = session.is_some_and(|s| s.may_change(&page.team_id, &page.title));
        let team = session.and_then(|s| s.team(&page.team_id));
        let title = self.title.read(cx).value();
        let title = if title.trim().is_empty() {
            "Untitled".into()
        } else {
            title
        };
        let (failed, status): (Option<SharedString>, SharedString) = match &self.status {
            Status::Failed(err) => (Some(err.clone()), "Not saved".into()),
            Status::Saving => (None, "Saving…".into()),
            _ => (None, format!("Edited {}", relative_time(&page.updated_at)).into()),
        };
        let note = if session.is_some_and(|s| s.client.readonly) {
            "Read-only"
        } else if is_protected_title(&page.title) {
            "Only the teamspace owner can edit"
        } else {
            "Can view"
        };
        let left = h_flex()
            .min_w_0()
            .gap_1()
            .children(team.map(|t| {
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .px_1p5()
                    .child(team_icon(&t.id, &t.name, 16.))
                    .child(t.name.clone())
            }))
            .child(div().text_color(colors.ink_3).child("/"))
            .child(crumb(IconName::FileText, title, cx));
        let focus = id.clone();
        let right = h_flex()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .text_color(if failed.is_some() { colors.danger } else { colors.ink_3 })
                    .child(status),
            )
            .when(!editable, |el| {
                el.child(
                    h_flex()
                        .gap_1()
                        .px_2()
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(colors.chip)
                        .text_size(px(12.))
                        .text_color(colors.ink_2)
                        .child(icon(IconName::Eye, 12., colors.ink_2))
                        .child(note),
                )
            })
            .child(
                icon_button("show-in-graph", IconName::Network)
                    .tooltip("Show in graph")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_graph(Some(focus.clone()), window, cx);
                    })),
            )
            .child(self.page_menu("open-page-menu", id.clone(), deletable, cx));
        let front_matter = wiki::split_front_matter(&page.content).0.trim().to_owned();
        v_flex()
            .size_full()
            .child(self.topbar(left, right, cx))
            .when_some(failed, |el, err| {
                el.child(
                    h_flex()
                        .w_full()
                        .max_w(px(816.))
                        .mx_auto()
                        .px_4()
                        .py_2()
                        .gap_3()
                        .rounded(px(6.))
                        .bg(colors.danger.opacity(0.1))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(format!("Your latest edits were not saved: {err}")),
                        )
                        .child(Button::new("retry").small().label("Retry").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.status = Status::Idle;
                                this.save(window, cx);
                            },
                        )))
                        .child(
                            Button::new("reload")
                                .small()
                                .label("Discard and reload")
                                .on_click(cx.listener(move |this, _, window, cx| this.load(id.clone(), window, cx))),
                        ),
                )
            })
            .when(editable, |el| {
                el.child(
                    div()
                        .flex_none()
                        .w_full()
                        .max_w(px(816.))
                        .mx_auto()
                        .child(EditorToolbar::new(&self.editor)),
                )
            })
            .child(
                div()
                    .id("page")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(816.))
                            .mx_auto()
                            .pt(px(if editable { 36. } else { 72. }))
                            .pb(relative(0.3))
                            .child(
                                div()
                                    .px(px(GUTTER))
                                    .text_size(px(38.))
                                    .line_height(px(48.))
                                    .font_weight(FontWeight::BOLD)
                                    .child(if editable {
                                        Input::new(&self.title)
                                            .appearance(false)
                                            .px_0()
                                            .h(px(52.))
                                            .text_size(px(38.))
                                            .line_height(px(48.))
                                            .font_weight(FontWeight::BOLD)
                                            .into_any_element()
                                    } else {
                                        // A disabled input would be grey.
                                        div().py(px(2.)).child(page.title.clone()).into_any_element()
                                    }),
                            )
                            .child(self.render_tags(editable, cx))
                            .when(!front_matter.is_empty(), |el| {
                                el.child(
                                    div()
                                        .mx(px(GUTTER))
                                        .mb_4()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(6.))
                                        .bg(colors.chip)
                                        .text_size(px(12.))
                                        .text_color(colors.ink_2)
                                        .child(front_matter),
                                )
                            })
                            .child(
                                // The editor itself follows links on ⌘-click only.
                                div()
                                    .id("page-links")
                                    // It also keeps the clicks to itself.
                                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                                        this.pressed = Some(event.position);
                                    }))
                                    .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, window, cx| {
                                        this.click_page_link(event, window, cx);
                                    }))
                                    .child(BlockEditor::new(&self.editor).px(px(GUTTER))),
                            )
                            .child(
                                h_flex()
                                    .items_start()
                                    .mx(px(GUTTER))
                                    .mt_16()
                                    .pt_6()
                                    .gap_6()
                                    .border_t_1()
                                    .border_color(colors.line)
                                    .child(self.render_connections(
                                        IconName::ArrowUpRight,
                                        "Backlinks",
                                        &self.links.backlinks,
                                        "No pages link here.",
                                        cx,
                                    ))
                                    .child(self.render_connections(
                                        IconName::Link2,
                                        "Links",
                                        &self.links.outgoing,
                                        "No links on this page.",
                                        cx,
                                    ))
                                    .child(self.render_connections(
                                        IconName::Sparkles,
                                        "Related",
                                        &self.links.related,
                                        "Nothing similar yet.",
                                        cx,
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    }
}
