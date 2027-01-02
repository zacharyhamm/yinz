use super::*;

const RED: u32 = 0xffff_0000;
const BLUE: u32 = 0xff00_00ff;

fn filled(width: usize, height: usize, pixel: u32) -> Picture {
    Picture {
        width,
        height,
        pixels: vec![pixel; width * height],
    }
}

#[expect(unsafe_code, reason = "the function under test takes a raw pool")]
fn copy(
    bytes: &[u8],
    (offset, width, height, stride): (i32, i32, i32, i32),
    format: wl_shm::Format,
    scale: i32,
) -> Option<Picture> {
    let spec = BufferData {
        offset,
        width,
        height,
        stride,
        format,
    };
    // SAFETY: the pointer and the length are those of `bytes`.
    unsafe { Picture::copy_pool(bytes.as_ptr(), bytes.len(), &spec, scale) }
}

#[test]
fn a_copy_stays_inside_the_pool() {
    let bytes: Vec<u8> = (0..32).collect();
    let argb = wl_shm::Format::Argb8888;
    // Two rows of two pixels, with one unused pixel after the first.
    let picture = copy(&bytes, (4, 2, 2, 12), argb, 1).unwrap();
    assert_eq!(
        picture.pixels(),
        [0x0706_0504, 0x0b0a_0908, 0x1312_1110, 0x1716_1514]
    );
    // The last row needs no space after it.
    assert!(copy(&bytes, (12, 2, 2, 12), argb, 1).is_some());
    assert!(copy(&bytes, (13, 2, 2, 12), argb, 1).is_none());
    assert!(copy(&bytes, (0, 2, i32::MAX, i32::MAX), argb, 1).is_none());
    assert!(copy(&bytes, (-4, 2, 2, 12), argb, 1).is_none());
}

#[test]
fn a_scaled_buffer_keeps_one_pixel_for_each_unit() {
    let bytes: Vec<u8> = (0..16_u32).flat_map(|n| n.to_le_bytes()).collect();
    let picture = copy(&bytes, (0, 4, 4, 16), wl_shm::Format::Xrgb8888, 2).unwrap();
    assert_eq!((picture.width(), picture.height()), (2, 2));
    assert_eq!(
        picture.pixels(),
        [0xff00_0000, 0xff00_0002, 0xff00_0008, 0xff00_000a]
    );
}

#[test]
fn layers_cover_each_other_by_their_alpha() {
    assert_eq!(over(RED, BLUE), RED);
    assert_eq!(over(0, BLUE), BLUE);
    assert_eq!(over(0x8080_0000, BLUE), 0xff80_007f);
    // An app that does not multiply its colours cannot overflow into another channel.
    assert_eq!(over(0x00ff_ffff, 0xffff_ffff), 0xffff_ffff);
}

#[test]
fn a_window_includes_what_sticks_out_unless_it_names_its_size() {
    let (window, badge) = (filled(4, 4, RED), filled(2, 2, BLUE));
    let layers = [((0, 0).into(), &window), ((-1, 3).into(), &badge)];
    let all = Picture::window(&layers, None).unwrap();
    assert_eq!((all.width(), all.height()), (5, 5));
    assert_eq!(all.pixels()[..2], [0, RED]);
    assert_eq!(all.pixels()[3 * 5..3 * 5 + 3], [BLUE, BLUE, RED]);

    let geometry = Rectangle::new((0, 1).into(), (3, 3).into());
    let named = Picture::window(&layers, Some(geometry)).unwrap();
    assert_eq!((named.width(), named.height()), (3, 3));
    assert_eq!(named.pixels()[..3], [RED; 3]);
    assert_eq!(named.pixels()[6..], [BLUE, RED, RED]);
}

#[test]
fn a_far_surface_does_not_make_a_huge_picture() {
    let (window, far) = (filled(4, 4, RED), filled(1, 1, BLUE));
    let layers = [
        ((0, 0).into(), &window),
        ((i32::MAX, i32::MAX).into(), &far),
    ];
    let picture = Picture::window(&layers, None).unwrap();
    assert_eq!((picture.width(), picture.height()), (8192, 8192));
    assert_eq!(picture.pixels()[0], RED);
    assert_eq!(Picture::window(&[], None), None);
}
