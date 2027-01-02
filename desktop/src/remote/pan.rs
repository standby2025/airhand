//! Local 1:1 navigation. Keep a fractional position in backing pixels;
//! only the final translation is rounded, so slow edge motion never stalls.
use super::*;
use std::time::Instant;

// Distances are logical pixels. The outer strip runs at full speed so the
// pointer doesn't need to land on a one-pixel edge or a window resize grip.
const FULL_SPEED_RIM: f32 = 8.;
const START_LEAD: Duration = Duration::from_millis(6);
const MAX_STEP: f32 = 1. / 30.;

#[derive(Default)]
pub(super) struct Pan {
    offset: [f32; 2],
    overflow: [f32; 2],
    last: Option<Instant>,
}

impl Pan {
    pub(super) fn place(
        &mut self,
        viewport: VideoRect,
        dpi: f32,
        width: f32,
        height: f32,
    ) -> Option<VideoRect> {
        let [x, y, w, h] = viewport.pixels(dpi);
        if w <= 0 || h <= 0 || width <= 0. || height <= 0. {
            self.stop();
            return None;
        }
        let mut origin = [x as f32, y as f32];
        for (i, extra) in [width - w as f32, height - h as f32]
            .into_iter()
            .enumerate()
        {
            let limit = extra.max(0.);
            if limit != self.overflow[i] {
                // Keep the same relative position across window/DPI changes.
                let ratio = if self.overflow[i] > 0. {
                    self.offset[i] / self.overflow[i]
                } else {
                    0.5
                };
                self.offset[i] = ratio * limit;
                self.overflow[i] = limit;
            }
            origin[i] -= (self.offset[i] + extra.min(0.) / 2.).round();
        }
        Some(VideoRect {
            left: origin[0] / dpi,
            top: origin[1] / dpi,
            width: width / dpi,
            height: height / dpi,
        })
    }

    /// Signed proximity per axis. The inner part of the band is for aiming;
    /// moving farther in picks up speed without a dwell or acceleration timer.
    fn drive(&self, area: VideoRect, point: Point<Pixels>) -> [f32; 2] {
        if !area.contains(point) {
            return [0.; 2];
        }
        let along = |i: usize, position: f32, span: f32| {
            let edge = (span * 0.09).clamp(64., 96.).min(span / 4.);
            let distance = position.min(span - position);
            let negative = position < span / 2.;
            if distance >= edge
                || (negative && self.offset[i] <= 0.)
                || (!negative && self.offset[i] >= self.overflow[i])
            {
                return 0.;
            }
            let ramp = (edge - FULL_SPEED_RIM).max(edge / 2.);
            let depth = ((edge - distance) / ramp).min(1.);
            let gain = depth * (0.55 + 0.45 * depth);
            if negative { -gain } else { gain }
        };
        [
            along(0, point.x.as_f32() - area.left, area.width),
            along(1, point.y.as_f32() - area.top, area.height),
        ]
    }

    fn start(&mut self, now: Instant) {
        // A mouse move may trigger a draw in the same event loop turn.
        // Give just that first draw a step, never one per mouse report.
        self.last = Some(now.checked_sub(START_LEAD).unwrap_or(now));
    }

    pub(super) fn moving(&self) -> bool {
        self.last.is_some()
    }

    pub(super) fn stop(&mut self) {
        self.last = None;
    }

    fn advance(&mut self, area: VideoRect, point: Point<Pixels>, dpi: f32, now: Instant) -> bool {
        let Some(last) = self.last else { return false };
        let drive = self.drive(area, point);
        let dt = now.duration_since(last).as_secs_f32().min(MAX_STEP);
        let previous = self.offset.map(f32::round);
        let mut moving = false;
        for (i, gain) in drive.into_iter().enumerate() {
            if gain == 0. {
                continue;
            }
            // Aim for a ~360 ms traverse on a large desktop. Limit the peak
            // on very wide desktops and give short ranges room to fine-tune.
            let travel = self.overflow[i];
            let peak = (travel / 0.36)
                .clamp(3200. * dpi, 6000. * dpi)
                .min(travel / 0.12);
            let speed = (peak * gain.abs()).max(144. * dpi);
            let next = (self.offset[i] + gain.signum() * speed * dt).clamp(0., travel);
            self.offset[i] = next;
            moving |= if gain < 0. { next > 0. } else { next < travel };
        }
        self.last = moving.then_some(now);
        self.offset.map(f32::round) != previous
    }
}

impl Remote {
    fn can_pan(&self, w: &Window, position: Point<Pixels>) -> bool {
        controls::focused(&self.focus, w)
            && w.is_window_hovered()
            && !self.settings.video_paused
            && !self.locked()
            && !self.annotation.active()
            && !self.blocking_panel()
            && !self.dock.blocks(position)
    }

    pub(super) fn watch_edges(&mut self, point: Point<Pixels>, w: &Window, cx: &mut Context<Self>) {
        if self.pan.overflow == [0.; 2] {
            return;
        }
        if self.pan.drive(self.viewport(w), point) == [0.; 2] || !self.can_pan(w, point) {
            self.pan.stop();
        } else if !self.pan.moving() {
            self.pan.start(Instant::now());
            cx.notify();
        }
    }

    /// Demand frames only while there is room left in the requested direction.
    /// This also works on a completely idle RIV desktop.
    pub(super) fn pan_frame(&mut self, area: VideoRect, w: &Window) -> bool {
        if !self.pan.moving() {
            return false;
        }
        let point = w.mouse_position();
        if !self.can_pan(w, point) {
            self.pan.stop();
            return false;
        }
        let moved = self
            .pan
            .advance(area, point, w.scale_factor(), Instant::now());
        if self.pan.moving() {
            w.request_animation_frame();
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, InputEvent, Instant, Pan, VideoRect, point, px, size};

    fn area() -> VideoRect {
        VideoRect::below_header(size(px(800.), px(634.)), 34.)
    }

    #[test]
    fn small_picture_is_centered_in_device_pixels_and_cannot_pan() {
        let mut pan = Pan::default();
        let view = area();
        let r = pan.place(view, 1.5, 600., 300.).unwrap();
        assert_eq!(r.pixels(1.5), [300, 351, 600, 300]);
        assert_eq!(pan.drive(view, point(px(1.), px(35.))), [0.; 2]);
        assert_eq!(
            view.fit(600., 300.).unwrap().pixels(1.5),
            [0, 201, 1200, 600]
        );
    }

    #[test]
    fn diagonal_motion_clamps_both_edges_and_keeps_input_in_full_image_coordinates() {
        let view = area();
        let mut pan = Pan::default();
        let mut now = Instant::now();
        let place = |pan: &mut Pan| pan.place(view, 1.5, 1920., 1080.).unwrap();
        let centered = place(&mut pan);
        assert_eq!(centered.pixels(1.5), [-360, -39, 1920, 1080]);
        assert_eq!(centered.intersection(view), Some(view));
        assert_eq!(pan.drive(view, point(px(400.), px(33.))), [0.; 2]);
        assert_eq!(pan.drive(view, point(px(800.), px(630.))), [0.; 2]);
        for (x, y, bounds) in [
            (799., 633., [-720, -129, 1920, 1080]),
            (0., 34., [0, 51, 1920, 1080]),
        ] {
            pan.last = Some(now);
            for _ in 0..60 {
                now += Duration::from_millis(16);
                pan.advance(view, point(px(x), px(y)), 1.5, now);
            }
            assert!(!pan.moving());
            let tile = place(&mut pan);
            assert_eq!(tile.pixels(1.5), bounds);
            if x == 0. {
                assert_eq!(
                    tile.position(0, x, y),
                    InputEvent::MouseMove {
                        stream: 0,
                        x: 0.,
                        y: 0.
                    }
                );
            } else {
                assert_eq!(
                    tile.position(0, 800., 634.),
                    InputEvent::MouseMove {
                        stream: 0,
                        x: 1.,
                        y: 1.
                    }
                );
            }
        }
    }

    #[test]
    fn edge_speed_tracks_proximity_and_stops_in_the_interior() {
        let view = area();
        let mut pan = Pan::default();
        pan.place(view, 1., 2400., 300.).unwrap();
        let right = point(px(799.), px(35.));
        let [fast, vertical] = pan.drive(view, right);
        assert_eq!(vertical, 0.);
        let slow = pan.drive(view, point(px(740.), px(300.)))[0];
        assert!(fast > slow && slow > 0.);
        assert_eq!(pan.drive(view, point(px(792.), px(300.)))[0], fast);
        assert_eq!(pan.drive(view, point(px(725.), px(300.)))[0], 0.);
        let now = Instant::now();
        pan.last = Some(now);
        assert!(pan.advance(view, right, 1., now + Duration::from_secs(2)));
        assert!(pan.offset[0] - 800. <= 150.);
        let before = pan.offset;
        assert!(!pan.advance(
            view,
            point(px(400.), px(300.)),
            1.,
            now + Duration::from_secs(3)
        ));
        assert!(!pan.moving());
        assert_eq!(pan.offset, before);
    }

    #[test]
    fn four_k_starts_on_the_first_draw_and_tracks_reversals_without_coasting() {
        let view = VideoRect::below_header(size(px(1120.), px(720.)), 34.);
        let mut pan = Pan::default();
        pan.place(view, 1.5, 3840., 2160.).unwrap();
        let start = Instant::now();
        let center = pan.offset;
        let right = point(px(1120. - 20. / 1.5), px(300.));
        pan.start(start);
        assert!(pan.advance(view, right, 1.5, start));
        assert!(pan.offset[0] > center[0]);
        for frame in 1..=14 {
            pan.advance(view, right, 1.5, start + Duration::from_millis(frame * 16));
        }
        assert_eq!(pan.offset, [2160., center[1]]);
        assert!(!pan.moving());
        let now = start + Duration::from_millis(250);
        pan.start(now);
        assert!(pan.advance(view, point(px(60.), px(300.)), 1.5, now));
        let left = pan.offset[0];
        assert!(left < 2160.);
        pan.advance(view, right, 1.5, now + Duration::from_millis(8));
        assert!(pan.offset[0] > left);
    }

    #[test]
    fn travel_is_independent_of_frame_rate_and_does_not_jump_across_small_ranges() {
        let view = area();
        let right = point(px(794.), px(340.));
        let after = |width, frames| {
            let mut pan = Pan::default();
            pan.place(view, 1., width, 600.).unwrap();
            let now = Instant::now();
            pan.start(now);
            for n in 0..=frames {
                pan.advance(
                    view,
                    right,
                    1.,
                    now + Duration::from_millis(80 * n / frames),
                );
            }
            pan.offset[0]
        };
        assert!((after(3200., 4) - after(3200., 10)).abs() < 0.01);
        let mut pan = Pan::default();
        pan.place(view, 1., 900., 600.).unwrap();
        let start = Instant::now();
        pan.start(start);
        pan.advance(view, right, 1., start + Duration::from_millis(16));
        assert!((50. ..75.).contains(&pan.offset[0]));
    }
}
