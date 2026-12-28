//! The graph of pages: a force-directed layout painted on a canvas, with
//! panning, zooming and dragging.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use gpui_kit::component::{
    Sizable as _,
    button::Button,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};

use crate::api::{Client, EdgeKind, Graph};
use crate::force::Layout;
use crate::ui::{palette, team_color};

/// Steps run off the main thread before the first paint.
const WARM_UP: usize = 80;
const DEFAULT_SCORE: f32 = 0.7;
const SCORE_DELAY: Duration = Duration::from_millis(300);
const FOCUS_ZOOM: f32 = 2.5;
const MARGIN: f32 = 80.;

pub struct OpenPage(pub String);

struct Node {
    id: String,
    title: SharedString,
    color: Hsla,
    degree: usize,
}

impl Node {
    fn radius(&self) -> f32 {
        2.5 + (self.degree as f32).sqrt() * 1.6
    }
}

struct Edge {
    source: usize,
    target: usize,
    kind: EdgeKind,
    score: f32,
}

enum Drag {
    Canvas {
        last: Point<Pixels>,
    },
    Node {
        ix: usize,
        start: Point<Pixels>,
        moved: bool,
    },
}

/// Where the canvas looks: `screen = center + offset + position * zoom`.
#[derive(Clone, Copy)]
struct Camera {
    offset: (f32, f32),
    zoom: f32,
}

pub struct GraphView {
    client: Client,
    org: String,
    teams: Vec<(String, SharedString)>,
    team: Option<String>,
    show_links: bool,
    show_similar: bool,
    score: Entity<SliderState>,
    min_score: f32,

    /// As the server returned it; `nodes`, `edges` and `layout` are what the
    /// switches leave of it.
    graph: Option<Graph>,
    nodes: Rc<Vec<Node>>,
    edges: Rc<Vec<Edge>>,
    layout: Layout,
    error: Option<SharedString>,
    loading: bool,

    camera: Camera,
    /// Keeps the graph in view until the user moves it.
    follow: bool,
    focus: Option<String>,
    hover: Option<usize>,
    drag: Option<Drag>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<OpenPage> for GraphView {}

impl GraphView {
    pub fn new(
        client: Client,
        org: String,
        teams: Vec<(String, SharedString)>,
        focus: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let score = cx.new(|_| {
            SliderState::new()
                .min(0.5)
                .max(0.95)
                .step(0.01)
                .default_value(DEFAULT_SCORE)
        });
        let subscription = cx.subscribe(&score, |this, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(value) = event {
                this.min_score = value.end();
                this.fetch(SCORE_DELAY, cx);
            }
        });
        let mut this = Self {
            client,
            org,
            teams,
            team: None,
            show_links: true,
            show_similar: true,
            score,
            min_score: DEFAULT_SCORE,
            graph: None,
            nodes: Rc::default(),
            edges: Rc::default(),
            layout: Layout::default(),
            error: None,
            loading: false,
            camera: Camera {
                offset: (0., 0.),
                zoom: 1.,
            },
            follow: true,
            focus,
            hover: None,
            drag: None,
            bounds: Rc::default(),
            task: None,
            _subscription: subscription,
        };
        this.fetch(Duration::ZERO, cx);
        this
    }

    /// What the top bar says about the graph.
    pub fn summary(&self) -> SharedString {
        match (&self.graph, self.loading) {
            (_, true) => "Loading…".into(),
            (Some(graph), _) => format!(
                "{} pages · {} connections{}",
                self.nodes.len(),
                self.edges.len(),
                if graph.truncated { " (most recent 2000)" } else { "" }
            )
            .into(),
            _ => SharedString::default(),
        }
    }

    fn fetch(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.loading = true;
        cx.notify();
        let (client, org) = (self.client.clone(), self.org.clone());
        let (team, min_score) = (self.team.clone(), self.min_score);
        // Replacing the task drops a request that is still waiting.
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = cx
                .background_executor()
                .spawn(async move { client.graph(&org, team.as_deref(), min_score) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(graph) => {
                    this.error = None;
                    this.graph = Some(graph);
                    this.rebuild(cx);
                }
                Err(err) => {
                    this.loading = false;
                    this.error = Some(err.to_string().into());
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Lays out what the switches show, starting from where pages already are.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(graph) = &self.graph else {
            return;
        };
        let index: HashMap<&str, usize> = graph
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let edges: Vec<Edge> = graph
            .edges
            .iter()
            .filter(|e| match e.kind {
                EdgeKind::Link => self.show_links,
                EdgeKind::Semantic => self.show_similar,
            })
            .filter_map(|e| {
                let (source, target) = (*index.get(e.source.as_str())?, *index.get(e.target.as_str())?);
                (source != target).then_some(Edge {
                    source,
                    target,
                    kind: e.kind,
                    score: e.score.unwrap_or_default(),
                })
            })
            .collect();
        let mut nodes: Vec<Node> = graph
            .nodes
            .iter()
            .map(|n| Node {
                id: n.id.clone(),
                title: short(&n.title).into(),
                color: team_color(&n.team_id),
                degree: 0,
            })
            .collect();
        for edge in &edges {
            nodes[edge.source].degree += 1;
            nodes[edge.target].degree += 1;
        }
        let known: HashMap<&str, (f32, f32)> = self
            .nodes
            .iter()
            .zip(&self.layout.bodies)
            .map(|(n, b)| (n.id.as_str(), (b.x, b.y)))
            .collect();
        let links = edges.iter().map(|e| (e.source, e.target)).collect();
        let mut layout = Layout::new(nodes.len(), links, |i| known.get(nodes[i].id.as_str()).copied());
        self.loading = true;
        cx.notify();
        self.task = Some(cx.spawn(async move |this, cx| {
            let layout = cx
                .background_executor()
                .spawn(async move {
                    for _ in 0..WARM_UP {
                        layout.step();
                    }
                    layout
                })
                .await;
            this.update(cx, |this, cx| {
                this.nodes = Rc::new(nodes);
                this.edges = Rc::new(edges);
                this.layout = layout;
                this.loading = false;
                this.hover = None;
                this.drag = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn center(&self) -> (f32, f32) {
        let center = self.bounds.get().center();
        (center.x.as_f32(), center.y.as_f32())
    }

    fn to_graph(&self, at: Point<Pixels>) -> (f32, f32) {
        let (cx, cy) = self.center();
        (
            (at.x.as_f32() - cx - self.camera.offset.0) / self.camera.zoom,
            (at.y.as_f32() - cy - self.camera.offset.1) / self.camera.zoom,
        )
    }

    fn node_at(&self, at: Point<Pixels>) -> Option<usize> {
        let (x, y) = self.to_graph(at);
        // A little larger than painted, and never tiny on screen.
        let reach = |node: &Node| (node.radius() + 1.5).max(6. / self.camera.zoom);
        self.nodes
            .iter()
            .zip(&self.layout.bodies)
            .rposition(|(node, body)| (body.x - x).hypot(body.y - y) <= reach(node))
    }

    fn zoom_by(&mut self, factor: f32, at: Point<Pixels>, cx: &mut Context<Self>) {
        let (gx, gy) = self.to_graph(at);
        let (center_x, center_y) = self.center();
        self.camera.zoom = (self.camera.zoom * factor).clamp(0.05, 12.);
        self.camera.offset = (
            at.x.as_f32() - center_x - gx * self.camera.zoom,
            at.y.as_f32() - center_y - gy * self.camera.zoom,
        );
        self.follow = false;
        cx.notify();
    }

    /// Centers the focused page, or fits everything.
    fn aim(&mut self) {
        if let Some(ix) = self
            .focus
            .as_ref()
            .and_then(|id| self.nodes.iter().position(|n| &n.id == id))
        {
            let body = self.layout.bodies[ix];
            self.camera = Camera {
                offset: (-body.x * FOCUS_ZOOM, -body.y * FOCUS_ZOOM),
                zoom: FOCUS_ZOOM,
            };
            return;
        }
        let size = self.bounds.get().size;
        self.camera = fit(
            self.layout.bodies.iter().map(|b| (b.x, b.y)),
            (size.width.as_f32(), size.height.as_f32()),
        );
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = Some(match self.node_at(event.position) {
            Some(ix) => Drag::Node {
                ix,
                start: event.position,
                moved: false,
            },
            None => Drag::Canvas { last: event.position },
        });
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = event.position;
        let (x, y) = self.to_graph(at);
        match &mut self.drag {
            Some(Drag::Canvas { last }) => {
                self.camera.offset.0 += (at.x - last.x).as_f32();
                self.camera.offset.1 += (at.y - last.y).as_f32();
                *last = at;
                self.follow = false;
            }
            Some(Drag::Node { ix, start, moved }) => {
                *moved |= (at.x - start.x).as_f32().hypot((at.y - start.y).as_f32()) > 3.;
                if !*moved {
                    return;
                }
                let body = &mut self.layout.bodies[*ix];
                (body.x, body.y, body.held) = (x, y, true);
                self.layout.reheat();
                self.follow = false;
            }
            None => {
                let hover = self.node_at(at);
                if hover == self.hover {
                    return;
                }
                self.hover = hover;
            }
        }
        cx.notify();
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        if let Some(Drag::Node { ix, moved, .. }) = self.drag.take() {
            self.layout.bodies[ix].held = false;
            if !moved {
                cx.emit(OpenPage(self.nodes[ix].id.clone()));
            }
        }
        cx.notify();
    }

    fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let bounds = self.bounds.clone();
        let (nodes, edges, camera) = (self.nodes.clone(), self.edges.clone(), self.camera);
        let positions: Vec<(f32, f32)> = self.layout.bodies.iter().map(|b| (b.x, b.y)).collect();
        let focus = self
            .focus
            .as_ref()
            .and_then(|id| self.nodes.iter().position(|n| &n.id == id));
        let lit = self.hover.or(focus);
        let near: HashSet<usize> = lit
            .into_iter()
            .flat_map(|h| {
                edges
                    .iter()
                    .filter(move |e| e.source == h || e.target == h)
                    .flat_map(|e| [e.source, e.target])
                    .chain([h])
            })
            .collect();
        canvas(
            move |area, _, _| bounds.set(area),
            move |area, (), window, cx| {
                window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                    let center = area.center();
                    let at = |ix: usize| {
                        let (x, y) = positions[ix];
                        point(
                            center.x + px(camera.offset.0 + x * camera.zoom),
                            center.y + px(camera.offset.1 + y * camera.zoom),
                        )
                    };
                    paint_edges(&edges, lit, &at, &nodes, camera.zoom, &colors, window);
                    for (ix, node) in nodes.iter().enumerate() {
                        let on = lit.is_none() || near.contains(&ix);
                        let radius = px((node.radius() * camera.zoom).max(1.5));
                        let middle = at(ix);
                        let dot = Bounds::centered_at(middle, size(radius * 2., radius * 2.));
                        if !dot.dilate(px(160.)).intersects(&area) {
                            continue;
                        }
                        let ring = if lit == Some(ix) { px(1.5) } else { px(0.) };
                        window.paint_quad(quad(
                            dot,
                            radius,
                            node.color.opacity(if on { 1. } else { 0.18 }),
                            ring,
                            colors.ink,
                            BorderStyle::Solid,
                        ));
                        let label =
                            on && (camera.zoom > 1.6 || lit.is_some() || node.degree >= 4) && !node.title.is_empty();
                        if label {
                            let mut run = window.text_style().to_run(node.title.len());
                            run.color = colors.ink;
                            if lit == Some(ix) {
                                run.font.weight = FontWeight::SEMIBOLD;
                            }
                            let line = window
                                .text_system()
                                .shape_line(node.title.clone(), px(11.), &[run], None);
                            let origin = point(middle.x - line.width() / 2., middle.y + radius + px(2.));
                            line.paint(origin, px(14.), TextAlign::Left, None, window, cx).ok();
                        }
                    }
                });
            },
        )
        .size_full()
    }

    fn render_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let this = cx.entity();
        let teams = self.teams.clone();
        let current = self
            .team
            .as_ref()
            .and_then(|id| teams.iter().find(|(t, _)| t == id))
            .map_or("All teamspaces".into(), |(_, name)| name.clone());
        v_flex()
            .absolute()
            .top_3()
            .right_3()
            .w(px(220.))
            .p_2()
            .gap_2()
            .rounded(px(8.))
            .bg(colors.popover)
            .border_1()
            .border_color(colors.line)
            .shadow_lg()
            .text_size(px(13.))
            .occlude()
            .child(
                Button::new("graph-team")
                    .small()
                    .w_full()
                    .label(current)
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        let pick = |id: Option<String>| {
                            let this = this.clone();
                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                this.update(cx, |this, cx| {
                                    this.team = id.clone();
                                    this.follow = true;
                                    this.fetch(Duration::ZERO, cx);
                                });
                            }
                        };
                        teams.iter().fold(
                            menu.item(PopupMenuItem::new("All teamspaces").on_click(pick(None))),
                            |menu, (id, name)| {
                                menu.item(PopupMenuItem::new(name.clone()).on_click(pick(Some(id.clone()))))
                            },
                        )
                    }),
            )
            .child(
                Switch::new("graph-links")
                    .small()
                    .label("Links")
                    .checked(self.show_links)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.show_links = *on;
                        this.rebuild(cx);
                    })),
            )
            .child(
                Switch::new("graph-similar")
                    .small()
                    .label("Similar")
                    .checked(self.show_similar)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.show_similar = *on;
                        this.rebuild(cx);
                    })),
            )
            .when(self.show_similar, |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(colors.ink_3)
                        .child(format!("Similarity ≥ {:.0}%", self.min_score * 100.))
                        .child(div().px_1().child(Slider::new(&self.score))),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(colors.line)
                    .text_size(px(12.))
                    .text_color(colors.ink_2)
                    .children(self.teams.iter().map(|(id, name)| {
                        h_flex()
                            .gap_2()
                            .child(div().flex_none().size(px(10.)).rounded_full().bg(team_color(id)))
                            .child(div().truncate().child(name.clone()))
                    })),
            )
    }
}

impl Render for GraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.layout.bodies.is_empty() {
            let moving = !self.layout.settled();
            if moving {
                self.layout.step();
            }
            if self.follow {
                self.aim();
            }
            // The first frame does not know the size of the canvas yet.
            if moving || self.bounds.get().size.width == px(0.) {
                window.request_animation_frame();
            }
        }
        let colors = palette(cx);
        let note: Option<SharedString> = match (&self.error, &self.graph) {
            (Some(err), _) => Some(err.clone()),
            (None, Some(graph)) if graph.nodes.is_empty() => Some("No pages yet.".into()),
            _ => None,
        };
        div()
            .id("graph")
            .relative()
            .size_full()
            .overflow_hidden()
            .when(self.hover.is_some(), |el| el.cursor_pointer())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.mouse_up(cx)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag.is_some() {
                        this.mouse_up(cx);
                    }
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let dy = event.delta.pixel_delta(px(16.)).y.as_f32();
                this.zoom_by((dy * 0.004).exp2(), event.position, cx);
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                this.zoom_by(1. + event.delta, event.position, cx);
            }))
            .child(self.render_canvas(cx))
            .when_some(note, |el, note| {
                el.child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .justify_center()
                        .text_color(colors.ink_3)
                        .child(note),
                )
            })
            .child(self.render_controls(cx))
    }
}

/// Edges of one look share a path, so a large graph needs few draw calls.
fn paint_edges(
    edges: &[Edge],
    lit: Option<usize>,
    at: &impl Fn(usize) -> Point<Pixels>,
    nodes: &[Node],
    zoom: f32,
    colors: &crate::ui::Palette,
    window: &mut Window,
) {
    let faint = colors.ink.opacity(0.12);
    for kind in [EdgeKind::Semantic, EdgeKind::Link] {
        for on in [false, true] {
            let color = match (on, kind) {
                (false, _) => faint,
                (true, EdgeKind::Link) => colors.ink.opacity(0.35),
                (true, EdgeKind::Semantic) => colors.accent.opacity(0.45),
            };
            // Stronger similarity, thicker line: in steps of a tenth.
            let mut lines: HashMap<u32, PathBuilder> = HashMap::new();
            let mut heads = PathBuilder::fill();
            let mut any_head = false;
            for edge in edges.iter().filter(|e| e.kind == kind) {
                if on != lit.is_none_or(|h| edge.source == h || edge.target == h) {
                    continue;
                }
                let (from, to) = (at(edge.source), at(edge.target));
                let step = if kind == EdgeKind::Link {
                    0
                } else {
                    (edge.score * 10.) as u32
                };
                let line = lines.entry(step).or_insert_with(|| match kind {
                    EdgeKind::Link => PathBuilder::stroke(px(1.2)),
                    EdgeKind::Semantic => {
                        PathBuilder::stroke(px(0.6 + step as f32 * 0.12)).dash_array(&[px(4.), px(4.)])
                    }
                });
                line.move_to(from);
                line.line_to(to);
                if kind == EdgeKind::Link {
                    any_head |= arrow(&mut heads, from, to, nodes[edge.target].radius() * zoom, zoom);
                }
            }
            for path in lines.into_values().chain(any_head.then_some(heads)) {
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
        }
    }
}

/// Adds an arrow head that touches the target's circle.
fn arrow(path: &mut PathBuilder, from: Point<Pixels>, to: Point<Pixels>, radius: f32, zoom: f32) -> bool {
    let (dx, dy) = ((to.x - from.x).as_f32(), (to.y - from.y).as_f32());
    let distance = dx.hypot(dy);
    let length = (4. * zoom).clamp(3., 12.);
    if distance < radius + length {
        return false;
    }
    let (ux, uy) = (dx / distance, dy / distance);
    let tip = point(to.x - px(ux * radius), to.y - px(uy * radius));
    let base = point(tip.x - px(ux * length), tip.y - px(uy * length));
    let half = length * 0.4;
    path.move_to(tip);
    path.line_to(point(base.x - px(uy * half), base.y + px(ux * half)));
    path.line_to(point(base.x + px(uy * half), base.y - px(ux * half)));
    path.close();
    true
}

fn short(title: &str) -> String {
    let title = title.replace(['\n', '\r'], " ");
    if title.chars().count() > 40 {
        title.chars().take(38).chain(['…']).collect()
    } else {
        title
    }
}

fn fit(points: impl Iterator<Item = (f32, f32)>, area: (f32, f32)) -> Camera {
    let (mut min, mut max) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    for (x, y) in points {
        min = (min.0.min(x), min.1.min(y));
        max = (max.0.max(x), max.1.max(y));
    }
    let spare = ((area.0 - 2. * MARGIN).max(50.), (area.1 - 2. * MARGIN).max(50.));
    let zoom = (spare.0 / (max.0 - min.0).max(1.))
        .min(spare.1 / (max.1 - min.1).max(1.))
        .clamp(0.05, 3.);
    Camera {
        offset: (-(min.0 + max.0) / 2. * zoom, -(min.1 + max.1) / 2. * zoom),
        zoom,
    }
}

#[cfg(test)]
mod tests {
    use super::{MARGIN, fit, short};

    #[test]
    fn fitting_puts_every_point_inside_the_margins() {
        let points = [(-300., 40.), (900., -20.), (100., 700.)];
        let camera = fit(points.into_iter(), (1000., 800.));
        for (x, y) in points {
            let (sx, sy) = (x * camera.zoom + camera.offset.0, y * camera.zoom + camera.offset.1);
            assert!(
                sx.abs() <= 500. - MARGIN + 0.1 && sy.abs() <= 400. - MARGIN + 0.1,
                "{sx} {sy}"
            );
        }
    }

    #[test]
    fn labels_are_one_short_line() {
        assert_eq!(short("a\nb"), "a b");
        assert_eq!(short(&"ы".repeat(50)).chars().count(), 39);
    }
}
