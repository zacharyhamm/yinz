use super::*;

#[test]
fn kitty_upscale_samples_the_clipped_part_of_a_reused_texture() {
    // Spec: "The image will be scaled (enlarged/shrunk) as needed to fit the specified area."
    with_renderer(|renderer| {
        let initial = scene(0, [0, 255, 0, 255]);
        pixels(renderer, &initial);
        let mut enlarged = scene(0, [0, 0, 0, 255]);
        let quad = &mut enlarged.images[0];
        quad.revision += 1;
        std::rc::Rc::make_mut(&mut quad.image).pixels[4] = 255;
        quad.display_size = (4, 2);
        quad.source_x = 1;
        // The middle two pixels of the 4-wide raster are 1/4 and 3/4 red.
        let result = pixels(renderer, &enlarged);
        assert!(result[0].abs_diff(64) <= 1, "{result:?}");
        assert!(result[4].abs_diff(191) <= 1, "{result:?}");
        assert_eq!(pixels(renderer, &initial), [0, 255, 0, 255].repeat(2));
    });
}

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
