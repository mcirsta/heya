//! Exercise Skia's actual CPU surface without a native window or graphics device.
use std::cell::{Cell, RefCell};
use std::num::NonZeroU32;
use std::rc::Rc;

use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_renderer_skia::software_surface::{RenderBuffer, SoftwareSurface};
use i_slint_renderer_skia::{SkiaRenderer, skia_safe::ColorType};
use slint::platform::{Platform, PlatformError, Renderer, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, Window};

struct CpuBuffer(Rc<RefCell<Vec<u8>>>);

impl RenderBuffer for CpuBuffer {
    fn with_buffer(
        &self,
        _window: &Window,
        size: PhysicalSize,
        render: &mut dyn FnMut(
            NonZeroU32,
            NonZeroU32,
            ColorType,
            u8,
            &mut [u8],
        ) -> Result<Option<DirtyRegion>, PlatformError>,
    ) -> Result<(), PlatformError> {
        let mut pixels = self.0.borrow_mut();
        pixels.resize(size.width as usize * size.height as usize * 4, 0);
        render(
            size.width.try_into().unwrap(),
            size.height.try_into().unwrap(),
            ColorType::BGRA8888,
            0,
            &mut pixels,
        )?;
        Ok(())
    }
}

struct CpuWindow {
    window: Window,
    renderer: SkiaRenderer,
    size: Cell<PhysicalSize>,
}

impl WindowAdapter for CpuWindow {
    fn window(&self) -> &Window {
        &self.window
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
}

struct CpuPlatform(Rc<CpuWindow>);

impl Platform for CpuPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn platform() -> (Rc<CpuWindow>, Rc<RefCell<Vec<u8>>>) {
    let pixels = Rc::new(RefCell::new(Vec::new()));
    let adapter = Rc::new_cyclic(|weak| CpuWindow {
        window: Window::new(weak.clone()),
        renderer: SkiaRenderer::new_with_surface(
            &Default::default(),
            Box::new(SoftwareSurface::from(CpuBuffer(pixels.clone()))),
        ),
        size: Cell::new(PhysicalSize::new(1200, 800)),
    });
    slint::platform::set_platform(Box::new(CpuPlatform(adapter.clone()))).unwrap();
    (adapter, pixels)
}

#[test]
fn app_renders_and_resizes_on_skia_cpu_without_a_gpu() {
    let (adapter, pixels) = platform();
    let ui = crate::AppWindow::new().unwrap();
    ui.set_show_conversation(true);
    ui.set_draft("Synthetic text 😅\nUnicode: sănătoși, 日本語".into());
    ui.show().unwrap();
    for (width, height) in [(1200, 800), (520, 700), (1000, 600)] {
        adapter.size.set(PhysicalSize::new(width, height));
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        slint::platform::update_timers_and_animations();
        assert!(matches!(
            adapter.renderer.render().unwrap(),
            i_slint_core::renderer::DrawOutcome::Success
        ));
        let pixels = pixels.borrow();
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        let (colors, _) = pixels.as_chunks::<4>();
        assert!(colors.iter().any(|pixel| pixel != &colors[0]));
    }
    ui.hide().unwrap();
}

/// Selecting message text must paint the highlight, not only move the offsets.
/// A fully transparent TextInput draws nothing at all, highlight included, so
/// linked messages (whose glyphs come from a StyledText) are the case to watch.
#[test]
fn selected_message_text_is_highlighted_with_and_without_links() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;

    let (adapter, pixels) = platform();
    let ui = crate::AppWindow::new().unwrap();
    ui.set_demo_mode(true);
    ui.set_show_conversation(true);
    let mut demo = crate::fixtures::demo();
    demo.select(1);
    let mut view = demo.conversation();
    let first = view.messages[0].clone();
    let mut id = first.id;
    ui.show().unwrap();
    ui.window().dispatch_event(WindowEvent::Resized {
        size: slint::LogicalSize::new(1200., 800.),
    });
    let roles = "• 12-1 Synthetic role – Știință – Remote\n".repeat(60);
    for dark in [false, true] {
        ui.global::<crate::Theme>().set_dark(dark);
        let accent = ui.global::<crate::Theme>().get_accent();
        let accent = [accent.blue(), accent.green(), accent.red(), 255];
        for text in [
            "Plain synthetic text to select".to_owned(),
            "Synthetic text https://example.invalid/one to select".to_owned(),
            format!("💡 *Heading*\n{roles}"),
            format!("💡 *Heading*\n{roles}https://example.invalid/more"),
        ] {
            let mut message = first.clone();
            id += 1; // A new row, without the previous selection.
            message.id = id;
            message.text = text.as_str().into();
            message.content = Default::default();
            view.messages = std::sync::Arc::from([message]);
            crate::presentation::conversation(&ui, &view, true);
            ui.invoke_layout_timeline();
            let body = ElementHandle::find_by_element_id(&ui, "MessageBubble::body")
                .next()
                .unwrap();
            let p = body.absolute_position();
            // Tall messages start above the window; press where they show.
            let y = if body.size().height > 400. {
                400.
            } else {
                p.y + body.size().height / 2.
            };
            let from = slint::LogicalPosition::new(p.x + 2., y);
            let to = slint::LogicalPosition::new(p.x + 150., y);
            // Accent pixels in the strip the drag covers.
            let highlighted = || {
                slint::platform::update_timers_and_animations();
                let _ = adapter.renderer.render().unwrap();
                let pixels = pixels.borrow();
                let (colors, _) = pixels.as_chunks::<4>();
                (y as usize - 5..y as usize + 5)
                    .flat_map(|row| {
                        &colors[row * 1200 + from.x as usize..row * 1200 + to.x as usize]
                    })
                    .filter(|pixel| **pixel == accent)
                    .count()
            };
            assert_eq!(highlighted(), 0, "dark={dark} before selecting {text:.40?}");
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position: from });
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: from,
                button: PointerEventButton::Left,
            });
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position: to });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: to,
                button: PointerEventButton::Left,
            });
            let count = highlighted();
            let selected = ui.get_message_text_selection();
            assert_ne!(selected.anchor, selected.cursor);
            assert!(count > 500, "dark={dark} {count} pixels for {text:.40?}");
        }
    }
    ui.hide().unwrap();
}

slint::slint! {
    export component OpacityScene inherits Window {
        width: 400px; height: 200px; background: white;
        // Overflow must participate in group opacity, including its overlap.
        Rectangle {
            x: 20px; y: 20px; width: 40px; height: 40px;
            background: red; opacity: 0.5;
            Rectangle {x: -10px; y: 10px; width: 70px; height: 20px; background: blue;}
        }
        // Transform the overflowing child, not the opacity item's geometry.
        Rectangle {
            x: 100px; y: 20px; width: 20px; height: 20px; opacity: 0.5;
            Rectangle {x: 0px; y: 0px; width: 40px; height: 20px; background: blue; transform-rotation: 90deg; transform-origin: {x: 0px, y: 0px};}
            Rectangle {width: 10px; height: 10px; background: blue;}
        }
        // An offscreen parent may have a visible child inside an ancestor clip.
        Rectangle {
            x: 200px; y: 20px; width: 50px; height: 50px; clip: true;
            Rectangle {
                x: 2000px; y: -8000px; width: 50px; height: 50px;
                background: red; opacity: 0.5;
                Rectangle {x: -1990px; y: 8030px; width: 50px; height: 50px; background: blue;}
            }
        }
    }
}

#[test]
fn bounded_opacity_layers_preserve_overflow_transforms_and_clipping() {
    let (adapter, pixels) = platform();
    let ui = OpacityScene::new().unwrap();
    ui.show().unwrap();
    for (width, height, scale) in [
        (400, 200, 1.),
        (900, 600, 1.),
        (400, 200, 2.),
        (400, 200, 1.),
    ] {
        ui.window().dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        let physical = PhysicalSize::new(
            (width as f32 * scale) as u32,
            (height as f32 * scale) as u32,
        );
        adapter.size.set(physical);
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        assert!(matches!(
            adapter.renderer.render().unwrap(),
            i_slint_core::renderer::DrawOutcome::Success
        ));
        let pixels = pixels.borrow();
        let check = |x: usize, y: usize, bgra: [u8; 4]| {
            let offset = ((y as f32 * scale) as usize * physical.width as usize
                + (x as f32 * scale) as usize)
                * 4;
            let actual = &pixels[offset..offset + 4];
            assert!(
                actual.iter().zip(bgra).all(|(&a, b)| a.abs_diff(b) <= 2),
                "pixel ({x},{y}) at {width}x{height}: {actual:?}, expected {bgra:?}"
            );
        };
        check(25, 25, [128, 128, 255, 255]);
        check(15, 35, [255, 128, 128, 255]);
        check(25, 35, [255, 128, 128, 255]);
        check(90, 50, [255, 128, 128, 255]);
        check(220, 60, [255, 128, 128, 255]);
        check(260, 60, [255, 255, 255, 255]);
    }
    ui.hide().unwrap();
}

#[cfg(windows)]
slint::slint! {
    export component EmojiScene inherits Window {
        in property <string> emoji-font;
        width: 460px; height: 120px; background: white;
        // The picker names the emoji family; message text reaches it through
        // the generic emoji fallback.
        Text {
            x: 20px; y: 20px; width: 80px; height: 80px;
            text: "😀"; font-family: root.emoji-font; font-size: 48px; color: black;
            horizontal-alignment: center; vertical-alignment: center;
        }
        Text {
            x: 120px; y: 20px; width: 180px; height: 80px;
            text: "Hi 🇷🇴"; font-size: 48px; color: black; vertical-alignment: center;
        }
        // The same flag at its unscaled size, for comparison.
        Text {
            x: 320px; y: 20px; width: 120px; height: 80px;
            text: "🇷🇴"; font-family: root.emoji-font; font-size: 48px; color: black;
            vertical-alignment: center;
        }
    }

    export component StemScene inherits Window {
        in property <length> size: 16px;
        width: 120px; height: 60px; background: white;
        Text { x: 20px; y: 10px; text: "l l"; font-size: root.size; color: black; }
    }
}

/// Renders `scene` on Skia's CPU surface at `scale` and returns its BGRA
/// pixels with their physical width and height.
#[cfg(windows)]
fn render_at(
    adapter: &CpuWindow,
    pixels: &RefCell<Vec<u8>>,
    window: &Window,
    logical: (f32, f32),
    scale: f32,
) -> (Vec<[u8; 4]>, usize, usize) {
    let (width, height) = (logical.0 * scale, logical.1 * scale);
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    adapter
        .size
        .set(PhysicalSize::new(width as u32, height as u32));
    window.dispatch_event(WindowEvent::Resized {
        size: slint::LogicalSize::new(logical.0, logical.1),
    });
    assert!(matches!(
        adapter.renderer.render().unwrap(),
        i_slint_core::renderer::DrawOutcome::Success
    ));
    let pixels = pixels.borrow();
    let (colors, _) = pixels.as_chunks::<4>();
    (colors.to_vec(), width as usize, height as usize)
}

/// Windows draws the bundled Noto Color Emoji through Skia's DirectWrite font
/// manager, which must render its PNG bitmap glyphs in color at text size.
/// Emoji in message text draw larger by the shaper's factor, centred on the text.
#[cfg(windows)]
#[test]
fn bundled_color_emoji_draws_in_color_inside_its_text_box() {
    let (adapter, pixels) = platform();
    crate::font_emoji::register_with_slint();
    let ui = EmojiScene::new().unwrap();
    ui.set_emoji_font(crate::font_emoji::FAMILY.into());
    ui.show().unwrap();
    for scale in [1., 2., 1.] {
        let (colors, width, height) =
            render_at(&adapter, &pixels, ui.window(), (460., 120.), scale);
        let colored = |[blue, green, red, _]: [u8; 4]| {
            blue.max(green).max(red) - blue.min(green).min(red) > 80
        };
        // Logical bounds (left, top, right, bottom) of colored or any
        // non-white pixels between two logical x positions.
        let bounds = |from: f32, to: f32, only_colored: bool| {
            let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for y in 0..height {
                for x in (from * scale) as usize..(to * scale) as usize {
                    let pixel = colors[y * width + x];
                    if if only_colored {
                        colored(pixel)
                    } else {
                        pixel != [255; 4]
                    } {
                        let (x, y) = (x as f32 / scale, y as f32 / scale);
                        b = (b.0.min(x), b.1.min(y), b.2.max(x + 1.), b.3.max(y + 1.));
                    }
                }
            }
            b
        };
        // The picker glyph: in color, about one em, centred in its 80 px box.
        let (left, top, right, bottom) = bounds(0., 110., true);
        assert_eq!((left, top, right, bottom), bounds(0., 110., false));
        assert!(left >= 20. && top >= 20. && right <= 100. && bottom <= 100.);
        assert!(
            (40.0..=58.).contains(&(bottom - top)),
            "{scale}: {top}..{bottom}"
        );
        assert!(((left + right) / 2. - 60.).abs() <= 3.);
        assert!(((top + bottom) / 2. - 60.).abs() <= 3.);
        // In message text the flag is the last run of inked columns after
        // "Hi" (ClearType may tint the letters, so color alone cannot find
        // it). It is mostly color, larger than the flag in the emoji
        // family, and centred on the H, whose left stem gives its cap height
        // and baseline.
        let inked = |x: usize| (0..height).any(|y| colors[y * width + x] != [255; 4]);
        let from = (110. * scale) as usize;
        let end = (from..(320. * scale) as usize)
            .rev()
            .find(|&x| inked(x))
            .unwrap()
            + 1;
        let flag_start = (from..end).rev().find(|&x| !inked(x)).unwrap() + 1;
        let (left, top, right, bottom) =
            bounds(flag_start as f32 / scale, end as f32 / scale, false);
        let pixels = (flag_start..end)
            .flat_map(|x| (0..height).map(move |y| y * width + x))
            .filter(|&i| colors[i] != [255; 4]);
        let ink = pixels.clone().count();
        let tinted = pixels.filter(|&i| colored(colors[i])).count();
        assert!(
            tinted * 2 > ink,
            "{scale}: {tinted} of {ink} flag pixels in color"
        );
        let (h_left, h_top, _, h_bottom) = bounds(110., 140., false);
        assert!(h_left >= 120., "{scale}: {h_left}");
        assert!(left > 160. && right <= 310. && top >= 20. && bottom <= 100.);
        let (_, unscaled_top, _, unscaled_bottom) = bounds(320., 460., true);
        let ratio = (bottom - top) / (unscaled_bottom - unscaled_top);
        let larger = i_slint_core::textlayout::sharedparley::parley::INLINE_EMOJI_SCALE;
        assert!((ratio - larger).abs() < 0.08, "{scale}: {ratio}");
        let offset = (top + bottom) / 2. - (h_top + h_bottom) / 2.;
        assert!(
            offset.abs() <= 48. * 0.1,
            "{scale}: flag centre {offset} from the H's"
        );
    }
    ui.hide().unwrap();
}

#[cfg(windows)]
slint::slint! {
    export component FitScene inherits Window {
        in property <length> size;
        in property <string> family;
        // A hundred lines, so the height gives the exact line height.
        in property <string> lines;
        out property <length> line: probe.preferred-height / 100;
        width: 340px; height: 100px; background: white;
        probe := Text { visible: false; text: root.lines; font-size: root.size; font-family: root.family; }
        // An emoji in text and alone: first with far more room than it needs,
        // then in a box of exactly its line. Text items clip to their box.
        TextInput {
            x: 20px; y: 10px; width: 90px; height: root.line + 40px; vertical-alignment: center;
            text: "Hi 😀"; font-size: root.size; font-family: root.family; color: black; read-only: true;
        }
        TextInput {
            x: 120px; y: 30px; width: 90px; height: root.line;
            text: "Hi 😀"; font-size: root.size; font-family: root.family; color: black; read-only: true;
        }
        TextInput {
            x: 220px; y: 10px; width: 50px; height: root.line + 40px; vertical-alignment: center;
            text: "😀"; font-size: root.size; font-family: root.family; color: black; read-only: true;
        }
        TextInput {
            x: 280px; y: 30px; width: 50px; height: root.line;
            text: "😀"; font-size: root.size; font-family: root.family; color: black; read-only: true;
        }
    }
}

/// Emoji in text draw larger than the text but must fit its line: the
/// composer, message text and captions are boxes of exactly their lines, and
/// text items clip to their box. At 4/3 the size, every case here lost 3-6%
/// of the emoji; 3 px of hidden room in message text hid that there only.
#[cfg(windows)]
#[test]
fn inline_emoji_fit_inside_their_text_line() {
    let (adapter, pixels) = platform();
    crate::font_emoji::register_with_slint();
    let ui = FitScene::new().unwrap();
    ui.set_lines("a\n".repeat(99).into());
    ui.show().unwrap();
    // The bundled default and the System choice in Settings.
    for family in ["Inter", "Segoe UI"] {
        for size in [12., 14., 15., 17.] {
            ui.set_family(family.into());
            ui.set_size(size);
            for scale in [1., 1.25, 1.5, 2.] {
                let (colors, width, height) =
                    render_at(&adapter, &pixels, ui.window(), (340., 100.), scale);
                let inked = |x: usize| (0..height).any(|y| colors[y * width + x] != [255; 4]);
                // Darkness of the emoji: the last inked run of columns
                // between two logical x positions.
                let ink = |from: f32, to: f32| {
                    let from = (from * scale) as usize;
                    let end = (from..(to * scale) as usize)
                        .rev()
                        .find(|&x| inked(x))
                        .unwrap()
                        + 1;
                    let start = (from..end).rev().find(|&x| !inked(x)).unwrap() + 1;
                    (start..end)
                        .flat_map(|x| (0..height).map(move |y| y * width + x))
                        .map(|i| 765 - colors[i][..3].iter().map(|&c| u32::from(c)).sum::<u32>())
                        .sum::<u32>() as f32
                };
                for (place, whole, tight) in [
                    ("in text", ink(10., 115.), ink(115., 215.)),
                    ("alone", ink(215., 275.), ink(275., 340.)),
                ] {
                    // Baselines snap to whole pixels, so two drawings of the
                    // same emoji differ by up to about 0.5%.
                    assert!(
                        tight > whole * 0.99,
                        "{family} {size} px at {scale}, {place}: {:.1}% cut",
                        100. * (1. - tight / whole)
                    );
                }
            }
        }
    }
    ui.hide().unwrap();
}

/// The system's ClearType setting, read independently of the renderer:
/// `Some(true)` for BGR stripes, `Some(false)` for RGB, `None` when off.
#[cfg(windows)]
#[allow(unsafe_code)]
fn cleartype_bgr() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{
        FE_FONTSMOOTHINGCLEARTYPE, FE_FONTSMOOTHINGORIENTATIONBGR, SPI_GETFONTSMOOTHING,
        SPI_GETFONTSMOOTHINGORIENTATION, SPI_GETFONTSMOOTHINGTYPE, SYSTEM_PARAMETERS_INFO_ACTION,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let get = |action: SYSTEM_PARAMETERS_INFO_ACTION| {
        let mut value = 0u32;
        // SAFETY: each action writes one 32-bit BOOL or UINT.
        unsafe {
            SystemParametersInfoW(
                action,
                0,
                Some((&raw mut value).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .unwrap();
        value
    };
    (get(SPI_GETFONTSMOOTHING) != 0 && get(SPI_GETFONTSMOOTHINGTYPE) == FE_FONTSMOOTHINGCLEARTYPE)
        .then(|| get(SPI_GETFONTSMOOTHINGORIENTATION) == FE_FONTSMOOTHINGORIENTATIONBGR)
}

/// Text follows the system's ClearType setting: with ClearType on, a black
/// stem's left and right edges tint in the order of the display's stripes;
/// with it off, text stays grayscale.
#[cfg(windows)]
#[test]
fn text_follows_the_system_cleartype_setting() {
    let (adapter, pixels) = platform();
    let ui = StemScene::new().unwrap();
    ui.show().unwrap();
    let cleartype = cleartype_bgr();
    // Physical sizes from 16 to 32 px, including 15 px text at 150 %. Skia's
    // DirectWrite scaler draws text from about 56 physical px in grayscale.
    for (size, scale) in [(16., 1.), (15., 1.5), (16., 2.)] {
        ui.set_size(size);
        let (colors, width, height) = render_at(&adapter, &pixels, ui.window(), (120., 60.), scale);
        // Red minus blue, summed over each stem's left and right halves on
        // rows through the stems.
        let (mut left, mut right, mut chroma) = (0i64, 0i64, 0u8);
        for y in (height * 2 / 5)..(height * 3 / 5) {
            let row = &colors[y * width..(y + 1) * width];
            let mut x = 0;
            while x < width {
                if row[x] == [255; 4] {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < width && row[x] != [255; 4] {
                    x += 1;
                }
                let middle = (start + x) as f32 / 2.;
                for (i, [blue, green, red, _]) in row.iter().enumerate().take(x).skip(start) {
                    chroma = chroma.max(red.max(green).max(blue) - red.min(green).min(blue));
                    let tint = i64::from(*red) - i64::from(*blue);
                    if (i as f32 + 0.5) < middle {
                        left += tint;
                    } else {
                        right += tint;
                    }
                }
            }
        }
        match cleartype {
            None => assert!(chroma <= 2, "{scale}: grayscale text has chroma {chroma}"),
            Some(bgr) => {
                // RGB stripes: a stem's left edge leaves red lit and blue
                // covered, its right edge the reverse.
                let (left, right) = if bgr { (-left, -right) } else { (left, right) };
                assert!(chroma > 40, "{scale}: ClearType text has chroma {chroma}");
                assert!(left > 0 && right < 0, "{scale}: tints {left} {right}");
            }
        }
    }
    ui.hide().unwrap();
}

/// Draws a synthetic call window. `HEYA_TEST_CALL_WINDOW_IMAGES` keeps the images.
#[test]
fn call_window_renders_on_skia_cpu() {
    use crate::presentation_call_window::tests::{frames, portrait};
    use crate::ui::{AudioCall, CallVideo, CallWindow};
    let (adapter, pixels) = platform();
    let window = CallWindow::new().unwrap();
    let call = window.global::<AudioCall>();
    call.set_title("Alex Morgan".into());
    call.set_initials("AM".into());
    call.set_time("2:05".into());
    call.set_phase(5);
    call.set_video(true);
    call.set_can_mute(true);
    window.show().unwrap();
    for (name, width, height, upright, fill, peer) in [
        ("portrait", 760, 520, true, false, true),
        ("portrait-filled", 760, 520, true, true, true),
        ("landscape", 1280, 720, false, false, true),
        ("small", 300, 260, false, false, true),
        ("tall", 360, 640, true, false, true),
        ("camera-off", 560, 400, true, false, false),
    ] {
        window.set_fill(fill);
        let mut shown = frames(if upright {
            portrait()
        } else {
            crate::fixtures::video_pixels(1.5)
        });
        shown.peer_on = peer;
        shown.remote_number = width as i32;
        crate::presentation_calling::show_frames(&window.global::<CallVideo>(), &shown);
        adapter.size.set(PhysicalSize::new(width, height));
        window.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        slint::platform::update_timers_and_animations();
        assert!(matches!(
            adapter.renderer.render().unwrap(),
            i_slint_core::renderer::DrawOutcome::Success
        ));
        let mut image = pixels.borrow().clone();
        assert_eq!(image.len(), (width * height * 4) as usize);
        for pixel in image.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        // The end-call button is drawn in every layout.
        assert!(
            image
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3] == [0xe3, 0x3f, 0x4f]),
            "{name}"
        );
        if let Some(folder) = std::env::var_os("HEYA_TEST_CALL_WINDOW_IMAGES") {
            image::RgbaImage::from_raw(width, height, image)
                .unwrap()
                .save(std::path::Path::new(&folder).join(format!("{name}.png")))
                .unwrap();
        }
    }
}

/// Draws the doodle strength setting. `HEYA_TEST_DOODLE_IMAGES` keeps the images.
#[test]
fn doodle_strength_changes_its_preview() {
    let (adapter, pixels) = platform();
    let ui = crate::AppWindow::new().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _tasks = crate::presentation_preferences::attach(
        &ui,
        &runtime,
        Default::default(),
        None,
        "Synthetic settings",
    );
    ui.set_settings_open(true);
    ui.show().unwrap();
    for (width, height) in [(1200, 800), (520, 800)] {
        adapter.size.set(PhysicalSize::new(width, height));
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        let mut previous = None;
        for strength in [0, 100, 300] {
            ui.invoke_preference_changed("wallpaper_strength".into(), strength);
            ui.invoke_refresh_settings();
            slint::platform::update_timers_and_animations();
            let _ = adapter.renderer.render().unwrap();
            let mut image = pixels.borrow().clone();
            for pixel in image.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            assert_ne!(previous.as_ref(), Some(&image), "{width} at {strength}%");
            previous = Some(image.clone());
            if let Some(folder) = std::env::var_os("HEYA_TEST_DOODLE_IMAGES") {
                image::RgbaImage::from_raw(width, height, image)
                    .unwrap()
                    .save(std::path::Path::new(&folder).join(format!("{width}-{strength}.png")))
                    .unwrap();
            }
        }
    }
}

/// Every state of the deletion dialog, drawn. `HEYA_TEST_ERASE_IMAGES` keeps
/// the images.
#[test]
fn deletion_dialog_fits_and_draws_each_state() {
    let (adapter, pixels) = platform();
    let ui = crate::AppWindow::new().unwrap();
    ui.set_storage_erase(true);
    ui.set_storage_dialog(true);
    ui.show().unwrap();
    for (width, height) in [(1000, 700), (520, 480)] {
        adapter.size.set(PhysicalSize::new(width, height));
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        let mut previous = None;
        for (name, busy, failed) in [
            ("ask", false, false),
            ("busy", true, false),
            ("failed", false, true),
        ] {
            ui.set_storage_busy(busy);
            ui.set_storage_first_run(failed);
            ui.set_storage_error(
                if failed {
                    crate::connection::Failure::Erase.message()
                } else {
                    ""
                }
                .into(),
            );
            slint::platform::update_timers_and_animations();
            let _ = adapter.renderer.render().unwrap();
            let mut image = pixels.borrow().clone();
            for pixel in image.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            assert_ne!(previous.as_ref(), Some(&image), "{name}");
            previous = Some(image.clone());
            if let Some(folder) = std::env::var_os("HEYA_TEST_ERASE_IMAGES") {
                image::RgbaImage::from_raw(width, height, image)
                    .unwrap()
                    .save(std::path::Path::new(&folder).join(format!("{width}-{name}.png")))
                    .unwrap();
            }
        }
    }
}
