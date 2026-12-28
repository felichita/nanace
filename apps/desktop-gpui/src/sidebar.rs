//! The sidebar: workspace menu, navigation, and the page tree by teamspace.

use std::ops::Range;

use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use gpui_kit::assets::IconName;

use crate::ui::{drag_area, hint, icon, icon_button, initial, one_line, palette, selectable, shortcut, team_icon};
use crate::{Desktop, Route};

const ROW_HEIGHT: f32 = 30.;

/// A line of the page tree: indices into the session's teams and pages.
#[derive(Clone, Copy)]
enum Row {
    Team(usize),
    Page(usize, usize),
    Empty,
}

fn menu_item(
    window: &Entity<Desktop>,
    label: &'static str,
    name: IconName,
    run: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + 'static,
) -> PopupMenuItem {
    let desktop = window.clone();
    PopupMenuItem::new(label)
        .icon(Icon::new(name))
        .on_click(move |_, window, cx| desktop.update(cx, |this, cx| run(this, window, cx)))
}

impl Desktop {
    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (t, (team, pages)) in self.session.iter().flat_map(|s| s.ws.teams.iter().enumerate()) {
            rows.push(Row::Team(t));
            if self.collapsed.contains(&team.id) {
                continue;
            }
            rows.extend((0..pages.len()).map(|p| Row::Page(t, p)));
            if pages.is_empty() {
                rows.push(Row::Empty);
            }
        }
        rows
    }

    /// A clickable line of the sidebar outside the page tree.
    fn nav_row(
        &self,
        name: IconName,
        label: &'static str,
        active: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let colors = palette(cx);
        let row = h_flex()
            .id(label)
            .h(px(ROW_HEIGHT))
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .text_color(if active { colors.ink } else { colors.ink_2 })
            .when(active, |el| el.font_weight(FontWeight::MEDIUM));
        selectable(row, active, cx)
            .child(
                h_flex()
                    .w(px(20.))
                    .flex_none()
                    .justify_center()
                    .child(icon(name, 16., colors.ink_2)),
            )
            .child(one_line(label).flex_1())
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
    }

    fn render_rows(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rows = self.rows();
        range
            .filter_map(|ix| Some(self.render_row(ix, *rows.get(ix)?, cx)))
            .collect()
    }

    fn render_row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        // The line's buttons show while the pointer is over it.
        let group = SharedString::from(format!("row-{ix}"));
        let line = h_flex()
            .id(ix)
            .group(group.clone())
            .h(px(ROW_HEIGHT))
            .w_full()
            .gap_2()
            .pl_2()
            .pr_1p5()
            .rounded(px(6.))
            .text_color(colors.ink_2);
        let buttons = h_flex()
            .flex_none()
            .invisible()
            .group_hover(group, |s| s.visible())
            // A click on a button is not a click on the line.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        match row {
            Row::Empty => line
                .pl(px(40.))
                .text_size(px(13.))
                .text_color(colors.ink_3)
                .child("No pages inside")
                .into_any_element(),
            Row::Team(t) => {
                let team = &session.ws.teams[t].0;
                let (id, for_new, shown) = (team.id.clone(), team.id.clone(), team.clone());
                let chevron = if self.collapsed.contains(&team.id) {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                };
                line.hover(|s| s.bg(colors.hover))
                    .child(icon(chevron, 12., colors.ink_3))
                    .child(team_icon(&team.id, &team.name, 18.))
                    .child(one_line(team.name.clone()).flex_1())
                    .child(
                        buttons
                            .child(
                                icon_button(("members", ix), IconName::Ellipsis)
                                    .xsmall()
                                    .tooltip("Members")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_members(shown.clone(), window, cx)
                                    })),
                            )
                            .when(session.may_write(&team.id), |el| {
                                el.child(
                                    icon_button(("new-page", ix), IconName::Plus)
                                        .xsmall()
                                        .tooltip("New page")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.new_page(Some(for_new.clone()), None, window, cx);
                                        })),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed.remove(&id) {
                            this.collapsed.insert(id.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Page(t, p) => {
                let page = &session.ws.teams[t].1[p];
                let id = page.id.clone();
                let active = self.route == Route::Page && self.page.as_ref().is_some_and(|p| p.id == id);
                let editable = session.may_change(&page.team_id, &page.title);
                let line = line
                    .pl(px(20.))
                    .when(active, |el| el.text_color(colors.ink).font_weight(FontWeight::MEDIUM));
                selectable(line, active, cx)
                    .child(icon(IconName::FileText, 15., colors.ink_3))
                    .child(one_line(page.title.clone()).flex_1())
                    .child(buttons.child(self.page_menu(("page-menu", ix), id.clone(), editable, cx)))
                    .on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)))
                    .into_any_element()
            }
        }
    }

    /// The "…" menu of a page.
    pub fn page_menu(
        &self,
        id: impl Into<ElementId>,
        page: String,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity();
        icon_button(id, IconName::Ellipsis)
            .xsmall()
            .dropdown_menu(move |menu, _, _| {
                let (focus, page) = (page.clone(), page.clone());
                menu.item(menu_item(
                    &this,
                    "Show in graph",
                    IconName::Network,
                    move |this, window, cx| this.open_graph(Some(focus.clone()), window, cx),
                ))
                .when(editable, |menu| {
                    let trash = menu_item(&this, "Move to Trash", IconName::Trash, move |this, window, cx| {
                        this.trash_page(page.clone(), window, cx);
                    });
                    menu.item(trash.danger())
                })
            })
            .into_any_element()
    }

    fn render_org_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let this = cx.entity();
        let session = self.session.clone();
        let name = session.as_ref().map(|s| s.ws.org.name.clone()).unwrap_or_default();
        Button::new("workspace")
            .ghost()
            .w_full()
            .h(px(34.))
            .px_2()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_none()
                            .size(px(22.))
                            .justify_center()
                            .rounded(px(4.))
                            .bg(colors.active)
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(initial(&name)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    )
                    .child(icon(IconName::ChevronDown, 14., colors.ink_3)),
            )
            .dropdown_menu(move |menu, _, _| {
                let Some(session) = &session else {
                    return menu;
                };
                let menu =
                    session
                        .ws
                        .orgs
                        .iter()
                        .fold(menu.min_w(px(260.)).label(session.ws.email.clone()), |menu, org| {
                            let (this, id) = (this.clone(), org.id.clone());
                            menu.item(
                                PopupMenuItem::new(org.name.clone())
                                    .checked(*org == session.ws.org)
                                    .on_click(move |_, window, cx| {
                                        this.update(cx, |this, cx| this.switch_org(id.clone(), window, cx));
                                    }),
                            )
                        });
                menu.separator()
                    .when(session.ws.org.admin, |menu| {
                        let open = Self::open_settings;
                        menu.item(menu_item(&this, "Workspace settings", IconName::Settings2, open))
                    })
                    .item(menu_item(&this, "Connect to Claude", IconName::Plug, |this, _, cx| {
                        this.open_claude(cx);
                    }))
                    .item(menu_item(
                        &this,
                        "Import Claude memory",
                        IconName::BrainCircuit,
                        Self::open_import,
                    ))
                    .item(menu_item(
                        &this,
                        "Delete my account…",
                        IconName::UserX,
                        Self::open_delete_account,
                    ))
                    .item(menu_item(&this, "Sign out", IconName::LogOut, Self::sign_out))
            })
    }

    pub fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let session = self.session.as_ref();
        let writable = session.is_some_and(|s| s.writable_teams().next().is_some());
        let admin = session.is_some_and(|s| s.ws.org.admin);
        let no_teams = session.is_some_and(|s| s.ws.teams.is_empty());
        v_flex()
            .h_full()
            .w(px(self.sidebar_width))
            .flex_none()
            .bg(colors.sidebar)
            // Room for the macOS window buttons.
            .child(
                drag_area(h_flex().h(px(38.)).flex_none().justify_end().px_2()).child(
                    icon_button("close-sidebar", IconName::ChevronsLeft)
                        .xsmall()
                        .tooltip(format!("Collapse sidebar ({})", shortcut("\\")))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar_open = false;
                            cx.notify();
                        })),
                ),
            )
            .child(div().px_2().child(self.render_org_menu(cx)))
            .child(
                v_flex()
                    .mt_1()
                    .px_2()
                    .gap(px(1.))
                    .child(
                        self.nav_row(IconName::Search, "Search", false, cx, |this, window, cx| {
                            this.open_palette(window, cx);
                        })
                        .child(hint(shortcut("F"), cx)),
                    )
                    .child(self.nav_row(
                        IconName::House,
                        "Home",
                        self.route == Route::Home,
                        cx,
                        |this, window, cx| this.go(Route::Home, window, cx),
                    ))
                    .child(self.nav_row(
                        IconName::Network,
                        "Graph",
                        self.route == Route::Graph,
                        cx,
                        |this, window, cx| this.open_graph(None, window, cx),
                    )),
            )
            .child(
                div()
                    .mt_4()
                    .mb_1()
                    .px_4()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.ink_3)
                    .child("Teamspaces"),
            )
            .when(no_teams, |el| {
                el.child(
                    div()
                        .px_4()
                        .text_size(px(13.))
                        .text_color(colors.ink_3)
                        .child("You are not in any teamspace yet. Ask an admin to add you."),
                )
            })
            .child(
                uniform_list("pages", self.rows().len(), cx.processor(Self::render_rows))
                    .flex_1()
                    .min_h_0()
                    .px_2(),
            )
            .child(
                v_flex()
                    .p_2()
                    .border_t_1()
                    .border_color(colors.line)
                    .when(writable, |el| {
                        el.child(self.nav_row(IconName::Plus, "New page", false, cx, |this, window, cx| {
                            this.new_page(None, None, window, cx);
                        }))
                        .child(self.nav_row(
                            IconName::BrainCircuit,
                            "Import Claude memory",
                            false,
                            cx,
                            |this, window, cx| this.open_import(window, cx),
                        ))
                    })
                    .when(admin, |el| {
                        el.child(
                            self.nav_row(IconName::Users, "Workspace settings", false, cx, |this, window, cx| {
                                this.open_settings(window, cx);
                            }),
                        )
                    })
                    .when(writable, |el| {
                        el.child(self.nav_row(IconName::Trash, "Trash", false, cx, |this, window, cx| {
                            this.open_trash(window, cx);
                        }))
                    })
                    .child(
                        self.nav_row(IconName::Plug, "Connect to Claude", false, cx, |this, _, cx| {
                            this.open_claude(cx);
                        }),
                    )
                    .child(self.nav_row(IconName::Radio, "Agents (P2P)", false, cx, |this, _, cx| {
                        this.open_p2p(cx);
                    })),
            )
    }
}
