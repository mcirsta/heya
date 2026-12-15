//! Picker coverage through the same font and shaper used by Slint on Linux and
//! Windows. macOS asks CoreText instead (see macos.rs).
use i_slint_core::textlayout::sharedparley::{fontique, parley};
use std::{collections::HashSet, sync::OnceLock};

/// The emoji face Heya's theme renders with: the system package on Linux, the
/// bundled copy on Windows.
pub const FAMILY: &str = "Noto Color Emoji";

/// Windows 10's Segoe UI Emoji has no flags and lacks recent emoji, so the
/// Windows build carries Noto Color Emoji (see docs/windows.md).
#[cfg(windows)]
fn bundled_font() -> fontique::Blob<u8> {
    static FONT: OnceLock<fontique::Blob<u8>> = OnceLock::new();
    FONT.get_or_init(|| {
        let data: &'static [u8] = include_bytes!("../ui/assets/NotoColorEmoji.ttf");
        fontique::Blob::new(std::sync::Arc::new(data))
    })
    .clone()
}

/// Adds the bundled font to `collection` and puts it ahead of the system's
/// emoji family, which message text falls back to (docs/color-emoji.md).
#[cfg(windows)]
pub fn register_bundled_font(collection: &mut fontique::Collection) {
    let bundled: Vec<_> = collection
        .register_fonts(bundled_font(), None)
        .into_iter()
        .map(|(family, _)| family)
        .collect();
    let system: Vec<_> = collection
        .generic_families(fontique::GenericFamily::Emoji)
        .filter(|family| !bundled.contains(family))
        .collect();
    collection.set_generic_families(
        fontique::GenericFamily::Emoji,
        bundled.into_iter().chain(system),
    );
    add_symbol_fallback(collection);
}

/// Segoe UI and Inter lack text-style symbols such as ❤︎ (U+2764 U+FE0E), and
/// the system fallback does not supply them, so they drew as missing glyphs.
/// Segoe UI Symbol follows the system's fallback for the scripts those
/// symbols resolve to.
#[cfg(windows)]
fn add_symbol_fallback(collection: &mut fontique::Collection) {
    let Some(symbol) = collection.family_id("Segoe UI Symbol") else {
        return;
    };
    for script in [*b"Zyyy", *b"Latn"] {
        let key = fontique::FallbackKey::new(fontique::Script::from_bytes(script), None);
        let mut families: Vec<_> = collection.fallback_families(key).collect();
        if !families.contains(&symbol) {
            families.push(symbol);
            collection.set_fallbacks(key, families.into_iter());
        }
    }
}

/// Inter, Heya's default text font, under the family name the theme uses
/// ("Inter"; the file names itself "Inter Variable"). Windows has no Inter, so
/// the Windows build carries the upright variable font; italic is synthesized.
#[cfg(windows)]
fn bundled_inter() -> fontique::Blob<u8> {
    static FONT: OnceLock<fontique::Blob<u8>> = OnceLock::new();
    FONT.get_or_init(|| {
        let data: &'static [u8] = include_bytes!("../ui/assets/InterVariable.ttf");
        fontique::Blob::new(std::sync::Arc::new(data))
    })
    .clone()
}

#[cfg(windows)]
fn register_inter(collection: &mut fontique::Collection) {
    collection.register_fonts(
        bundled_inter(),
        Some(fontique::FontInfoOverride {
            family_name: Some("Inter"),
            ..Default::default()
        }),
    );
}

/// Registers the bundled fonts (Noto Color Emoji and Inter) in Slint's
/// process-wide collection. Call once, on the UI thread, once the platform is
/// selected and before any text is laid out.
#[cfg(windows)]
pub fn register_with_slint() {
    let mut collection = slint::fontique_011::shared_collection();
    register_bundled_font(&mut collection);
    register_inter(&mut collection);
}

static EMOJI_SUPPORT: OnceLock<Option<HashSet<&'static str>>> = OnceLock::new();

pub fn prepare_emoji_support() {
    EMOJI_SUPPORT.get_or_init(|| {
        let mut values = Vec::new();
        for emoji in emojis::iter() {
            if let Some(tones) = emoji.skin_tones() {
                values.extend(tones.map(|e| e.as_str()));
            } else {
                values.push(emoji.as_str());
            }
        }
        supported_emojis(values, FAMILY)
    });
}

pub fn supports_emoji(emoji: &str) -> bool {
    prepare_emoji_support();
    EMOJI_SUPPORT
        .get()
        .unwrap()
        .as_ref()
        .is_some_and(|supported| supported.contains(emoji))
}

pub fn font_available() -> bool {
    prepare_emoji_support();
    EMOJI_SUPPORT.get().unwrap().is_some()
}

fn supported_emojis(
    values: impl IntoIterator<Item = &'static str>,
    family: &str,
) -> Option<HashSet<&'static str>> {
    let mut fonts = parley::FontContext::new();
    #[cfg(windows)]
    register_bundled_font(&mut fonts.collection);
    let mut query = fonts.collection.query(&mut fonts.source_cache);
    query.set_families([fontique::QueryFamily::Named(family)]);
    let mut emoji_font = None;
    query.matches_with(|font| {
        emoji_font = Some(font.blob.id());
        fontique::QueryStatus::Stop
    });
    drop(query);
    let emoji_font = emoji_font?;
    let mut context = parley::LayoutContext::<()>::new();
    let mut width = |text: &str| {
        let mut builder = context.ranged_builder(&mut fonts, text, 1., false);
        builder.push_default(parley::StyleProperty::FontSize(24.));
        builder.push_default(parley::StyleProperty::FontFamily(
            parley::FontFamily::Single(parley::style::FontFamilyName::named(family)),
        ));
        let mut layout = builder.build(text);
        layout.break_all_lines(None);
        let mut count = 0;
        for item in layout.lines().flat_map(|line| line.items()) {
            if let parley::PositionedLayoutItem::GlyphRun(glyphs) = item {
                if glyphs.run().font().data.id() != emoji_font {
                    return None;
                }
                for glyph in glyphs.glyphs() {
                    if glyph.id == 0 {
                        return None;
                    }
                    count += 1;
                }
            }
        }
        // Without a flag ligature, regional indicators are separate letters that
        // still fit one cell (Windows 10's Segoe UI Emoji has no flags). A flag
        // is one glyph.
        let flag = text
            .chars()
            .any(|c| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c));
        (count > 0 && layout.len() == 1 && (!flag || count == 1)).then_some(layout.width())
    };
    let cell_width = width("😀").filter(|w| *w > 0.)?;
    Some(
        values
            .into_iter()
            // Joined glyphs may overlap in one cell; requiring one glyph would
            // incorrectly discard some supported skin-tone sequences.
            .filter(|text| width(text).is_some_and(|w| w > 0. && w <= cell_width * 1.5))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn retains_complete_sequences_and_rejects_missing_or_split_glyphs() {
        let supported = ["😀", "👩🏽‍💻", "🫱🏻‍🫲🏼", "🇷🇴", "1️⃣", "👨‍👩‍👧‍👦"];
        let rejected = ["", "\u{10ffff}", "😀😀", "😀\n😀", "Latin"];
        let choices =
            super::supported_emojis(supported.into_iter().chain(rejected), super::FAMILY).unwrap();
        for emoji in supported {
            assert!(choices.contains(emoji), "Missing installed emoji: {emoji}");
            assert!(
                super::supports_emoji(emoji),
                "Missing cached emoji: {emoji}"
            );
        }
        for text in rejected {
            assert!(!choices.contains(text), "Invalid picker choice: {text:?}");
        }
    }

    #[test]
    fn missing_font_is_distinct_from_an_unsupported_sequence() {
        assert!(super::supported_emojis(["😀"], "Heya nonexistent test font").is_none());
        let unsupported = super::supported_emojis(["\u{10ffff}"], super::FAMILY).unwrap();
        assert!(unsupported.is_empty());
    }

    /// The bundled font must lead the generic emoji family once, even when
    /// registered again, so message text reaches it before Segoe UI Emoji.
    #[cfg(windows)]
    #[test]
    fn bundled_font_leads_the_windows_emoji_family() {
        use super::{fontique, parley};
        let mut fonts = parley::FontContext::new();
        let system: Vec<_> = fonts
            .collection
            .generic_families(fontique::GenericFamily::Emoji)
            .collect();
        super::register_bundled_font(&mut fonts.collection);
        super::register_bundled_font(&mut fonts.collection);
        let families: Vec<_> = fonts
            .collection
            .generic_families(fontique::GenericFamily::Emoji)
            .collect();
        let noto = fonts.collection.family_id(super::FAMILY).unwrap();
        assert_eq!(families[0], noto);
        assert_eq!(families.iter().filter(|&&f| f == noto).count(), 1);
        assert!(system.iter().all(|family| families.contains(family)));
        let mut query = fonts.collection.query(&mut fonts.source_cache);
        query.set_families([fontique::QueryFamily::Generic(
            fontique::GenericFamily::Emoji,
        )]);
        let mut first = None;
        query.matches_with(|font| {
            first = Some(font.blob.id());
            fontique::QueryStatus::Stop
        });
        assert_eq!(first, Some(super::bundled_font().id()));
    }

    /// Windows draws emoji that Inter text falls back to 1.15 times larger, centered
    /// on the box they would fill at text size. Lines keep the text's height
    /// and baseline grid; an explicitly requested emoji family keeps its size.
    #[cfg(windows)]
    #[test]
    fn inline_emoji_draw_larger_on_the_text_line_grid() {
        use super::{fontique, parley};
        use parley::style::{FontFamily, FontFamilyName, LineHeight};
        use std::borrow::Cow;
        let scale = parley::INLINE_EMOJI_SCALE;
        assert_eq!(scale, 1.15);
        let mut fonts = parley::FontContext::new();
        super::register_bundled_font(&mut fonts.collection);
        super::register_inter(&mut fonts.collection);
        let noto = super::bundled_font().id();
        let mut context = parley::LayoutContext::<()>::new();
        // Slint's stack for a named family, and its fixed line-height ratio.
        let text_families = [
            FontFamilyName::named("Inter"),
            FontFamilyName::Generic(fontique::GenericFamily::SystemUi),
            FontFamilyName::Generic(fontique::GenericFamily::SansSerif),
        ];
        let emoji_family = [FontFamilyName::named(super::FAMILY)];
        let mut shape = |text: &str, families: &[FontFamilyName], size: f32, ratio, width| {
            let mut builder = context.ranged_builder(&mut fonts, text, 1., false);
            builder.push_default(parley::StyleProperty::FontSize(size));
            builder.push_default(FontFamily::List(Cow::Owned(families.to_vec())));
            if let Some(ratio) = ratio {
                builder.push_default(LineHeight::FontSizeRelative(ratio));
            }
            let mut layout = builder.build(text);
            layout.break_all_lines(width);
            layout
        };
        let mut inline_runs = 0;
        for size in [15., 36.] {
            let reference = shape("First line", &text_families, size, None, None);
            let grid = *reference.lines().next().unwrap().metrics();
            let ratio = Some(grid.line_height / size);
            let explicit = shape("😀", &emoji_family, size, ratio, None);
            let explicit = explicit.lines().next().unwrap().items().next().unwrap();
            let parley::PositionedLayoutItem::GlyphRun(explicit) = explicit else {
                panic!("explicit emoji must shape");
            };
            assert_eq!(explicit.run().font_size(), size);
            let emoji_advance = explicit.advance();
            let wrap = Some(grid.advance + size * 0.4);
            for (text, width) in [
                ("Hi 😀 there", None),
                ("First line\n😀\nFollowing 😀 line", None),
                ("😀\n😀", None),
                ("First line 😀 followed by text", wrap),
            ] {
                let layout = shape(text, &text_families, size, ratio, width);
                for (index, line) in layout.lines().enumerate() {
                    let metrics = line.metrics();
                    let expected = grid.baseline + index as f32 * grid.line_height;
                    // A line of only emoji (and trailing spaces) takes Noto's
                    // ascent, 0.04 em below Inter's, as unscaled and on Linux.
                    let emoji_only = metrics.ascent < grid.ascent - 0.01;
                    let tolerance = if emoji_only { 0.03 * size } else { 0.06 };
                    assert!(
                        (metrics.line_height - grid.line_height).abs() < 0.01
                            && (metrics.baseline - expected).abs() < tolerance,
                        "line {index} of {text:?} at {size}: {metrics:?} vs {grid:?}"
                    );
                    for item in line.items() {
                        let parley::PositionedLayoutItem::GlyphRun(glyphs) = item else {
                            continue;
                        };
                        let run = glyphs.run();
                        if run.font().data.id() != noto {
                            assert_eq!(run.font_size(), size, "{text:?}");
                            continue;
                        }
                        inline_runs += 1;
                        assert!((run.font_size() - size * scale).abs() < 0.001);
                        assert!((glyphs.advance() - emoji_advance * scale).abs() < 0.01);
                        // Run metrics stay at text size; glyphs move down so
                        // the enlarged box shares their center.
                        let center = (run.metrics().ascent - run.metrics().descent) / 2.;
                        for (raw, positioned) in glyphs.glyphs().zip(glyphs.positioned_glyphs()) {
                            let below = positioned.y - raw.y - glyphs.baseline();
                            assert!(
                                (below - (scale - 1.) * center).abs() < 0.01,
                                "{text:?} at {size}: {below}"
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(inline_runs, 2 * 6);
    }

    /// The theme's "Inter" must reach the bundled variable font at every
    /// weight it uses, through the weight axis rather than faux bold, and
    /// synthesize the italic face it lacks.
    #[cfg(windows)]
    #[test]
    fn bundled_inter_serves_the_theme_family() {
        use super::{fontique, parley};
        let mut fonts = parley::FontContext::new();
        super::register_inter(&mut fonts.collection);
        for (weight, style) in [
            (400.0, fontique::FontStyle::Normal),
            (600.0, fontique::FontStyle::Normal),
            (400.0, fontique::FontStyle::Italic),
        ] {
            let mut query = fonts.collection.query(&mut fonts.source_cache);
            query.set_families([fontique::QueryFamily::Named("Inter")]);
            query.set_attributes(fontique::Attributes::new(
                fontique::FontWidth::NORMAL,
                style,
                fontique::FontWeight::new(weight),
            ));
            let mut found = None;
            query.matches_with(|font| {
                found = Some((font.blob.id(), font.synthesis));
                fontique::QueryStatus::Stop
            });
            let (blob, synthesis) = found.expect("Inter must resolve");
            assert_eq!(blob, super::bundled_inter().id());
            assert!(!synthesis.embolden());
            let axis = synthesis
                .variation_settings()
                .iter()
                .find(|(tag, _)| *tag == *b"wght")
                .map(|(_, value)| *value);
            assert!(axis.unwrap_or(400.0) == weight, "weight {weight}: {axis:?}");
            assert_eq!(
                synthesis.skew().is_some(),
                style == fontique::FontStyle::Italic
            );
        }
    }
}
