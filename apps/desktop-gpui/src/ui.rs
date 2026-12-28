//! Colors and small elements shared by the views, matching `styles.css` and
//! `ui.tsx` of the Tauri app.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use jiff::Timestamp;

/// The palette of the Tauri app.
#[derive(Clone, Copy)]
pub struct Palette {
    pub surface: Hsla,
    pub sidebar: Hsla,
    pub ink: Hsla,
    pub ink_2: Hsla,
    pub ink_3: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub line: Hsla,
    pub popover: Hsla,
    pub accent: Hsla,
    pub danger: Hsla,
    pub chip: Hsla,
}

impl Palette {
    fn new(dark: bool) -> Self {
        let c = |hex: u32| Hsla::from(rgba(hex));
        if dark {
            Self {
                surface: c(0x191919ff),
                sidebar: c(0x202020ff),
                ink: c(0xffffffcf),
                ink_2: c(0xffffff75),
                ink_3: c(0xffffff47),
                hover: c(0xffffff0e),
                active: c(0xffffff17),
                line: c(0xffffff18),
                popover: c(0x252525ff),
                accent: c(0x2383e2ff),
                danger: c(0xeb5757ff),
                chip: c(0xffffff18),
            }
        } else {
            Self {
                surface: c(0xffffffff),
                sidebar: c(0xf8f8f7ff),
                ink: c(0x37352fff),
                ink_2: c(0x37352fa6),
                ink_3: c(0x37352f73),
                hover: c(0x37352f0f),
                active: c(0x37352f1a),
                line: c(0x37352f17),
                popover: c(0xffffffff),
                accent: c(0x2383e2ff),
                danger: c(0xeb5757ff),
                chip: c(0xe3e2e080),
            }
        }
    }
}

pub fn palette(cx: &App) -> Palette {
    Palette::new(Theme::global(cx).is_dark())
}

/// Follows the system appearance with the app's own colors.
pub fn apply_theme(window: &Window, cx: &mut App) {
    let mode = ThemeMode::from(window.appearance());
    Theme::change(mode, None, cx);
    let p = Palette::new(mode.is_dark());
    Theme::update(cx, |theme| {
        theme.colors.background = p.surface;
        theme.colors.foreground = p.ink;
        theme.colors.muted_foreground = p.ink_2;
        theme.colors.border = p.line;
        theme.colors.popover = p.popover;
        theme.colors.popover_foreground = p.ink;
        theme.colors.accent = p.hover;
        theme.colors.accent_foreground = p.ink;
        theme.colors.primary = p.accent;
        theme.colors.primary_foreground = white();
        theme.colors.button_primary = p.accent;
        theme.colors.button_primary_foreground = white();
        theme.colors.button_primary_hover = p.accent.opacity(0.9);
        theme.colors.link = p.ink;
        theme.colors.switch = p.active;
        theme.colors.danger = p.danger;
        theme.radius = px(6.);
    });
}

const TEAM_COLORS: [u32; 8] = [
    0xd9730d, 0x0f7b6c, 0x2383e2, 0x9065b0, 0xc14c8a, 0xdfab01, 0xe03e3e, 0x64473a,
];

/// The same color the Tauri app gives a team.
pub fn team_color(id: &str) -> Hsla {
    let hash = id
        .encode_utf16()
        .fold(0u32, |h, ch| h.wrapping_mul(31).wrapping_add(u32::from(ch)));
    rgb(TEAM_COLORS[hash as usize % TEAM_COLORS.len()]).into()
}

pub fn initial(name: &str) -> SharedString {
    name.chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default()
        .into()
}

pub fn team_icon(id: &str, name: &str, size: f32) -> Div {
    h_flex()
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded(px(4.))
        .bg(team_color(id))
        .text_color(white())
        .text_size(px(size * 0.55))
        .line_height(px(size))
        .font_weight(FontWeight::SEMIBOLD)
        .child(initial(name))
}

/// Text on one line, cut with an ellipsis where the room ends.
pub fn one_line(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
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
        .child(one_line(first))
        .when(!second.is_empty(), |el| el.child(hint(second, cx).truncate()))
}

/// Highlights the open line of a list, and others under the pointer.
pub fn selectable<E: InteractiveElement + Styled>(el: E, active: bool, cx: &App) -> E {
    let colors = palette(cx);
    if active {
        el.bg(colors.active)
    } else {
        el.hover(|s| s.bg(colors.hover))
    }
}

/// `panel` as a box over the dimmed window; a click outside calls `close`.
pub fn overlay(panel: Div, close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(black().opacity(0.4))
        .on_mouse_down(MouseButton::Left, close)
        .child(
            panel
                .mx_auto()
                .rounded(px(12.))
                .bg(colors.popover)
                .border_1()
                .border_color(colors.line)
                .shadow_xl()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
        )
}

/// A field that filters or searches, without a frame of its own.
pub fn search_field(input: &Entity<InputState>, icon_size: f32, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .child(icon(IconName::Search, icon_size, palette(cx).ink_3))
        .child(div().flex_1().child(Input::new(input).appearance(false)))
}

/// Lets the user move the window by an empty part of `el`.
pub fn drag_area(el: Div) -> Div {
    el.on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.titlebar_double_click();
        } else {
            window.start_window_move();
        }
    })
}

/// How a shortcut is written here: ⌘F, or Ctrl+F.
pub fn shortcut(key: &str) -> String {
    let command = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
    format!("{command}{key}")
}

pub fn icon_button(id: impl Into<ElementId>, icon: IconName) -> Button {
    Button::new(id).ghost().small().icon(Icon::new(icon))
}

pub fn crumb(icon: IconName, label: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .min_w_0()
        .gap_1p5()
        .px_1p5()
        .child(self::icon(icon, 14., palette(cx).ink_2))
        .child(one_line(label))
}

pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

/// "5m ago", or a date after a month.
pub fn relative_time(timestamp: &str) -> SharedString {
    timestamp
        .parse::<Timestamp>()
        .map(|then| relative(then, Timestamp::now()))
        .unwrap_or_default()
        .into()
}

fn relative(then: Timestamp, now: Timestamp) -> String {
    let seconds = now.as_second() - then.as_second();
    let round = |unit: i64| (seconds + unit / 2) / unit;
    if seconds < 60 {
        "just now".to_owned()
    } else if round(60) < 60 {
        format!("{}m ago", round(60))
    } else if round(3600) < 24 {
        format!("{}h ago", round(3600))
    } else if round(86_400) < 30 {
        format!("{}d ago", round(86_400))
    } else {
        then.to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%b %-d, %Y")
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{Timestamp, relative, relative_time};

    #[test]
    fn times_read_like_in_the_tauri_app() {
        let now: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
        for (then, text) in [
            ("2026-12-28T11:59:30Z", "just now"),
            ("2026-12-28T11:55:00Z", "5m ago"),
            ("2026-12-28T09:00:00Z", "3h ago"),
            ("2026-12-26T12:00:00Z", "2d ago"),
        ] {
            assert_eq!(relative(then.parse().unwrap(), now), text);
        }
        assert!(relative("2026-10-05T12:00:00Z".parse().unwrap(), now).starts_with("Oct 5"));
        assert_eq!(relative_time("nonsense"), "");
    }
}
