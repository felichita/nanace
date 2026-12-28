//! The search palette (⌘F): pages by title, pages by meaning, and actions.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::api::{PageSummary, SearchHit};
use crate::ui::{icon, palette, relative_time};
use crate::{Desktop, Session};

const SEARCH_DELAY: Duration = Duration::from_millis(250);
/// The server's search by meaning needs a few letters to work with.
const MIN_QUERY: usize = 3;
const SHOWN: usize = 8;

pub struct Palette {
    input: Entity<InputState>,
    selected: usize,
    hits: Vec<SearchHit>,
    searching: bool,
    search: Option<Task<()>>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

#[derive(Clone)]
enum Item {
    Page(PageSummary),
    Hit(SearchHit),
    New(Option<String>),
    Import,
    Claude,
    Graph,
}

/// Pages whose title or tag contains `query`, titles starting with it first;
/// without a query, the most recent ones.
fn matching<'a>(pages: impl Iterator<Item = &'a PageSummary>, query: &str) -> Vec<PageSummary> {
    let query = query.to_lowercase();
    let mut found: Vec<&PageSummary> = pages
        .filter(|p| p.title.to_lowercase().contains(&query) || p.tags.iter().any(|t| t.contains(&query)))
        .collect();
    if query.is_empty() {
        found.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    } else {
        found.sort_by_key(|p| !p.title.to_lowercase().starts_with(&query));
    }
    found.into_iter().take(SHOWN).cloned().collect()
}

impl Palette {
    fn items(&self, session: &Session, cx: &App) -> Vec<Item> {
        let query = self.input.read(cx).value().trim().to_owned();
        let pages = matching(session.pages(), &query);
        let hits: Vec<Item> = self
            .hits
            .iter()
            .filter(|h| !pages.iter().any(|p| p.id == h.context_id))
            .cloned()
            .map(Item::Hit)
            .collect();
        let writable = session.ws.teams.iter().any(|(t, _)| session.may_write(&t.id));
        pages
            .into_iter()
            .map(Item::Page)
            .chain(hits)
            .chain(writable.then(|| Item::New((!query.is_empty()).then_some(query))))
            .chain(writable.then_some(Item::Import))
            .chain([Item::Claude, Item::Graph])
            .collect()
    }
}

impl Desktop {
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let placeholder = format!("Search {}…", session.ws.org.name);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search(cx);
            }
        });
        self.palette = Some(Palette {
            input,
            selected: 0,
            hits: Vec::new(),
            searching: false,
            search: None,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        });
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(palette)) = (self.session.clone(), &mut self.palette) else {
            return;
        };
        let query = palette.input.read(cx).value().trim().to_owned();
        palette.selected = 0;
        palette.scroll.set_offset(Point::default());
        // Hits of another query would mislead.
        palette.hits.clear();
        palette.searching = query.chars().count() >= MIN_QUERY;
        // Dropping the old task cancels a search that is still waiting.
        palette.search = palette.searching.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SEARCH_DELAY).await;
                let hits = cx
                    .background_executor()
                    .spawn(async move { session.client.search(session.org(), &query) })
                    .await;
                this.update(cx, |this, cx| {
                    if let Some(palette) = &mut this.palette {
                        palette.searching = false;
                        // Titles still match without the search by meaning.
                        palette.hits = hits.unwrap_or_default();
                        cx.notify();
                    }
                })
                .ok();
            })
        });
        cx.notify();
    }

    /// Keys of the open palette, before its input sees them.
    pub fn palette_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (Some(session), Some(palette)) = (self.session.clone(), &mut self.palette) else {
            return false;
        };
        let items = palette.items(&session, cx);
        match key.key.as_str() {
            "escape" => self.palette = None,
            "down" => palette.selected = (palette.selected + 1) % items.len(),
            "up" => palette.selected = (palette.selected + items.len() - 1) % items.len(),
            "enter" => {
                if let Some(item) = items.get(palette.selected).cloned() {
                    self.choose(item, window, cx);
                }
            }
            _ => return false,
        }
        if let Some(palette) = &self.palette {
            palette.scroll.scroll_to_item(palette.selected);
        }
        cx.notify();
        true
    }

    fn choose(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        cx.notify();
        match item {
            Item::Page(page) => self.open(page.id, window, cx),
            Item::Hit(hit) => self.open(hit.context_id, window, cx),
            Item::New(title) => self.new_page(None, title, window, cx),
            Item::Import => self.open_import(window, cx),
            Item::Claude => self.open_claude(cx),
            Item::Graph => self.open_graph(None, window, cx),
        }
    }

    pub fn render_palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (session, state) = (self.session.clone()?, self.palette.as_ref()?);
        let colors = palette(cx);
        let blank = state.input.read(cx).value().trim().is_empty();
        let mut heading = "";
        let rows: Vec<AnyElement> = state
            .items(&session, cx)
            .into_iter()
            .enumerate()
            .map(|(ix, item)| {
                let group = match item {
                    Item::Page(_) if blank => "Recent",
                    Item::Page(_) => "Pages",
                    Item::Hit(_) => "By meaning",
                    Item::New(_) | Item::Import | Item::Claude | Item::Graph => "Actions",
                };
                let first = std::mem::replace(&mut heading, group) != group;
                let team = |id: &str| session.team(id).map(|t| t.name.clone()).unwrap_or_default();
                let small = || div().flex_none().text_size(px(12.)).text_color(colors.ink_3);
                let line = h_flex()
                    .id(ix)
                    .min_h(px(36.))
                    .px_2()
                    .gap(px(10.))
                    .rounded(px(6.))
                    .when(ix == state.selected, |el| el.bg(colors.hover))
                    .hover(|s| s.bg(colors.hover))
                    .on_click(cx.listener({
                        let item = item.clone();
                        move |this, _, window, cx| this.choose(item.clone(), window, cx)
                    }));
                let line = match item {
                    Item::Page(page) => line
                        .child(icon(IconName::FileText, 16., colors.ink_3))
                        .child(div().min_w_0().truncate().child(page.title))
                        .child(small().child(team(&page.team_id)))
                        .child(small().ml_auto().child(relative_time(&page.updated_at))),
                    Item::Hit(hit) => line
                        .py_2()
                        .items_start()
                        .child(icon(IconName::Sparkles, 16., colors.accent))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(div().min_w_0().truncate().child(hit.title))
                                        .child(small().child(team(&hit.team_id))),
                                )
                                .child(
                                    div()
                                        .line_clamp(2)
                                        .text_size(px(12.))
                                        .text_color(colors.ink_3)
                                        .child(hit.snippet.replace('\n', " ")),
                                ),
                        ),
                    Item::New(title) => {
                        line.child(icon(IconName::Plus, 16., colors.ink_3))
                            .child(div().min_w_0().truncate().child(match title {
                                Some(title) => format!("New page “{title}”"),
                                None => "New page".to_owned(),
                            }))
                    }
                    Item::Import => line
                        .child(icon(IconName::BrainCircuit, 16., colors.ink_3))
                        .child("Import Claude memory"),
                    Item::Claude => line
                        .child(icon(IconName::Plug, 16., colors.ink_3))
                        .child("Connect to Claude"),
                    Item::Graph => line
                        .child(icon(IconName::Network, 16., colors.ink_3))
                        .child("Open graph"),
                };
                v_flex()
                    .when(first, |el| el.child(small().px_2().py_1p5().child(group)))
                    .child(line)
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.4))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.palette = None;
                        cx.notify();
                    }),
                )
                .child(
                    v_flex()
                        .mx_auto()
                        .mt(relative(0.1))
                        .w(px(620.))
                        .rounded(px(12.))
                        .overflow_hidden()
                        .bg(colors.popover)
                        .border_1()
                        .border_color(colors.line)
                        .shadow_xl()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .h(px(48.))
                                .px_4()
                                .gap_2()
                                .border_b_1()
                                .border_color(colors.line)
                                .child(icon(IconName::Search, 18., colors.ink_3))
                                .child(div().flex_1().child(Input::new(&state.input).appearance(false)))
                                .when(state.searching, |el| {
                                    el.child(div().text_size(px(12.)).text_color(colors.ink_3).child("Searching…"))
                                }),
                        )
                        .child(
                            v_flex()
                                .id("results")
                                .max_h(px(420.))
                                .overflow_y_scroll()
                                .track_scroll(&state.scroll)
                                .p_1p5()
                                .children(rows),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{PageSummary, matching};

    fn page(title: &str, tag: &str, updated_at: &str) -> PageSummary {
        PageSummary {
            id: title.to_owned(),
            team_id: String::new(),
            title: title.to_owned(),
            tags: vec![tag.to_owned()],
            updated_at: updated_at.to_owned(),
        }
    }

    #[test]
    fn titles_that_start_with_the_query_come_first() {
        let pages = [
            page("My billing", "x", "2026-03"),
            page("Billing API", "x", "2026-01"),
            page("Ledger", "billing", "2026-02"),
            page("Other", "x", "2026-04"),
        ];
        let titles = |query| {
            matching(pages.iter(), query)
                .into_iter()
                .map(|p| p.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles("BILL"), ["Billing API", "My billing", "Ledger"]);
        assert_eq!(titles(""), ["Other", "My billing", "Ledger", "Billing API"]);
        assert!(titles("nothing").is_empty());
    }
}
