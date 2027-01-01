use super::*;

#[test]
fn replacing_a_tile_reuses_storage_and_preserves_hidden_residents() {
    with_renderer(|renderer| {
        let original = scene(0, [255, 0, 0, 255]);
        let first = ImageKey::Kitty(1);
        let next = ImageKey::Kitty(2);
        let other = ImageKey::Sixel(1);
        let red = pixels(renderer, &original);
        let retained = renderer.images[&first].texture;

        let mut tile = scene(0, [0, 0, 255, 255]);
        tile.images[0].key = next;
        tile.resident_images.push(next);
        assert_eq!(&pixels(renderer, &tile)[4..], &[0, 0, 255, 255]);
        let recyclable = renderer.images[&next].texture;
        assert_ne!(retained, recyclable);

        let mut replacement = scene(0, [255, 255, 0, 255]);
        replacement.images[0].key = other;
        replacement.resident_images = vec![other, first];
        assert_eq!(&pixels(renderer, &replacement)[4..], &[255, 255, 0, 255]);
        assert_eq!(renderer.images[&other].texture, recyclable);
        assert!(!renderer.images.contains_key(&next));
        assert_eq!(pixels(renderer, &original), red);
        assert_eq!(renderer.images[&first].texture, retained);
        assert_eq!(renderer.image_textures(), 1);
    });
}
