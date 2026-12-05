use super::*;

#[test]
fn labels_cap_at_ninety_nine() {
    assert_eq!(label(1), "1");
    assert_eq!(label(99), "99");
    assert_eq!(label(100), "99+");
}

#[test]
fn badges_are_round_with_light_text_and_become_icons() {
    for (count, side) in [(1, 16), (42, 20), (1000, 32)] {
        let png = draw(count, side).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (side, side));
        assert_eq!(image.get_pixel(0, 0)[3], 0, "corners stay transparent");
        let opaque = image.pixels().filter(|p| p[3] == 255).count();
        let light = image
            .pixels()
            .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
            .count();
        assert!(
            opaque > (side * side / 2) as usize,
            "{count}: a filled circle"
        );
        assert!(light > 0, "{count}: the digits are drawn");
        let icon = icon(count).unwrap();
        unsafe { DestroyIcon(icon) }.unwrap();
    }
}
