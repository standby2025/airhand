//! Display-to-stream mapping and shared geometry for rendering and hit testing.
//! Coordinates are logical pixels until the presenter rounds shared edges.
use airhand_link::controller::Command;
use airhand_proto::{
    MAX_STREAMS,
    session::{DisplayInfo, DisplayStream, InputEvent, StreamView},
};
use gpui_kit::{Pixels, Point, Size};

pub(super) type Tiles = [Option<VideoRect>; MAX_STREAMS as usize];
pub(super) type Pictures = [Option<[u32; 2]>; MAX_STREAMS as usize];

/// The host, not a pending toolbar request, assigns displays to stream slots.
#[derive(Default)]
pub(super) struct DisplayMap {
    pub(super) available: Vec<DisplayInfo>,
    pub(super) shown: Vec<DisplayInfo>,
    pub(super) bindings: Vec<DisplayStream>,
    pub(super) limit: u8,
}

impl DisplayMap {
    pub(super) fn new(
        available: Vec<DisplayInfo>,
        mut bindings: Vec<DisplayStream>,
        limit: u8,
    ) -> Self {
        let limit = limit.clamp(1, MAX_STREAMS);
        let mut shown = Vec::new();
        for slot in bindings.iter().take(limit as usize) {
            let Some(display) = available.iter().find(|d| d.index == slot.display) else {
                // Never slide a later display into a missing stream's slot.
                break;
            };
            if shown.contains(display) {
                break;
            }
            shown.push(display.clone());
        }
        bindings.truncate(shown.len());
        Self {
            available,
            shown,
            bindings,
            limit,
        }
    }

    pub(super) fn request(&self, sid: u32, first: u8, stitch: bool) -> Option<Command> {
        let mut streams = vec![StreamView::display(first)];
        if stitch {
            for d in &self.available {
                if streams.len() >= self.limit as usize {
                    break;
                }
                if !streams.iter().any(|s| s.display == d.index) {
                    streams.push(StreamView::display(d.index));
                }
            }
        }
        if streams
            .iter()
            .map(|s| s.display)
            .eq(self.shown.iter().map(|d| d.index))
        {
            None
        } else {
            Some(Command::View { sid, streams })
        }
    }

    pub(super) fn remapped(&self, next: &Self, stream: usize) -> bool {
        match (self.shown.get(stream), next.shown.get(stream)) {
            (_, None) => true,
            // Stream zero is pre-armed before the first Hello.
            (None, Some(_)) => false,
            (Some(a), Some(b)) => {
                self.bindings[stream] != next.bindings[stream] || !a.same_source(b)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct VideoRect {
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

impl VideoRect {
    pub(super) fn below_header(size: Size<Pixels>, header: f32) -> Self {
        Self {
            left: 0.,
            top: header,
            width: size.width.as_f32(),
            height: (size.height.as_f32() - header).max(0.),
        }
    }

    pub(super) fn union(self, other: Self) -> Self {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        Self {
            left,
            top,
            width: (self.left + self.width).max(other.left + other.width) - left,
            height: (self.top + self.height).max(other.top + other.height) - top,
        }
    }

    pub(super) fn contains(self, point: Point<Pixels>) -> bool {
        (self.left..self.left + self.width).contains(&point.x.as_f32())
            && (self.top..self.top + self.height).contains(&point.y.as_f32())
    }

    pub(super) fn intersection(self, other: Self) -> Option<Self> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let width = (self.left + self.width).min(other.left + other.width) - left;
        let height = (self.top + self.height).min(other.top + other.height) - top;
        (width > 0. && height > 0.).then_some(Self {
            left,
            top,
            width,
            height,
        })
    }

    pub(super) fn fit(self, width: f32, height: f32) -> Option<Self> {
        let (w, h) = (self.width, self.height);
        if width <= 0. || height <= 0. || w <= 0. || h <= 0. {
            return None;
        }
        let scale = (w / width).min(h / height);
        let (width, height) = (width * scale, height * scale);
        Some(Self {
            left: self.left + (w - width) / 2.,
            top: self.top + (h - height) / 2.,
            width,
            height,
        })
    }

    /// Fit preserves the physical display layout. At actual size each stream
    /// uses its own decoded size, even when only one screen was downsampled.
    pub(super) fn layout(
        self,
        displays: &[DisplayInfo],
        pictures: Pictures,
        dpi: f32,
        mut pan: Option<&mut super::pan::Pan>,
    ) -> Tiles {
        let native = pan.is_some();
        let mut place = |width, height| match &mut pan {
            Some(pan) => pan.place(self, dpi, width, height),
            None => self.fit(width, height),
        };
        let mut result = Tiles::default();
        if displays.len() <= 1 {
            if let Some([width, height]) = pictures[0] {
                result[0] = place(width as f32, height as f32).and_then(|r| r.aligned(dpi));
            }
            return result;
        }
        let mut storage = [Self::default(); MAX_STREAMS as usize];
        let tiles = &mut storage[..displays.len()];
        let x = displays.iter().map(|d| d.x).min().unwrap_or(0);
        let y = displays.iter().map(|d| d.y).min().unwrap_or(0);
        for (tile, d) in tiles.iter_mut().zip(displays) {
            *tile = Self {
                left: d.x.abs_diff(x) as f32,
                top: d.y.abs_diff(y) as f32,
                width: d.width.max(1) as f32,
                height: d.height.max(1) as f32,
            };
        }
        if native {
            pack_native(tiles, &pictures);
        }
        // Mirrored screens or inconsistent DPI units would obscure each other.
        if tiles
            .iter()
            .enumerate()
            .any(|(i, a)| tiles[..i].iter().any(|b| a.intersection(*b).is_some()))
        {
            let mut left = 0.;
            for tile in tiles.iter_mut() {
                tile.left = left;
                tile.top = 0.;
                left += tile.width;
            }
        }
        let width = tiles.iter().map(|t| t.left + t.width).fold(0., f32::max);
        let height = tiles.iter().map(|t| t.top + t.height).fold(0., f32::max);
        let Some(area) = place(width, height) else {
            return result;
        };
        let scale = if native { 1. / dpi } else { area.width / width };
        for (i, tile) in tiles.iter().enumerate() {
            if pictures[i].is_some() {
                result[i] = Self {
                    left: area.left + tile.left * scale,
                    top: area.top + tile.top * scale,
                    width: tile.width * scale,
                    height: tile.height * scale,
                }
                .aligned(dpi);
            }
        }
        result
    }

    pub(super) fn aligned(self, scale: f32) -> Option<Self> {
        let [x, y, width, height] = self.pixels(scale);
        (width > 0 && height > 0).then_some(Self {
            left: x as f32 / scale,
            top: y as f32 / scale,
            width: width as f32 / scale,
            height: height as f32 / scale,
        })
    }

    pub(super) fn pixels(self, scale: f32) -> [i32; 4] {
        // Round shared edges instead of widths to avoid cracks at fractional DPI.
        let at = |v: f32| (v * scale).round() as i32;
        let x = at(self.left);
        let y = at(self.top);
        [
            x,
            y,
            at(self.left + self.width) - x,
            at(self.top + self.height) - y,
        ]
    }

    pub(super) fn position(self, stream: u8, x: f32, y: f32) -> InputEvent {
        InputEvent::MouseMove {
            stream,
            x: ((x - self.left) / self.width).clamp(0., 1.),
            y: ((y - self.top) / self.height).clamp(0., 1.),
        }
    }
}

/// Keep adjacent displays touching after downsampling. Each axis is packed
/// in monitor order, but the resulting tiles stay in decoder/input slot order.
fn pack_native(tiles: &mut [VideoRect], pictures: &Pictures) {
    for axis in 0..2 {
        let span = |r: VideoRect| [(r.left, r.width), (r.top, r.height)][axis];
        let mut order: [usize; MAX_STREAMS as usize] = std::array::from_fn(|i| i);
        let order = &mut order[..tiles.len()];
        order.sort_unstable_by(|&a, &b| span(tiles[a]).0.total_cmp(&span(tiles[b]).0));
        // Original and decoded end of each preceding tile.
        let mut ends = [(0_f32, 0_f32); MAX_STREAMS as usize];
        for (n, &i) in order.iter().enumerate() {
            let (start, size) = span(tiles[i]);
            let pos = ends[..n]
                .iter()
                .filter(|(end, _)| *end <= start)
                .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
                .map_or(start, |&(end, actual)| actual + (start - end));
            let length = pictures[i].map_or(size, |s| s[axis] as f32);
            ends[n] = (start + size, pos + length);
            if axis == 0 {
                (tiles[i].left, tiles[i].width) = (pos, length);
            } else {
                (tiles[i].top, tiles[i].height) = (pos, length);
            }
        }
    }
}

pub(super) fn hit_test(tiles: &[Option<VideoRect>], position: Point<Pixels>) -> Option<InputEvent> {
    let (x, y) = (position.x.as_f32(), position.y.as_f32());
    tiles.iter().enumerate().find_map(|(stream, tile)| {
        let r = (*tile)?;
        r.contains(position).then(|| r.position(stream as u8, x, y))
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Command, DisplayInfo, DisplayMap, InputEvent, MAX_STREAMS, StreamView, VideoRect, hit_test,
    };

    use gpui_kit::{point, px, size};

    const HEADER: f32 = 54.;

    fn area(w: f32, h: f32) -> VideoRect {
        VideoRect::below_header(size(px(w), px(h)), HEADER)
    }

    fn slots(ids: &[u8]) -> Vec<super::DisplayStream> {
        ids.iter()
            .copied()
            .map(super::DisplayStream::initial)
            .collect()
    }

    fn display(index: u8, x: i32, y: i32, width: u32, height: u32) -> DisplayInfo {
        DisplayInfo {
            index,
            name: format!("display-{index}"),
            x,
            y,
            width,
            height,
            primary: index == 0,
        }
    }

    #[test]
    fn local_input_and_presenter_use_the_same_letterbox() {
        let r = area(1000., 600. + HEADER).fit(800., 600.).unwrap();
        assert_eq!(r.pixels(1.5), [150, 81, 1200, 900]);
        assert_eq!(
            r.position(0, 500., 300. + HEADER),
            InputEvent::MouseMove {
                stream: 0,
                x: 0.5,
                y: 0.5
            }
        );
        assert_eq!(
            r.position(0, 0., 900.),
            InputEvent::MouseMove {
                stream: 0,
                x: 0.,
                y: 1.
            }
        );
        assert!(area(100., HEADER).fit(800., 600.).is_none());
    }

    #[test]
    fn stitched_input_uses_shown_order_not_display_index_or_geometry_order() {
        let screens = DisplayMap::new(
            vec![
                display(3, -800, -300, 800, 1200),
                display(8, 0, 0, 1600, 900),
            ],
            slots(&[8, 3]),
            MAX_STREAMS,
        );
        let mut tiles = area(1200., 800. + HEADER).layout(
            &screens.shown,
            [Some([800, 600]); MAX_STREAMS as usize],
            1.,
            None,
        );
        assert_eq!(tiles[0].unwrap().pixels(1.), [400, 304, 800, 450]);
        assert_eq!(tiles[1].unwrap().pixels(1.), [0, 154, 400, 600]);
        let first = tiles[0].take();
        let hit = |tiles: &[Option<VideoRect>], x, y| hit_test(tiles, point(px(x), px(y)));
        assert_eq!(
            hit(&tiles, 100., 454.),
            Some(InputEvent::MouseMove {
                stream: 1,
                x: 0.25,
                y: 0.5,
            })
        );
        assert_eq!(hit(&tiles, 800., 529.), None); // first stream not ready
        tiles[0] = first;
        assert_eq!(hit(&tiles, 800., 200.), None); // desktop gap
        assert_eq!(hit(&tiles, 100., 100.), None); // letterboxing
        assert_eq!(
            hit(&tiles, 400., 529.),
            Some(InputEvent::MouseMove {
                stream: 0,
                x: 0.,
                y: 0.5,
            })
        );
    }

    #[test]
    fn overlapping_displays_are_separated_with_shared_pixel_edges() {
        let mirrored = [display(0, 0, 0, 800, 600), display(1, 0, 0, 800, 600)];
        let pictures = [Some([800, 600]); MAX_STREAMS as usize];
        let r = area(999., 700.).layout(&mirrored, pictures, 1.25, None);
        let [x, y, w, h] = r[0].unwrap().pixels(1.25);
        let [x2, y2, w2, h2] = r[1].unwrap().pixels(1.25);
        assert_eq!((x + w, y, h), (x2, y2, h2));
        assert_eq!(x2 + w2, 1249);
        assert!(
            area(999., HEADER)
                .layout(&mirrored, pictures, 1.25, None)
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn actual_size_keeps_decoded_pixels_and_stream_indices_on_mixed_monitors() {
        let displays = [
            display(1, 0, 0, 1920, 1080),
            display(2, -3840, 0, 3840, 2160),
        ];
        let mut pictures = [None; MAX_STREAMS as usize];
        pictures[0] = Some([1920, 1080]);
        pictures[1] = Some([1280, 720]);
        let mut pan = Default::default();
        let view = area(1200., 800. + HEADER);
        let tiles = view.layout(&displays, pictures, 1.5, Some(&mut pan));
        let [x, y, w, h] = tiles[1].unwrap().pixels(1.5);
        assert_eq!([x, y, w, h], [-700, 141, 1280, 720]);
        assert_eq!(tiles[0].unwrap().pixels(1.5), [x + w, y, 1920, 1080]);
        assert!(matches!(
            hit_test(&tiles, point(px(360.), px(150.))),
            Some(InputEvent::MouseMove { stream: 1, .. })
        ));
        assert!(matches!(
            hit_test(&tiles, point(px(410.), px(150.))),
            Some(InputEvent::MouseMove { stream: 0, .. })
        ));
        pictures[1] = None;
        assert!(view.layout(&displays, pictures, 1.5, Some(&mut pan))[1].is_none());
    }

    #[test]
    fn view_requests_keep_the_selected_screen_first_and_respect_both_limits() {
        let displays: Vec<_> = (0..=MAX_STREAMS)
            .map(|i| display(i, i32::from(i) * 800, 0, 800, 600))
            .collect();
        assert!(
            DisplayMap::new(displays.clone(), vec![], 2)
                .shown
                .is_empty()
        );
        let mut screens = DisplayMap::new(displays.clone(), slots(&[2]), 2);
        assert_eq!(screens.shown, [displays[2].clone()]);
        assert_eq!(
            screens.request(7, 2, true),
            Some(Command::View {
                sid: 7,
                streams: vec![StreamView::display(2), StreamView::display(0)],
            })
        );
        screens = DisplayMap::new(displays.clone(), slots(&[2, 0]), u8::MAX);
        assert_eq!(
            screens.request(7, 0, false),
            Some(Command::View {
                sid: 7,
                streams: vec![StreamView::display(0)]
            })
        );
        let Some(Command::View { streams, .. }) = screens.request(7, MAX_STREAMS, true) else {
            panic!()
        };
        assert_eq!(streams.len(), MAX_STREAMS as usize);
        assert_eq!(streams[0].display, MAX_STREAMS);
        let single = DisplayMap::new(displays, slots(&[0, 1]), 0);
        assert_eq!(single.shown.len(), 1);
        assert!(single.request(7, 0, true).is_none());
    }

    #[test]
    fn hotplug_retires_removed_or_reassigned_streams_but_not_a_position_change() {
        let a = display(0, 0, 0, 800, 600);
        let b = display(1, 800, 0, 800, 600);
        let old = DisplayMap::new(vec![a.clone(), b.clone()], slots(&[0, 1]), 2);
        let mut moved = DisplayMap::new(vec![display(0, 0, -600, 800, 600)], slots(&[0]), 2);
        assert!(!old.remapped(&moved, 0));
        assert!(old.remapped(&moved, 1));
        moved.bindings[0].generation = 2;
        assert!(old.remapped(&moved, 0));
        let swapped = DisplayMap::new(vec![a.clone(), b.clone()], slots(&[1, 0]), 2);
        assert!(old.remapped(&swapped, 0) && old.remapped(&swapped, 1));
        let missing = DisplayMap::new(vec![a, b], slots(&[0, 77, 1]), MAX_STREAMS);
        assert_eq!(missing.shown.len(), 1);
        let unplugged = DisplayMap::new(Vec::new(), Vec::new(), MAX_STREAMS);
        assert!(old.remapped(&unplugged, 0));
        assert!(old.remapped(&unplugged, 1));
    }
}
