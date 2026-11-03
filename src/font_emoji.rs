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
}

/// Registers the bundled font in Slint's process-wide collection. Call on the
/// UI thread once the platform is selected.
#[cfg(windows)]
pub fn register_with_slint() {
    register_bundled_font(&mut slint::fontique_011::shared_collection());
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
}
