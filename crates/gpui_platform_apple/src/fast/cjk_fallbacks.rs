//! Keep the actual fallback faces from CoreText for standalone CJK text.

use core_foundation::{attributed_string::CFMutableAttributedString, base::{CFRange, TCFType}};
use core_text::{font::{CTFont, CTFontNameSpecifier}, string_attributes::kCTFontAttributeName};
use gpui::{FontId, Pixels};
use gpui_util::collections::FxHashMap;
use std::ops::Range;

// Animated sizes and the range of CJK code points must not keep fonts alive indefinitely.
const MAX_FALLBACK_FACES: usize = 4096;
type FaceKey = (FontId, u32, char);

#[derive(Default)]
pub(crate) struct CjkFallbacks(FxHashMap<FaceKey, CTFont>);

pub(crate) struct Run {
    pub(crate) range: Range<isize>,
    font_id: FontId,
    size: u32,
    requested: CTFont,
}

impl Run {
    pub(crate) fn new(range: Range<isize>, font_id: FontId, size: Pixels, requested: CTFont) -> Self {
        Self { range, font_id, size: f32::from(size).to_bits(), requested }
    }

    fn key(&self, character: char) -> FaceKey {
        (self.font_id, self.size, character)
    }

    pub(crate) fn fell_back_to(&self, actual: &CTFont) -> bool {
        self.requested.as_concrete_TypeRef() != actual.as_concrete_TypeRef()
            && self.requested.get_string_by_name_key(CTFontNameSpecifier::PostScript)
                != actual.get_string_by_name_key(CTFontNameSpecifier::PostScript)
    }
}

impl CjkFallbacks {
    /// Context with combining marks, emoji, variation selectors or another script
    /// stays with CoreText. UTF-16 ranges in its answer still use logical order.
    pub(crate) fn eligible(text: &str) -> bool {
        !text.is_ascii() && text.chars().all(|character| character.is_ascii() || standalone(character))
    }

    pub(crate) fn apply(&self, text: &str, run: &Run, string: &mut CFMutableAttributedString) {
        if self.0.is_empty() { return; }
        let mut at = run.range.start;
        let mut pending: Option<(Range<isize>, &CTFont)> = None;
        let set = |string: &mut CFMutableAttributedString, range: Range<isize>, font: &CTFont| {
            // The caller verifies the attributed string accepted the complete run.
            unsafe { string.set_attribute(CFRange::init(range.start, range.end - range.start), kCTFontAttributeName, font) };
        };
        for character in text.chars() {
            let next = at + character.len_utf16() as isize;
            let cached = standalone(character).then(|| self.0.get(&run.key(character))).flatten();
            match (&mut pending, cached) {
                (Some((range, before)), Some(face)) if before.as_concrete_TypeRef() == face.as_concrete_TypeRef() => {
                    range.end = next;
                }
                (_, cached) => {
                    if let Some((range, face)) = pending.take() { set(string, range, face); }
                    pending = cached.map(|face| (at..next, face));
                }
            }
            at = next;
        }
        if let Some((range, face)) = pending { set(string, range, face); }
    }

    pub(crate) fn remember(&mut self, run: &Run, character: char, actual: &CTFont) {
        if !standalone(character) { return; }
        let key = run.key(character);
        if self.0.len() >= MAX_FALLBACK_FACES && !self.0.contains_key(&key) { self.clear(); }
        self.0.entry(key).or_insert_with(|| actual.clone());
    }

    pub(crate) fn clear(&mut self) { self.0.clear(); }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.0.len() }
}

fn standalone(character: char) -> bool {
    matches!(character,
        '\u{3000}'..='\u{3029}' | '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}' | '\u{30fc}' |
        '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' |
        '\u{f900}'..='\u{faff}' | '\u{ff01}'..='\u{ff60}' | '\u{ff66}'..='\u{ff9d}')
}
