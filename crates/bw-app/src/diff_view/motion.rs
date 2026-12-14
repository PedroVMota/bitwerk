//! What moves: the camera on its way to something, and the soft pulse
//! around parts the chat points at.
//!
//! Times are egui's (`InputState::time`). Nothing here repaints by itself:
//! [`super::DiffView`] asks for the next frame while something moves.

use std::time::Duration;

use bw_core::ComponentId;
use bw_render::Camera;
use bw_render::camera::{MAX_ZOOM, MIN_ZOOM};
use glam::Vec2;

/// Length of a camera move.
const FLIGHT: f64 = 0.32;
/// One swell of the pulse.
const PERIOD: f64 = 0.9;
/// The pulse fades out over this time.
const FADE: f64 = 0.35;

/// Slow at both ends.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[allow(clippy::cast_possible_truncation, reason = "a fraction")]
fn fraction(elapsed: f64, of: f64) -> f32 {
    (elapsed / of).clamp(0.0, 1.0) as f32
}

/// A camera move under way.
#[derive(Debug, Clone, Copy)]
pub struct Flight {
    from: Camera,
    to: Camera,
    start: f64,
    /// Where it last put the camera: anything else means that the user took
    /// over.
    last: Camera,
}

impl Flight {
    pub fn new(from: Camera, to: Camera, now: f64) -> Self {
        Self { from, to, start: now, last: from }
    }

    /// Moves `camera`; returns whether there is more to come.
    pub fn step(&mut self, camera: &mut Camera, now: f64) -> bool {
        if *camera != self.last {
            return false;
        }
        let t = ease(fraction(now - self.start, FLIGHT));
        if t >= 1.0 {
            *camera = self.to;
            return false;
        }
        let zoom = self.from.zoom * (self.to.zoom / self.from.zoom).powf(t);
        // The centre moves evenly on the screen, not in the world: the
        // share of the way is that of the width of the view.
        let width = |z: f32| 1.0 / z;
        let all = width(self.to.zoom) - width(self.from.zoom);
        let way = if all.abs() * self.from.zoom < 0.01 { t } else { (width(zoom) - width(self.from.zoom)) / all };
        *camera = Camera { center: self.from.center.lerp(self.to.center, way), zoom };
        self.last = *camera;
        true
    }
}

/// The free part of the canvas (points), given its size and what panels
/// cover at each side.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Insets {
    pub right: f32,
    pub bottom: f32,
}

/// The camera that shows the world rectangle `lo..hi` with some context in
/// the free part of the canvas.
pub fn framing(lo: Vec2, hi: Vec2, canvas: Vec2, insets: Insets) -> Camera {
    /// Grid units around the change that are shown too.
    const CONTEXT: f32 = 9.0;
    /// Close enough to read pin names, without filling the screen.
    const CLOSEST: f32 = 26.0;
    let free = (canvas - Vec2::new(insets.right, insets.bottom)).max(canvas * 0.4).max(Vec2::splat(50.0));
    let size = hi - lo + Vec2::splat(2.0 * CONTEXT);
    let zoom = (free / size).min_element().min(CLOSEST).clamp(MIN_ZOOM, MAX_ZOOM);
    // The middle of the free part is off the middle of the canvas.
    let off = (canvas - free) * 0.5 / zoom;
    Camera { center: (lo + hi) * 0.5 + off, zoom }
}

/// Components the chat points at.
#[derive(Debug)]
pub struct Pulse {
    pub ids: Vec<ComponentId>,
    /// Of the first frame it is drawn in.
    start: Option<f64>,
    duration: f64,
}

impl Pulse {
    pub fn new(ids: &[ComponentId], duration: Duration) -> Self {
        Self { ids: ids.to_vec(), start: None, duration: duration.as_secs_f64().min(3600.0) }
    }

    /// How strong it is now (0 to 1), and the time until it looks different;
    /// `None`: it is over.
    pub fn strength(&mut self, now: f64, still: bool) -> Option<(f32, Duration)> {
        let elapsed = now - *self.start.get_or_insert(now);
        let left = self.duration - elapsed;
        if left <= 0.0 {
            return None;
        }
        if still {
            return Some((0.8, Duration::from_secs_f64(left)));
        }
        let swell = 0.5 - 0.5 * (std::f64::consts::TAU * elapsed / PERIOD).cos();
        Some(((0.35 + 0.65 * fraction(swell, 1.0)) * fraction(left, FADE), Duration::ZERO))
    }
}

/// How far something that appeared at `birth` is: 0 → 1.
pub fn appeared(birth: f64, now: f64) -> f32 {
    /// Long enough to notice where something is new.
    const APPEAR: f64 = 0.6;
    ease(fraction(now - birth, APPEAR))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(x: f32, zoom: f32) -> Camera {
        Camera { center: Vec2::new(x, 0.0), zoom }
    }

    #[test]
    fn a_flight_ends_where_it_should_and_gives_way_to_the_user() {
        let (from, to) = (cam(0.0, 4.0), cam(100.0, 20.0));
        let mut camera = from;
        let mut f = Flight::new(from, to, 10.0);
        let mut last = 0.0;
        for i in 1..10 {
            assert!(f.step(&mut camera, 10.0 + f64::from(i) * 0.03));
            assert!(camera.center.x > last && camera.center.x < 100.0);
            last = camera.center.x;
        }
        assert!(!f.step(&mut camera, 11.0));
        assert_eq!(camera, to);
        let mut f = Flight::new(camera, from, 20.0);
        assert!(f.step(&mut camera, 20.1));
        camera.pan_by(Vec2::new(5.0, 0.0));
        let user = camera;
        assert!(!f.step(&mut camera, 20.2));
        assert_eq!(camera, user, "the user's move stays");
    }

    #[test]
    fn a_change_is_framed_beside_the_panels() {
        let canvas = Vec2::new(1000.0, 800.0);
        let insets = Insets { right: 300.0, bottom: 100.0 };
        let (lo, hi) = (Vec2::new(50.0, 50.0), Vec2::new(54.0, 54.0));
        let c = framing(lo, hi, canvas, insets);
        let (a, b) = (c.world_to_screen(lo, canvas), c.world_to_screen(hi, canvas));
        assert!(a.cmpge(Vec2::ZERO).all() && b.cmplt(Vec2::new(700.0, 700.0)).all(), "{a} {b}");
        assert!(((a + b) * 0.5 - Vec2::new(350.0, 350.0)).length() < 1.0);
        // Something huge still fits.
        let c = framing(Vec2::ZERO, Vec2::new(10_000.0, 100.0), canvas, insets);
        assert!(c.world_to_screen(Vec2::ZERO, canvas).x >= 0.0);
        assert!(c.world_to_screen(Vec2::new(10_000.0, 0.0), canvas).x <= 700.0);
    }

    #[test]
    fn a_pulse_swells_and_ends() {
        let mut p = Pulse::new(&[ComponentId(1)], Duration::from_secs(2));
        let first = p.strength(5.0, false).expect("started").0;
        let top = p.strength(5.45, false).expect("going").0;
        assert!(top > first && top <= 1.0);
        assert!(p.strength(7.1, false).is_none());
        // Without motion it stays the same and needs one more frame only.
        let mut p = Pulse::new(&[], Duration::from_secs(2));
        let (a, wait) = p.strength(0.0, true).expect("started");
        assert!(wait > Duration::from_secs(1));
        assert_eq!(p.strength(1.0, true).expect("going").0.to_bits(), a.to_bits());
    }
}
