//! The start page: a greeting and the recently edited pages.

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use crate::ui::{icon, palette, relative_time, team_icon};
use crate::{Desktop, crumb};

const RECENT: usize = 12;

fn greeting(hour: i8) -> &'static str {
    match hour {
        5..12 => "Good morning",
        12..18 => "Good afternoon",
        _ => "Good evening",
    }
}

impl Desktop {
    pub fn render_home(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let mut recent: Vec<_> = session.pages().collect();
        recent.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        recent.truncate(RECENT);
        let name = session.ws.email.split('@').next().unwrap_or_default().to_owned();
        let sidebar = if self.sidebar_open { self.sidebar_width + 4. } else { 0. };
        let width = (window.viewport_size().width.as_f32() - sidebar).min(900.) - 96.;
        // As many cards of at least 160 px as fit, 16 px apart.
        let columns = ((width + 16.) / 176.).floor().max(1.) as u16;
        let cards = recent.iter().enumerate().map(|(ix, page)| {
            let id = page.id.clone();
            v_flex()
                .id(ix)
                .h(px(148.))
                .rounded(px(16.))
                .overflow_hidden()
                .bg(colors.sidebar)
                .border_1()
                .border_color(colors.line)
                .hover(|s| s.shadow_lg())
                .child(
                    div()
                        .relative()
                        .h(px(52.))
                        .rounded_t(px(15.))
                        .flex_none()
                        .bg(colors.hover)
                        .child(div().absolute().left_4().bottom(px(-12.)).child(icon(
                            IconName::FileText,
                            26.,
                            colors.ink_2,
                        ))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p_4()
                        .pt_5()
                        .justify_between()
                        .child(
                            div()
                                .line_clamp(2)
                                .text_size(px(14.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(page.title.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_size(px(12.))
                                .text_color(colors.ink_3)
                                .children(session.team(&page.team_id).map(|t| team_icon(&t.id, &t.name, 14.)))
                                .child(relative_time(&page.updated_at)),
                        ),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)))
                .into_any_element()
        });
        let cards: Vec<AnyElement> = cards.collect();
        let empty = cards.is_empty();
        v_flex()
            .size_full()
            .child(self.topbar(crumb(IconName::House, "Home", cx), div(), cx))
            .child(
                div().id("home").flex_1().min_h_0().overflow_y_scroll().child(
                    v_flex()
                        .w_full()
                        .max_w(px(900.))
                        .mx_auto()
                        .px_12()
                        .pt_16()
                        .pb_24()
                        .child(
                            div()
                                .mb_12()
                                .text_center()
                                .text_size(px(32.))
                                .line_height(px(40.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{}, {name}", greeting(jiff::ZonedDateTime::now().hour()))),
                        )
                        .child(
                            h_flex()
                                .mb_3()
                                .gap_1p5()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.ink_2)
                                .child(icon(IconName::Clock, 13., colors.ink_2))
                                .child("Recently edited"),
                        )
                        .child(if empty {
                            div()
                                .text_color(colors.ink_3)
                                .child("No pages yet. Create one from the sidebar.")
                        } else {
                            div().grid().grid_cols(columns).gap_4().children(cards)
                        }),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::greeting;

    #[test]
    fn the_greeting_follows_the_clock() {
        for (hour, text) in [(4, "evening"), (5, "morning"), (12, "afternoon"), (18, "evening")] {
            assert!(greeting(hour).ends_with(text), "{hour}");
        }
    }
}
