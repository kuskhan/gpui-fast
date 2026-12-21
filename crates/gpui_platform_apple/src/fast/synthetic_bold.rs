use core_graphics::context::{CGContext, CGLineJoin, CGTextDrawingMode};
use font_kit::font::Font;
use gpui::{FontId, FontWeight};
use gpui_util::collections::FxHashMap;
use pathfinder_geometry::rect::RectF;

const WEIGHT_GAP: f32 = 150.;

fn needs_stroke(requested: FontWeight, matched: FontWeight) -> bool {
    requested.0 - matched.0 >= WEIGHT_GAP
}

/// The stroke is 1/24 em at 9pt, tapering to 1/32 em at 36pt.
fn stroke(size: f32) -> f32 {
    let t = ((size - 9.) / 27.).clamp(0., 1.);
    size * (1. / 24. + t * (1. / 32. - 1. / 24.))
}

struct Variant {
    face: FontId,
    requested: FontWeight,
    stroked: bool,
}

#[derive(Default)]
pub(crate) struct Bold {
    weights: FxHashMap<FontId, FontWeight>,
    ids: FxHashMap<(FontId, FontWeight), FontId>,
    variants: FxHashMap<FontId, Variant>,
}

impl Bold {
    fn face_weight(&mut self, fonts: &[Font], id: FontId) -> FontWeight {
        *self.weights.entry(id).or_insert_with(|| {
            FontWeight(crate::fast::font_traits::properties(&fonts[id.0]).weight.0)
        })
    }

    /// The face may already be an italic variant and must keep its shear.
    pub(crate) fn face(&self, id: FontId) -> FontId {
        self.variants.get(&id).map_or(id, |variant| variant.face)
    }

    pub(crate) fn requested_weight(&mut self, fonts: &[Font], id: FontId) -> FontWeight {
        if let Some(variant) = self.variants.get(&id) { return variant.requested; }
        self.face_weight(fonts, id)
    }

    /// Keep a mismatched request in the input ID so Core Text fallback can use
    /// its original weight, even when the initially matched face needs no stroke.
    pub(crate) fn select_request(&mut self, fonts: &mut Vec<Font>, face: FontId, requested: FontWeight, matched: FontWeight, colour: bool) -> FontId {
        self.weights.insert(face, matched);
        if requested == matched { return face; }
        self.variant(fonts, face, requested, !colour && needs_stroke(requested, matched))
    }

    /// A shaped ID only needs a separate mask if the actual face needs a stroke.
    pub(crate) fn select_glyphs(&mut self, fonts: &mut Vec<Font>, face: FontId, requested: FontWeight, colour: bool) -> FontId {
        if colour || !needs_stroke(requested, self.face_weight(fonts, face)) { return face; }
        self.variant(fonts, face, requested, true)
    }

    fn variant(&mut self, fonts: &mut Vec<Font>, face: FontId, requested: FontWeight, stroked: bool) -> FontId {
        *self.ids.entry((face, requested)).or_insert_with(|| {
            let id = FontId(fonts.len());
            fonts.push(fonts[face.0].clone());
            self.variants.insert(id, Variant { face, requested, stroked });
            id
        })
    }

    fn is_stroked(&self, id: FontId) -> bool {
        self.variants.get(&id).is_some_and(|variant| variant.stroked)
    }

    pub(crate) fn bounds(&self, id: FontId, size: f32, rect: RectF) -> RectF {
        if self.is_stroked(id) { rect.dilate(stroke(size) / 2.) } else { rect }
    }

    pub(crate) fn set_drawing_mode(&self, id: FontId, size: f32, cx: &CGContext) {
        if !self.is_stroked(id) { return; }
        cx.set_text_drawing_mode(CGTextDrawingMode::CGTextFillStroke);
        cx.set_rgb_stroke_color(0., 0., 0., 1.);
        cx.set_line_width(stroke(size).into());
        cx.set_line_join(CGLineJoin::CGLineJoinRound);
    }
}

#[cfg(test)]
mod tests {
    use super::{needs_stroke, stroke};
    use gpui::FontWeight;

    #[test]
    fn synthetic_bold_starts_at_a_150_weight_gap() {
        assert!(!needs_stroke(FontWeight::BOLD, FontWeight(550.1)));
        assert!(needs_stroke(FontWeight::BOLD, FontWeight(550.)));
        assert!(needs_stroke(FontWeight::BOLD, FontWeight::MEDIUM));
        assert!(!needs_stroke(FontWeight::BOLD, FontWeight::SEMIBOLD));
        assert!(!needs_stroke(FontWeight::BOLD, FontWeight::BOLD));
        assert_eq!(stroke(9.), 9. / 24.);
        assert_eq!(stroke(36.), 36. / 32.);
    }
}
