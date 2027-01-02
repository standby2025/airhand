use super::{CACHED, CURSOR_SLOTS, Cursor, CursorVisibility, IMAGE, Kind, Output, VISIBLE};
use super::{VideoRect, contains};
use airhand_proto::media::{CursorSlot, CursorState, HEADER_LEN, cursor_packet};
use airhand_proto::session::{CursorShape, CursorVisibility::*};

fn packet(visibility: CursorVisibility, slot: Option<u8>, value: Option<u8>) -> Vec<u8> {
    cursor_packet(&CursorState {
        visibility,
        shape: slot.map(|slot| CursorSlot {
            slot,
            image: value.map(|v| CursorShape {
                width: 2,
                height: 1,
                hot_x: 1,
                hot_y: 0,
                rgba: vec![v, 255, 0, 128, 250, 254, 1, 0],
            }),
        }),
    })
}

#[test]
fn visibility_cache_replacement_and_reconnect_are_independent() {
    let mut cursor = Cursor::default();
    let value = |c: &Cursor| {
        c.slots[c.selected.unwrap()]
            .as_ref()
            .unwrap()
            .original
            .pixels[(0, 0)][0]
    };
    cursor.receive(&packet(Shown, Some(0), Some(100))).unwrap();
    assert_eq!(value(&cursor), 50);
    let mut popout = Cursor::default();
    popout.follow(&cursor);
    assert_eq!(value(&popout), 50);
    cursor.receive(&packet(Hidden, Some(3), Some(240))).unwrap();
    assert!(cursor.hidden());
    assert_eq!(value(&cursor), 120);
    cursor.cancel();
    assert_eq!(cursor.output(false, false), Output::System);
    cursor.receive(&packet(InFrame, None, None)).unwrap();
    assert!(!cursor.hidden());
    assert_eq!(cursor.visibility, Some(InFrame));
    assert_eq!(value(&cursor), 120);
    cursor.receive(&packet(Shown, Some(0), None)).unwrap();
    assert_eq!(value(&cursor), 50);
    cursor.receive(&packet(Shown, Some(0), Some(20))).unwrap();
    cursor.receive(&packet(Shown, Some(3), None)).unwrap();
    cursor.receive(&packet(Shown, Some(0), None)).unwrap();
    assert_eq!(value(&cursor), 10);
    popout.follow(&cursor);
    assert_eq!(value(&popout), 10);
    cursor.receive(&packet(Shown, Some(7), None)).unwrap();
    assert_eq!(value(&cursor), 10);
    cursor = Cursor::default();
    cursor.receive(&packet(Shown, Some(0), None)).unwrap();
    assert!(cursor.selected.is_none());
}

#[test]
fn extended_header_unknown_bits_and_premultiplied_pixels() {
    let mut p = packet(Shown, Some(1), Some(100));
    p[1] |= 0x80;
    p.splice(HEADER_LEN..HEADER_LEN, [255; 8]);
    p[3] += 8;
    let mut cursor = Cursor::default();
    cursor.receive(&p).unwrap();
    let b = &cursor.slots[1].as_ref().unwrap().original;
    assert_eq!(b.pixels.as_raw(), &[50, 128, 0, 128, 0, 0, 0, 0]);
    #[cfg(any(windows, target_os = "linux"))]
    assert_eq!(b.bgra(), [0, 128, 50, 128, 0, 0, 0, 0]);
    assert_eq!(b.hot, [1, 0]);
    assert_eq!(b.resize(b.dimensions(2.)).hot, [2, 0]);
    assert_eq!(b.resize(b.dimensions(0.5)).hot, [0, 0]);
}

#[test]
fn corrupt_packets_never_hide_lock_or_replace_a_valid_slot() {
    let mut cursor = Cursor::default();
    cursor.receive(&packet(Shown, Some(1), Some(100))).unwrap();
    let p = packet(Hidden, Some(1), Some(10));
    for n in 0..p.len() {
        assert!(cursor.receive(&p[..n]).is_none());
    }
    for (offset, byte) in [
        (0, Kind::Video as u8),
        (1, IMAGE | CACHED),
        (2, CURSOR_SLOTS),
        (3, 0),
        (3, 255),
        (8, 0),
        (9, 255),
        (10, 0),
        (11, 255),
    ] {
        let mut bad = p.clone();
        bad[offset] = byte;
        assert!(cursor.receive(&bad).is_none());
    }
    assert!(!cursor.hidden());
    assert_eq!(cursor.selected, Some(1));
    assert_eq!(
        cursor.slots[1].as_ref().unwrap().original.pixels[(0, 0)][0],
        50
    );
}

#[test]
fn hotspot_clamps_and_in_frame_never_implies_a_game_hide() {
    let mut p = packet(InFrame, Some(0), Some(128));
    p[12..16].fill(255);
    p[1] &= !VISIBLE;
    let mut cursor = Cursor::default();
    cursor.receive(&p).unwrap();
    assert_eq!(cursor.slots[0].as_ref().unwrap().original.hot, [1, 0]);
    assert!(!cursor.hidden());
    assert_eq!(cursor.output(false, false), Output::Video);
}

#[test]
fn desktop_keeps_the_system_pointer_independent_of_remote_shape_or_visibility() {
    let mut cursor = Cursor::default();
    for visibility in [Shown, InFrame, Hidden, Shown] {
        cursor
            .receive(&packet(visibility, Some(0), Some(100)))
            .unwrap();
        assert_eq!(cursor.output(true, false), Output::System);
        assert_eq!(cursor.output(true, true), Output::System);
    }
    assert_eq!(cursor.output(false, false), Output::Shape);
    assert_eq!(cursor.output(false, true), Output::Video);
}

#[test]
fn only_live_physical_tiles_are_cursor_or_lock_targets() {
    let tile = |left| {
        Some(VideoRect {
            left,
            top: 54.,
            width: 160.,
            height: 90.,
        })
    };
    let tiles = [tile(10.), None, tile(200.)];
    let hit = |p| contains(&tiles, 1.5, p);
    assert!(!hit([15, 80]));
    assert!(hit([15, 81]));
    assert!(hit([254, 215]));
    assert!(!hit([255, 215]));
    assert!(!hit([280, 90]));
    assert!(hit([300, 81]));
    assert!(!hit([300, 216]));
    assert!(!hit([540, 81]));
}
