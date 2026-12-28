//! Force-directed layout with the forces and constants the Tauri app gives
//! d3-force, so graphs settle into a similar shape.

const CHARGE: f32 = -160.;
const CHARGE_REACH: f32 = 260.;
const LINK_DISTANCE: f32 = 50.;
const CENTER_PULL: f32 = 0.07;
const FRICTION: f32 = 0.6;
const ALPHA_DECAY: f32 = 0.0228;
const ALPHA_MIN: f32 = 0.001;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Body {
    pub x: f32,
    pub y: f32,
    vx: f32,
    vy: f32,
    /// Held by the pointer: the forces do not move it.
    pub held: bool,
}

#[derive(Clone, Default)]
pub struct Layout {
    pub bodies: Vec<Body>,
    /// Pairs of indices into `bodies`.
    links: Vec<(usize, usize)>,
    degree: Vec<f32>,
    alpha: f32,
}

impl Layout {
    /// Bodies start where `known` puts them, else on a spiral.
    pub fn new(count: usize, links: Vec<(usize, usize)>, known: impl Fn(usize) -> Option<(f32, f32)>) -> Self {
        let mut degree = vec![0.; count];
        for &(a, b) in &links {
            degree[a] += 1.;
            degree[b] += 1.;
        }
        let bodies = (0..count)
            .map(|i| {
                let (x, y) = known(i).unwrap_or_else(|| {
                    let radius = 10. * (0.5 + i as f32).sqrt();
                    let angle = i as f32 * std::f32::consts::PI * (3. - 5f32.sqrt());
                    (radius * angle.cos(), radius * angle.sin())
                });
                Body {
                    x,
                    y,
                    ..Body::default()
                }
            })
            .collect();
        Self {
            bodies,
            links,
            degree,
            alpha: 1.,
        }
    }

    pub fn settled(&self) -> bool {
        self.alpha < ALPHA_MIN
    }

    /// Sets a layout moving again, as after dragging a body.
    pub fn reheat(&mut self) {
        self.alpha = self.alpha.max(0.3);
    }

    pub fn step(&mut self) {
        self.alpha -= self.alpha * ALPHA_DECAY;
        let alpha = self.alpha;
        for &(a, b) in &self.links {
            let (from, to) = (self.bodies[a], self.bodies[b]);
            let dx = nonzero(to.x + to.vx - from.x - from.vx, a, b);
            let dy = nonzero(to.y + to.vy - from.y - from.vy, b, a);
            let distance = (dx * dx + dy * dy).sqrt();
            let strength = 1. / self.degree[a].min(self.degree[b]);
            let pull = (distance - LINK_DISTANCE) / distance * alpha * strength;
            let share = self.degree[a] / (self.degree[a] + self.degree[b]);
            self.bodies[b].vx -= dx * pull * share;
            self.bodies[b].vy -= dy * pull * share;
            self.bodies[a].vx += dx * pull * (1. - share);
            self.bodies[a].vy += dy * pull * (1. - share);
        }
        for a in 0..self.bodies.len() {
            for b in a + 1..self.bodies.len() {
                let dx = nonzero(self.bodies[b].x - self.bodies[a].x, a, b);
                let dy = nonzero(self.bodies[b].y - self.bodies[a].y, b, a);
                let mut square = dx * dx + dy * dy;
                if square >= CHARGE_REACH * CHARGE_REACH {
                    continue;
                }
                // Overlapping bodies would otherwise fly apart.
                if square < 1. {
                    square = square.sqrt();
                }
                let push = CHARGE * alpha / square;
                self.bodies[a].vx += dx * push;
                self.bodies[a].vy += dy * push;
                self.bodies[b].vx -= dx * push;
                self.bodies[b].vy -= dy * push;
            }
        }
        for body in &mut self.bodies {
            if body.held {
                (body.vx, body.vy) = (0., 0.);
                continue;
            }
            body.vx = (body.vx - body.x * CENTER_PULL * alpha) * FRICTION;
            body.vy = (body.vy - body.y * CENTER_PULL * alpha) * FRICTION;
            body.x += body.vx;
            body.y += body.vy;
        }
    }
}

/// Bodies in exactly the same place still need a direction to part in.
fn nonzero(d: f32, a: usize, b: usize) -> f32 {
    if d != 0. {
        d
    } else if a < b {
        1e-3
    } else {
        -1e-3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distance(layout: &Layout, a: usize, b: usize) -> f32 {
        let (a, b) = (layout.bodies[a], layout.bodies[b]);
        (a.x - b.x).hypot(a.y - b.y)
    }

    fn run(layout: &mut Layout) {
        for _ in 0..400 {
            layout.step();
        }
        assert!(layout.settled());
        assert!(layout.bodies.iter().all(|b| b.x.is_finite() && b.y.is_finite()));
    }

    #[test]
    fn linked_bodies_end_up_closer_than_unlinked_ones() {
        let mut layout = Layout::new(4, vec![(0, 1), (2, 3)], |_| None);
        run(&mut layout);
        assert!(distance(&layout, 0, 1) < distance(&layout, 0, 2));
        assert!(distance(&layout, 2, 3) < distance(&layout, 1, 3));
    }

    #[test]
    fn bodies_in_one_place_part_and_a_held_one_stays() {
        let mut layout = Layout::new(3, vec![(0, 1)], |_| Some((5., 5.)));
        layout.bodies[2].held = true;
        run(&mut layout);
        assert!(distance(&layout, 0, 1) > 1. && distance(&layout, 0, 2) > 1.);
        assert_eq!((layout.bodies[2].x, layout.bodies[2].y), (5., 5.));
    }
}
