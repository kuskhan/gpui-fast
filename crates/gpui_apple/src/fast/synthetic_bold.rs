use core_graphics::context::{CGContext, CGLineJoin, CGTextDrawingMode};
use font_kit::font::Font;
use crate::fast::synthetic_italic::{self, Italics};
use gpui::{FontId, FontWeight, RenderGlyphParams};
use smallvec::SmallVec;
use std::ops::Range;
use gpui_util::collections::FxHashMap;

pub(crate) type Ranges = SmallVec<[(Range<isize>, FontWeight); 4]>;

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
    pub(crate) fn request(
        &mut self, fonts: &mut Vec<Font>, italics: &mut Italics, colours: &mut Vec<bool>,
        base: FontId, request: &gpui::Font, matched: f32, colour: bool,
    ) -> FontId {
        let italic = !colour && synthetic_italic::requested(request.style);
        let face = italics.select(fonts, base, italic);
        let id = self.select_request(fonts, face, request.weight, FontWeight(matched), colour);
        // Both synthetic styles append font IDs. Keep the parallel flags aligned
        // before Core Text discovers the next real face.
        colours.resize(fonts.len(), false);
        id
    }

    pub(crate) fn record(&mut self, ranges: &mut Ranges, fonts: &[Font], id: FontId, range: Range<isize>) {
        if !range.is_empty() {
            ranges.push((range, self.requested_weight(fonts, id)));
        }
    }

    pub(crate) fn shaped(
        &mut self, fonts: &mut Vec<Font>, colours: &mut Vec<bool>, face: FontId,
        ranges: &Ranges, index: Option<&isize>, colour: bool,
    ) -> FontId {
        let weight = index.and_then(|i| ranges.iter().find(|(range, _)| range.contains(i)));
        let id = match weight {
            Some((_, weight)) => self.select_glyphs(fonts, face, *weight, colour),
            None => face,
        };
        colours.resize(fonts.len(), false);
        id
    }

    pub(crate) fn italic(&self, italics: &Italics, id: FontId) -> bool {
        italics.contains(self.face(id))
    }

    pub(crate) fn margin(&self, params: &RenderGlyphParams) -> gpui::DevicePixels {
        gpui::DevicePixels(1 + self.raster_margin(params.font_id, params.font_size.into(), params.scale_factor))
    }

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

    pub(crate) fn raster_margin(&self, id: FontId, size: f32, scale: f32) -> i32 {
        if self.is_stroked(id) { (stroke(size) * scale / 2.).ceil() as i32 } else { 0 }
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
    #[cfg(target_os = "macos")]
    use crate::AppleTextSystem;
    #[cfg(target_os = "macos")]
    use gpui::{FontFallbacks, FontRun, PlatformTextSystem, font, px};

    #[cfg(target_os = "macos")]
    #[test]
    fn synthetic_bold_grows_stock_cjk_faces_and_fallbacks_without_changing_advances() {
        use gpui::{FontStyle, FontWeight, RenderGlyphParams, point};

        const CJK: &str = "Arial Unicode MS";
        let system = AppleTextSystem::new();
        let shape = |name, weight, style, fallback, text: &str| {
            let mut request = font(name);
            request.weight = weight;
            request.style = style;
            request.fallbacks = fallback;
            let font_id = system.font_id(&request).unwrap();
            system.layout_line(text, px(36.), &[FontRun { font_id, len: text.len() }])
        };
        let raster = |line: &gpui::LineLayout| {
            let run = &line.runs[0];
            let params = RenderGlyphParams {
                font_id: run.font_id, glyph_id: run.glyphs[0].id, font_size: line.font_size,
                subpixel_variant: point(0, 0), scale_factor: 2., is_emoji: run.glyphs[0].is_emoji,
                subpixel_rendering: false, dilation: 0,
            };
            let bounds = system.glyph_raster_bounds(&params).unwrap();
            let (_, pixels) = system.rasterize_glyph(&params, bounds).unwrap();
            (bounds, pixels.into_iter().map(u64::from).sum::<u64>())
        };
        for (family, fallback) in [
            (CJK, None),
            ("Helvetica", Some(FontFallbacks::from_fonts(vec![CJK.into()]))),
        ] {
            for style in [FontStyle::Normal, FontStyle::Italic] {
                for text in ["한", "あ"] {
                    let plain = shape(family, FontWeight::NORMAL, style, fallback.clone(), text);
                    let bold = shape(family, FontWeight::BOLD, style, fallback.clone(), text);
                    let (plain_run, bold_run) = (&plain.runs[0], &bold.runs[0]);
                    assert_eq!(plain.width, bold.width, "{family} {style:?} {text}");
                    assert_eq!(plain_run.glyphs[0].id, bold_run.glyphs[0].id);
                    assert_ne!(plain_run.font_id, bold_run.font_id);
                    let (plain_bounds, plain_ink) = raster(&plain);
                    let (bold_bounds, bold_ink) = raster(&bold);
                    assert!(bold_bounds.size.width > plain_bounds.size.width);
                    assert!(bold_bounds.size.height > plain_bounds.size.height);
                    assert!(bold_ink > plain_ink && plain_ink > 0);
                }
            }
        }
        let emoji = shape(CJK, FontWeight::BOLD, FontStyle::Italic, None, "😀");
        let run = &emoji.runs[0];
        assert!(run.glyphs[0].is_emoji);
        let plain = shape(CJK, FontWeight::NORMAL, FontStyle::Normal, None, "😀");
        assert_eq!(plain.runs[0].font_id, run.font_id);
    }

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
