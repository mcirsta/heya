//! Picker coverage through the same font and shaper used by Slint on Linux and
//! Windows. macOS asks CoreText instead (see macos.rs).
use i_slint_core::textlayout::sharedparley::{fontique, parley};
use std::{collections::HashSet, sync::OnceLock};

/// The emoji face Heya's theme renders with on this platform.
const FAMILY: &str = if cfg!(windows) {
    "Segoe UI Emoji"
} else {
    "Noto Color Emoji"
};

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
        // still fit one cell (Segoe UI Emoji has no flags). A flag is one glyph.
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
        // Windows 10's Segoe UI Emoji has neither flags nor Emoji 14 sequences.
        #[cfg(windows)]
        let supported = ["😀", "👩🏽‍💻", "1️⃣", "👨‍👩‍👧‍👦"];
        #[cfg(not(windows))]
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

    /// Segoe UI Emoji draws regional indicators as separate letters. A flag
    /// would appear as two boxed letters, so the picker must not offer it.
    #[cfg(windows)]
    #[test]
    fn windows_flags_split_into_letters_are_not_offered() {
        let choices = super::supported_emojis(["🇷🇴", "🏁"], super::FAMILY).unwrap();
        assert!(!choices.contains("🇷🇴"));
        assert!(choices.contains("🏁"));
    }
}
