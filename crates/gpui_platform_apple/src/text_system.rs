use anyhow::anyhow;
use core_foundation::{
    array::{CFArray, CFArrayRef},
    attributed_string::CFMutableAttributedString,
    base::{CFRange, CFType, TCFType},
    data::CFData,
    number::CFNumber,
    string::CFString,
};
use core_foundation_sys::{
    base::{CFIndex, kCFAllocatorDefault},
    string::CFStringCreateWithCharacters,
};
use core_graphics::{
    base::{CGFloat, CGGlyph, kCGImageAlphaPremultipliedLast},
    color_space::CGColorSpace,
    context::{CGContext, CGTextDrawingMode},
    geometry::CGPoint,
};
use core_text::{
    font::{CTFont, CTFontNameSpecifier},
    font_collection::CTFontCollectionRef,
    font_descriptor::{
        CTFontDescriptor, kCTFontDefaultOrientation, kCTFontSlantTrait, kCTFontSymbolicTrait, kCTFontWeightTrait,
        kCTFontWidthTrait,
    },
    line::CTLine,
    string_attributes::{kCTFontAttributeName, kCTParagraphStyleAttributeName},
};
use font_kit::{
    font::Font as FontKitFont,
    handle::Handle,
    metrics::Metrics,
    properties::{Style as FontkitStyle, Weight as FontkitWeight},
    source::SystemSource,
    sources::mem::MemSource,
};
use gpui::{
    Bounds, ColorBitmapSupport, ColorGlyphSupport, ColrSupport, DevicePixels, FallbackFontClass,
    Font, FontFaceInfo, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun, FontStyle,
    FontWeight, GlyphId, LineLayout, MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem,
    RenderGlyphParams, Result, SUBPIXEL_VARIANTS_X, ShapedGlyph, ShapedGlyphs, ShapedRun,
    SharedString, Size, TextRenderingMode, point, px, size, swap_rgba_pa_to_bgra,
};
use gpui_util::collections::{FxHashMap, FxHashSet};
use objc2_core_text::{CTParagraphStyle, CTParagraphStyleSetting, CTParagraphStyleSpecifier};
use parking_lot::{RwLock, RwLockUpgradableReadGuard};
use pathfinder_geometry::{
    rect::{RectF, RectI},
    vector::Vector2F,
};
use smallvec::SmallVec;
use std::{borrow::Cow, char, convert::TryFrom, ptr::NonNull, sync::Arc};

#[cfg(target_os = "macos")]
use {
    gpui::{Hsla, Rgba},
    std::sync::OnceLock,
};

use crate::open_type::{AddedFace, apply_features_and_fallbacks};

#[allow(non_upper_case_globals)]
const kCGImageAlphaOnly: u32 = 7;

/// Loads each font in `bytes` as its own handle: the named instances of a
/// variable font (Regular, Bold, ...), the fonts of a collection, or the one
/// font of any other font file. Each handle comes with the face's descriptor,
/// which Core Text needs to fall back to the face.
///
/// Loading the data as a single font would offer only a variable font's
/// default instance and a collection's first font.
///
/// Faces without a family or PostScript name are skipped: font-kit's
/// `MemSource` reads both through Core Text accessors that panic when a name
/// is missing.
fn fonts_in_data(bytes: Cow<'static, [u8]>) -> Result<Vec<(Handle, AddedFace)>> {
    unsafe extern "C" {
        fn CTFontManagerCreateFontDescriptorsFromData(
            data: core_foundation::data::CFDataRef,
        ) -> CFArrayRef;
    }
    let data = CFData::from_arc(Arc::new(bytes));
    // SAFETY: `data` is a valid CFData. The function follows the Create Rule,
    // so the returned array is owned here and wrapped exactly once.
    let descriptors = unsafe {
        let array_ref = CTFontManagerCreateFontDescriptorsFromData(data.as_concrete_TypeRef());
        if array_ref.is_null() {
            return Err(anyhow!("Could not load font data."));
        }
        CFArray::<CTFontDescriptor>::wrap_under_create_rule(array_ref)
    };
    if descriptors.is_empty() {
        return Err(anyhow!("Font data contains no fonts."));
    }
    Ok(descriptors
        .iter()
        .filter_map(|descriptor| {
            let native_font = core_text::font::new_from_descriptor(&descriptor, 16.0);
            let Some(family) = native_font.get_string_by_name_key(CTFontNameSpecifier::Family)
            else {
                log::warn!("skipping an added font without a family name");
                return None;
            };
            if native_font
                .get_string_by_name_key(CTFontNameSpecifier::PostScript)
                .is_none()
            {
                log::warn!("skipping an added font in family {family:?} without a PostScript name");
                return None;
            }
            let added_face =
                AddedFace::new(CTFontDescriptor::clone(&descriptor), family, &native_font);
            // SAFETY: `native_font` is a valid Core Text font that keeps its own
            // reference to the font data.
            let font =
                unsafe { font_kit::loaders::core_text::Font::from_native_font(&native_font) };
            Some((Handle::from_native(&font), added_face))
        })
        .collect())
}

/// Apple text system using CoreText for font shaping.
pub struct AppleTextSystem(RwLock<AppleTextSystemState>);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct FontKey {
    font_family: SharedString,
    font_features: FontFeatures,
    pub(crate) font_fallbacks: Option<FontFallbacks>,
}

struct TabParagraphStyle(CFType);

// This contains only immutable CTParagraphStyle objects, which Core Text permits
// sharing across threads.
unsafe impl Send for TabParagraphStyle {}
unsafe impl Sync for TabParagraphStyle {}

struct AppleTextSystemState {
    memory_source: MemSource,
    added_faces: Vec<AddedFace>,
    system_source: SystemSource,
    fonts: Vec<FontKitFont>,
    font_selections: FxHashMap<Font, FontId>,
    font_ids_by_postscript_name: FxHashMap<String, FontId>,
    font_ids_by_font_key: FxHashMap<FontKey, SmallVec<[FontId; 4]>>,
    face_info: Vec<FontFaceInfo>,
    tab_paragraph_styles: FxHashMap<(FontId, Pixels), TabParagraphStyle>,
    /// CoreText rebuilds its glyph advance cache for every new `CTFont`, so `layout_line`
    /// keeps the fonts it sets instead of making a fresh one for each run of each line.
    sized_fonts: FxHashMap<(FontId, u32), CTFont>,
    cjk_fallbacks: crate::fast::cjk_fallbacks::CjkFallbacks,
    italics: crate::fast::synthetic_italic::Italics,
    bold: crate::fast::synthetic_bold::Bold,
    fast_sized_fonts: crate::fast::text_system::SizedFonts,
    missing_glyph_sink: Option<Arc<dyn MissingGlyphSink>>,
}

/// Font sizes can animate, so the cache is cleared rather than left to grow.
const MAX_SIZED_FONTS: usize = 256;

impl AppleTextSystem {
    /// Create a new AppleTextSystem.
    pub fn new() -> Self {
        Self(RwLock::new(AppleTextSystemState {
            memory_source: MemSource::empty(),
            added_faces: Vec::new(),
            system_source: SystemSource::new(),
            fonts: Vec::new(),
            font_selections: FxHashMap::default(),
            font_ids_by_postscript_name: FxHashMap::default(),
            font_ids_by_font_key: FxHashMap::default(),
            face_info: Vec::new(),
            tab_paragraph_styles: FxHashMap::default(),
            sized_fonts: FxHashMap::default(),
            cjk_fallbacks: crate::fast::cjk_fallbacks::CjkFallbacks::default(),
            italics: crate::fast::synthetic_italic::Italics::default(),
            bold: crate::fast::synthetic_bold::Bold::default(),
            fast_sized_fonts: crate::fast::text_system::SizedFonts::default(),
            missing_glyph_sink: None,
        }))
    }
}

impl Default for AppleTextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformTextSystem for AppleTextSystem {
    // Use the same synthetic italic shear as CoreText shaping and glyph rasterisation.
    fn glyph_outline(&self, font_id: FontId, glyph_id: GlyphId) -> Option<Vec<gpui::GlyphOutlineCmd>> {
        use font_kit::{hinting::HintingOptions, outline::OutlineSink};
        use gpui::GlyphOutlineCmd as C;
        use pathfinder_geometry::line_segment::LineSegment2F;
        struct Sink(Vec<C>, f32);
        impl Sink {
            fn p(&self, v: Vector2F) -> [f32; 2] {
                [v.x() + v.y() * self.1, v.y()]
            }
        }
        impl OutlineSink for Sink {
            fn move_to(&mut self, to: Vector2F) {
                let p = self.p(to);
                self.0.push(C::MoveTo(p));
            }
            fn line_to(&mut self, to: Vector2F) {
                let p = self.p(to);
                self.0.push(C::LineTo(p));
            }
            fn quadratic_curve_to(&mut self, ctrl: Vector2F, to: Vector2F) {
                let (a, b) = (self.p(ctrl), self.p(to));
                self.0.push(C::QuadTo(a, b));
            }
            fn cubic_curve_to(&mut self, ctrl: LineSegment2F, to: Vector2F) {
                let (a, b, c) = (self.p(ctrl.from()), self.p(ctrl.to()), self.p(to));
                self.0.push(C::CubicTo(a, b, c));
            }
            fn close(&mut self) {
                self.0.push(C::Close);
            }
        }
        let state = self.0.read();
        let font = state.fonts.get(font_id.0)?;
        let skew = crate::fast::synthetic_italic::skew(state.italics.contains(state.bold.face(font_id)));
        let mut sink = Sink(vec![], skew);
        if glyph_id.0 >= font.glyph_count() { return None; }
        font.outline(glyph_id.0, HintingOptions::None, &mut sink).ok()?;
        (!sink.0.is_empty()).then_some(sink.0)
    }

    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.write().add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let collection = core_text::font_collection::create_for_all_families();
        // NOTE: We intentionally avoid using `collection.get_descriptors()` here because
        // it has a memory leak bug in core-text v21.0.0. The upstream code uses
        // `wrap_under_get_rule` but `CTFontCollectionCreateMatchingFontDescriptors`
        // follows the Create Rule (caller owns the result), so it should use
        // `wrap_under_create_rule`. We call the function directly with correct memory management.
        unsafe extern "C" {
            fn CTFontCollectionCreateMatchingFontDescriptors(
                collection: CTFontCollectionRef,
            ) -> CFArrayRef;
        }
        let descriptors: Option<CFArray<CTFontDescriptor>> = unsafe {
            let array_ref =
                CTFontCollectionCreateMatchingFontDescriptors(collection.as_concrete_TypeRef());
            if array_ref.is_null() {
                None
            } else {
                Some(CFArray::wrap_under_create_rule(array_ref))
            }
        };
        let Some(descriptors) = descriptors else {
            return names;
        };
        for descriptor in descriptors.into_iter() {
            names.extend(lenient_font_attributes::family_name(&descriptor));
        }
        if let Ok(fonts_in_memory) = self.0.read().memory_source.all_families() {
            names.extend(fonts_in_memory);
        }
        names
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let lock = self.0.upgradable_read();
        if let Some(font_id) = lock.font_selections.get(font) {
            Ok(*font_id)
        } else {
            let mut lock = RwLockUpgradableReadGuard::upgrade(lock);
            let font_key = FontKey {
                font_family: font.family.clone(),
                font_features: font.features.clone(),
                font_fallbacks: font.fallbacks.clone(),
            };
            let candidates = if let Some(font_ids) = lock.font_ids_by_font_key.get(&font_key) {
                font_ids.as_slice()
            } else {
                let font_ids =
                    lock.load_family(&font.family, &font.features, font.fallbacks.as_ref())?;
                lock.font_ids_by_font_key.insert(font_key.clone(), font_ids);
                lock.font_ids_by_font_key[&font_key].as_ref()
            };

            let candidate_properties = candidates
                .iter()
                .map(|font_id| crate::fast::font_traits::properties(&lock.fonts[font_id.0]))
                .collect::<SmallVec<[_; 4]>>();

            let ix = font_kit::matching::find_best_match(
                &candidate_properties,
                &font_kit::properties::Properties {
                    style: fontkit_style(font.style),
                    weight: fontkit_weight(font.weight),
                    stretch: Default::default(),
                },
            )?;

            let base = candidates[ix];
            let matched = FontWeight(candidate_properties[ix].weight.0);
            let state = &mut *lock;
            let face = state.fast_select_italic(base, crate::fast::synthetic_italic::requested(font.style));
            let font_id = state.bold.select_request(&mut state.fonts, face, font.weight, matched, false);
            state.record_variant_face(face);
            lock.font_selections.insert(font.clone(), font_id);
            Ok(font_id)
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        font_kit_metrics_to_metrics(self.0.read().fonts[font_id.0].metrics())
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        Ok(bounds_from_rect(
            self.0.read().fonts[font_id.0].typographic_bounds(glyph_id.0)?,
        ))
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.0.read().advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.0.read().raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        glyph_id: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.read().rasterize_glyph(glyph_id, raster_bounds)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.0.write().missing_glyph_sink = sink;
    }

    fn layout_line(&self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        self.0.write().layout_line(text, font_size, font_runs)
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        TextRenderingMode::Grayscale
    }

    #[cfg(target_os = "macos")]
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        // When font smoothing is enabled, CoreGraphics thickens glyph strokes by an amount that
        // depends on the foreground color's luminance. We replicate the logic used by CoreGraphics
        // to select between the different levels of dilation.
        if !font_smoothing_allowed_by_user() {
            return 0;
        }
        let rgba: Rgba = color.into();
        let luminance = 0.2126 * rgba.r + 0.7152 * rgba.g + 0.0722 * rgba.b;
        let level = ((4.0 * luminance) + 0.5).floor() as i32;
        level.clamp(0, 4) as u8
    }
}

#[cfg(target_os = "macos")]
fn font_smoothing_allowed_by_user() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        use core_foundation_sys::preferences::{
            CFPreferencesCopyAppValue, kCFPreferencesCurrentApplication,
        };

        let key = CFString::new("AppleFontSmoothing");
        let value_ref = unsafe {
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), kCFPreferencesCurrentApplication)
        };
        if value_ref.is_null() {
            return true;
        }
        let value = unsafe { CFType::wrap_under_create_rule(value_ref) };
        let Some(number) = value.downcast_into::<CFNumber>() else {
            return true;
        };
        // Only an explicit value of `0` means that font smoothing is disabled.
        number.to_i64() != Some(0)
    })
}

impl AppleTextSystemState {
    fn add_fonts(&mut self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut handles = Vec::new();
        for bytes in fonts {
            for (handle, added_face) in fonts_in_data(bytes)? {
                handles.push(handle);
                self.added_faces.push(added_face);
            }
        }
        self.memory_source.add_fonts(handles.into_iter())?;
        self.cjk_fallbacks.clear();
        self.font_selections.clear();
        self.font_ids_by_font_key.clear();
        Ok(())
    }

    fn load_family(
        &mut self,
        name: &str,
        features: &FontFeatures,
        fallbacks: Option<&FontFallbacks>,
    ) -> Result<SmallVec<[FontId; 4]>> {
        let name = gpui::font_name_with_fallbacks(name, ".AppleSystemUIFont");

        let mut font_ids = SmallVec::new();
        let mut postscript_names_seen = FxHashSet::default();
        let family = self
            .memory_source
            .select_family_by_name(name)
            .or_else(|_| self.system_source.select_family_by_name(name))?;
        for font in family.fonts() {
            let mut font = font.load()?;

            apply_features_and_fallbacks(&mut font, features, fallbacks, &self.added_faces)?;
            let native_font = font.native_font();
            let full_name = native_font.get_string_by_name_key(CTFontNameSpecifier::Full);
            let postscript_name =
                native_font.get_string_by_name_key(CTFontNameSpecifier::PostScript);
            // We've seen a number of panics in production caused by calling font.properties()
            // which unwraps a downcast to CFNumber. This is an attempt to avoid the panic,
            // and to try and identify the incalcitrant font.
            let traits = native_font.all_traits();
            if unsafe {
                !(traits
                    .get(kCTFontSymbolicTrait)
                    .downcast::<CFNumber>()
                    .is_some()
                    && traits
                        .get(kCTFontWidthTrait)
                        .downcast::<CFNumber>()
                        .is_some()
                    && traits
                        .get(kCTFontWeightTrait)
                        .downcast::<CFNumber>()
                        .is_some()
                    && traits
                        .get(kCTFontSlantTrait)
                        .downcast::<CFNumber>()
                        .is_some())
            } {
                log::error!(
                    "Failed to read traits for font {full_name:?} (PostScript name {postscript_name:?})"
                );
            }

            let Some(postscript_name) = postscript_name else {
                log::warn!(
                    "font {full_name:?} in family {name:?} has no PostScript name; skipping"
                );
                continue;
            };
            // Dedup is scoped to this single `load_family` call (issue #55472).
            // The same family can be reloaded later under a different `FontKey`
            // (different features/fallbacks); a global check against
            // `font_ids_by_postscript_name` would skip every already-registered
            // font and leave the second call's `font_ids` empty.
            if !postscript_names_seen.insert(postscript_name.clone()) {
                log::warn!(
                    "skipping duplicate font {full_name:?} with PostScript name \
                     {postscript_name:?} in family {name:?}",
                );
                continue;
            }
            let font_id = FontId(self.fonts.len());
            font_ids.push(font_id);
            self.font_ids_by_postscript_name
                .insert(postscript_name, font_id);
            self.face_info.push(font_face_info(&font));
            self.fonts.push(font);
        }
        Ok(font_ids)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size_from_vector2f(
            self.fonts[font_id.0].advance(glyph_id.0)?,
        ))
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.fonts[font_id.0].glyph_for_char(ch).map(GlyphId)
    }

    /// The ID of a font Core Text shaped a run with, found by its PostScript name. Fonts without
    /// one share an ID, as GPUI has no other name to tell them apart by.
    fn id_for_native_font(
        &mut self,
        requested_font: &CTFont,
        postscript_name: Option<String>,
    ) -> FontId {
        let postscript_name = postscript_name.unwrap_or_default();
        if let Some(font_id) = self.font_ids_by_postscript_name.get(&postscript_name) {
            *font_id
        } else {
            let font_id = FontId(self.fonts.len());
            self.font_ids_by_postscript_name
                .insert(postscript_name, font_id);
            let font =
                font_kit::font::Font::from_core_graphics_font(requested_font.copy_to_CGFont());
            self.face_info.push(font_face_info(&font));
            self.fonts.push(font);
            font_id
        }
    }

    /// `crate::fast::synthetic_italic`: a synthesized italic face is a new font id sharing the
    /// base face's tables, so it gets the base's face info.
    fn fast_select_italic(&mut self, base: FontId, italic: bool) -> FontId {
        let font_id = self.italics.select(&mut self.fonts, base, italic);
        self.record_variant_face(base);
        font_id
    }

    fn record_variant_face(&mut self, base: FontId) {
        if self.face_info.len() < self.fonts.len() {
            let info = self.face_info[base.0].clone();
            self.face_info.push(info);
        }
    }

    fn fallback_font_class(&self, font_id: FontId) -> FallbackFontClass {
        self.face_info[font_id.0].fallback_class()
    }

    fn is_color_glyph(&self, font_id: FontId, glyph_id: GlyphId) -> bool {
        self.face_info
            .get(font_id.0)
            .is_some_and(|face_info| face_info.is_color_glyph(glyph_id))
    }

    fn raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let font = &self.fonts[params.font_id.0];
        let glyph = u16::try_from(params.glyph_id.0)?;
        anyhow::ensure!(u32::from(glyph) < font.glyph_count(), "glyph is outside the font");
        // The system face chooses its optical size at the point size used
        // here. Scaling bounds from the face's default size clips some glyphs.
        let sized = crate::fast::synthetic_italic::sized(
            font, f32::from(params.font_size).into(), self.italics.contains(self.bold.face(params.font_id)),
        );
        let rect = sized.get_bounding_rects_for_glyphs(kCTFontDefaultOrientation, &[glyph]);
        // The bitmap has a top-left origin, while CoreText measures y up.
        let rect = RectF::new(
            Vector2F::new(rect.origin.x as f32, -(rect.origin.y + rect.size.height) as f32),
            Vector2F::new(rect.size.width as f32, rect.size.height as f32),
        );
        let rect = self.bold.bounds(params.font_id, params.font_size.into(), rect);
        let bounds = bounds_from_rect_i((rect * params.scale_factor).round_out().to_i32());

        // Expand the bounds by 1 pixel on each side to give CG room for anti-aliasing.
        Ok(bounds.dilate(DevicePixels(1)))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        } else {
            // Add an extra pixel when the subpixel variant isn't zero to make room for anti-aliasing.
            let mut bitmap_size = glyph_bounds.size;
            if params.subpixel_variant.x > 0 {
                bitmap_size.width += DevicePixels(1);
            }
            if params.subpixel_variant.y > 0 {
                bitmap_size.height += DevicePixels(1);
            }
            let bitmap_size = bitmap_size;

            let mut bytes;
            let cx;
            if params.is_emoji {
                bytes = vec![0; bitmap_size.width.0 as usize * 4 * bitmap_size.height.0 as usize];
                cx = CGContext::create_bitmap_context(
                    Some(bytes.as_mut_ptr() as *mut _),
                    bitmap_size.width.0 as usize,
                    bitmap_size.height.0 as usize,
                    8,
                    bitmap_size.width.0 as usize * 4,
                    &CGColorSpace::create_device_rgb(),
                    kCGImageAlphaPremultipliedLast,
                );
            } else {
                bytes = vec![0; bitmap_size.width.0 as usize * bitmap_size.height.0 as usize];
                cx = CGContext::create_bitmap_context(
                    Some(bytes.as_mut_ptr() as *mut _),
                    bitmap_size.width.0 as usize,
                    bitmap_size.height.0 as usize,
                    8,
                    bitmap_size.width.0 as usize,
                    &CGColorSpace::create_device_gray(),
                    kCGImageAlphaOnly,
                );
            }

            // Move the origin to bottom left and account for scaling, this
            // makes drawing text consistent with the font-kit's raster_bounds.
            cx.translate(
                -glyph_bounds.origin.x.0 as CGFloat,
                (glyph_bounds.origin.y.0 + glyph_bounds.size.height.0) as CGFloat,
            );
            cx.scale(
                params.scale_factor as CGFloat,
                params.scale_factor as CGFloat,
            );

            let subpixel_shift = params
                .subpixel_variant
                .map(|v| v as f32 / SUBPIXEL_VARIANTS_X as f32);
            cx.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
            cx.set_allows_antialiasing(true);
            cx.set_should_antialias(true);
            cx.set_allows_font_subpixel_positioning(true);
            cx.set_should_subpixel_position_fonts(true);
            cx.set_allows_font_subpixel_quantization(false);
            cx.set_should_subpixel_quantize_fonts(false);

            if cfg!(target_os = "macos") && params.dilation > 0 {
                let luminance = params.dilation as f64 * 0.25;
                cx.set_should_smooth_fonts(true);
                cx.set_gray_fill_color(luminance, 1.0);
            } else {
                #[cfg(target_os = "macos")]
                crate::fast::text_system::smooth_undilated(&cx, font_smoothing_allowed_by_user());
                cx.set_gray_fill_color(0.0, 1.0);
            }
            self.bold.set_drawing_mode(params.font_id, params.font_size.into(), &cx);
            crate::fast::synthetic_italic::sized(
                &self.fonts[params.font_id.0],
                f32::from(params.font_size).into(),
                self.italics.contains(self.bold.face(params.font_id)),
            )
            .draw_glyphs(
                &[params.glyph_id.0 as CGGlyph],
                &[CGPoint::new(
                    (subpixel_shift.x / params.scale_factor) as CGFloat,
                    (subpixel_shift.y / params.scale_factor) as CGFloat,
                )],
                cx,
            );

            if params.is_emoji {
                // Convert from RGBA with premultiplied alpha to BGRA with straight alpha.
                for pixel in bytes.chunks_exact_mut(4) {
                    swap_rgba_pa_to_bgra(pixel);
                }
            }

            Ok((bitmap_size, bytes))
        }
    }

    fn sized_font(&mut self, font_id: FontId, size: Pixels) -> CTFont {
        let key = (font_id, f32::from(size).to_bits());
        if let Some(font) = self.sized_fonts.get(&key) {
            return font.clone();
        }
        if self.sized_fonts.len() >= MAX_SIZED_FONTS {
            self.sized_fonts.clear();
        }
        let font = self.fonts[font_id.0]
            .native_font()
            .clone_with_font_size(size.into());
        self.sized_fonts.insert(key, font.clone());
        font
    }

    fn layout_line(&mut self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        // Construct the attributed string, converting UTF8 ranges to UTF16 ranges.
        let mut string = CFMutableAttributedString::new();
        let mut italic_ranges = Vec::new(); // crate::fast::synthetic_italic fallback runs
        let mut weight_ranges = SmallVec::<[(_, FontWeight); 4]>::new();
        let cache_fallbacks = crate::fast::cjk_fallbacks::CjkFallbacks::eligible(text);
        let mut cjk_runs: SmallVec<[crate::fast::cjk_fallbacks::Run; 4]> = SmallVec::new();
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;

        {
            string.replace_str(&utf16_cf_string(text), CFRange::init(0, 0));
            let mut text = text;
            let mut utf16_start = 0;
            // CoreText merges adjacent runs that end up in equal fonts, including runs of
            // different fonts that fall back to the same one, so every other run that draws
            // text is set a hair larger to keep ligatures from forming across them. The first
            // run keeps its exact size: SF tracks by its exact point size, and a nudged size
            // draws wider or narrower than AppKit sets the same text.
            let mut break_ligature = false;
            for run in font_runs {
                let text_run;
                (text_run, text) = text.split_at(run.len);

                let length = text_run.encode_utf16().count() as CFIndex;
                let utf16_end = utf16_start + length;
                let face = self.bold.face(run.font_id);
                let font = &self.fonts[face.0];
                let italic = self.italics.contains(face);
                crate::fast::synthetic_italic::record_range(
                    &mut italic_ranges, utf16_start..utf16_end, font, italic,
                );
                if length > 0 {
                    let weight = self.bold.requested_weight(&self.fonts, run.font_id);
                    weight_ranges.push((utf16_start..utf16_end, weight));
                }
                let cf_range = CFRange::init(utf16_start, length);

                let font_metrics = font.metrics();
                let font_scale = f32::from(font_size) / font_metrics.units_per_em as f32;
                max_ascent = max_ascent.max(font_metrics.ascent * font_scale);
                max_descent = max_descent.max(-font_metrics.descent * font_scale);

                let font_size = if break_ligature {
                    px(f32::from(font_size).next_up())
                } else {
                    font_size
                };
                let sized = if italic {
                    crate::fast::text_system::SizedFonts::get(
                        &mut self.fast_sized_fonts, face, font, font_size, true,
                    )
                } else {
                    self.sized_font(face, font_size)
                };
                unsafe { string.set_attribute(cf_range, kCTFontAttributeName, &sized) };
                if cache_fallbacks && !text_run.is_ascii() {
                    let range = crate::fast::cjk_fallbacks::Run::new(utf16_start..utf16_end, face, font_size, sized);
                    self.cjk_fallbacks.apply(text_run, &range, &mut string);
                    cjk_runs.push(range);
                }
                utf16_start = utf16_end;
                // Files often start with a byte order mark, which draws nothing, so a run of just
                // that mark at the start of the line doesn't take the exact size from the text
                // after it.
                let leading_byte_order_mark = cf_range.location == 0 && text_run == "\u{feff}";
                if length > 0 && !leading_byte_order_mark {
                    break_ligature = !break_ligature;
                }
            }
        }
        if let Some(first_run) = font_runs.first() {
            let face = self.bold.face(first_run.font_id);
            let paragraph_style = self
                .tab_paragraph_styles
                .entry((face, font_size))
                .or_insert_with(|| {
                    let mut space = CFMutableAttributedString::new();
                    space.replace_str(&CFString::new(" "), CFRange::init(0, 0));
                    let font = &self.fonts[face.0];
                    unsafe {
                        space.set_attribute(
                            CFRange::init(0, 1),
                            kCTFontAttributeName,
                            &font.native_font().clone_with_font_size(font_size.into()),
                        );
                    }
                    let space = CTLine::new_with_attributed_string(space.as_concrete_TypeRef());
                    let interval = 4.0 * space.get_typographic_bounds().width;
                    let tab_stops = CFArray::<CFType>::from_CFTypes(&[]);
                    let tab_stops = tab_stops.as_concrete_TypeRef();
                    let settings = [
                        CTParagraphStyleSetting {
                            spec: CTParagraphStyleSpecifier::TabStops,
                            valueSize: std::mem::size_of_val(&tab_stops),
                            value: NonNull::from(&tab_stops).cast(),
                        },
                        CTParagraphStyleSetting {
                            spec: CTParagraphStyleSpecifier::DefaultTabInterval,
                            valueSize: std::mem::size_of_val(&interval),
                            value: NonNull::from(&interval).cast(),
                        },
                    ];
                    let paragraph_style =
                        unsafe { CTParagraphStyle::new(settings.as_ptr(), settings.len()) };
                    TabParagraphStyle(unsafe {
                        CFType::wrap_under_get_rule(
                            (&*paragraph_style as *const CTParagraphStyle).cast(),
                        )
                    })
                });
            unsafe {
                string.set_attribute(
                    CFRange::init(0, string.char_len()),
                    kCTParagraphStyleAttributeName,
                    &paragraph_style.0,
                );
            }
        }
        // Retrieve the glyphs from the shaped line, converting UTF16 offsets to UTF8 offsets.
        let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());
        let glyph_runs = line.glyph_runs();
        let mut runs = <Vec<ShapedRun>>::with_capacity(glyph_runs.len() as usize);
        let mut ix_converter = StringIndexConverter::new(text);
        let mut missing_text_indices = Vec::new();
        for run in glyph_runs.into_iter() {
            let attributes = run.attributes().unwrap();
            let font = unsafe {
                attributes
                    .get(kCTFontAttributeName)
                    .downcast::<CTFont>()
                    .unwrap()
            };
            let indices = run.string_indices();
            let first = indices.first();
            let fallback = first.and_then(|first| {
                cjk_runs.iter().find(|run| run.range.contains(first) && run.fell_back_to(&font))
            });
            let postscript_name = font.get_string_by_name_key(CTFontNameSpecifier::PostScript);
            let is_last_resort = self.missing_glyph_sink.is_some()
                && postscript_name.as_deref() == Some(LAST_RESORT_POSTSCRIPT_NAME);
            let base = self.id_for_native_font(&font, postscript_name);
            let colour = run.glyphs().iter().any(|&glyph| self.is_color_glyph(base, GlyphId(glyph.into())));
            let italic = first.is_some_and(|i| italic_ranges.iter().any(|r| r.contains(i)));
            let face = self.fast_select_italic(base, italic && !colour);
            let weight = first.and_then(|i| weight_ranges.iter().find_map(|(range, weight)| range.contains(i).then_some(*weight)));
            let font_id = match weight {
                Some(weight) => self.bold.select_glyphs(&mut self.fonts, face, weight, colour),
                None => face,
            };
            self.record_variant_face(face);

            let glyphs = match runs.last_mut() {
                Some(run) if run.font_id == font_id => &mut run.glyphs,
                Some(run) if run.glyphs.is_empty() => {
                    run.font_id = font_id;
                    &mut run.glyphs
                }
                _ => {
                    runs.push(ShapedRun {
                        font_id,
                        glyphs: ShapedGlyphs::with_capacity(
                            run.glyph_count().try_into().unwrap_or(0),
                        ),
                    });
                    &mut runs.last_mut().unwrap().glyphs
                }
            };
            for ((&glyph_id, position), &glyph_utf16_ix) in run
                .glyphs()
                .iter()
                .zip(run.positions().iter())
                .zip(indices.iter())
            {
                if glyph_id == INVALID_GLYPH {
                    continue;
                }
                let glyph_utf16_ix = usize::try_from(glyph_utf16_ix).unwrap();
                if ix_converter.utf16_ix > glyph_utf16_ix {
                    // We cannot reuse current index converter, as it can only seek forward. Restart the search.
                    ix_converter = StringIndexConverter::new(text);
                }
                ix_converter.advance_to_utf16_ix(glyph_utf16_ix);
                if is_last_resort || glyph_id == 0 {
                    missing_text_indices.push(ix_converter.utf8_ix);
                }
                if !is_last_resort && glyph_id != 0 && let Some(run) = fallback
                    && run.range.contains(&(glyph_utf16_ix as isize))
                    && let Some(character) = text[ix_converter.utf8_ix..].chars().next()
                {
                    self.cjk_fallbacks.remember(run, character, &font);
                }
                glyphs.push(ShapedGlyph {
                    id: GlyphId(glyph_id as u32),
                    position: point(position.x as f32, position.y as f32).map(px),
                    index: ix_converter.utf8_ix,
                    is_emoji: self.is_color_glyph(font_id, GlyphId(glyph_id.into())),
                });
            }
        }
        if runs.last().is_some_and(|run| run.glyphs.is_empty()) {
            runs.pop();
        }
        if let Some(sink) = &self.missing_glyph_sink {
            let missing_glyphs =
                MissingGlyph::for_text_indices(text, font_runs, missing_text_indices, |font_id| {
                    self.fallback_font_class(font_id)
                });
            if !missing_glyphs.is_empty() {
                sink.report(missing_glyphs);
            }
        }
        let typographic_bounds = line.get_typographic_bounds();
        LineLayout {
            runs,
            font_size,
            width: typographic_bounds.width.into(),
            ascent: max_ascent.into(),
            descent: max_descent.into(),
            len: text.len(),
        }
    }
}

/// The font Core Text falls back to once no other font covers a character. It draws a placeholder
/// for every character, so its glyphs aren't missing by id.
const LAST_RESORT_POSTSCRIPT_NAME: &str = "LastResort";

/// `kCGFontIndexInvalid`: the id Core Text gives a glyph that draws nothing, such as one for a
/// byte order mark at the start of a line. No font has a glyph with this id.
const INVALID_GLYPH: CGGlyph = 0xFFFF;

/// `text` as a `CFString` of its UTF-16 code units. `CFString::new` decodes UTF-8 and drops a
/// leading U+FEFF as a byte order mark, which would shift every UTF-16 index after it.
fn utf16_cf_string(text: &str) -> CFString {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `utf16` holds `utf16.len()` code units and outlives the call, which copies them.
    let string = unsafe {
        CFStringCreateWithCharacters(kCFAllocatorDefault, utf16.as_ptr(), utf16.len() as CFIndex)
    };
    // SAFETY: `CFStringCreateWithCharacters` returns a new string the caller owns.
    unsafe { CFString::wrap_under_create_rule(string) }
}

#[derive(Debug, Clone)]
struct StringIndexConverter<'a> {
    text: &'a str,
    /// Index in UTF-8 bytes
    utf8_ix: usize,
    /// Index in UTF-16 code units
    utf16_ix: usize,
}

impl<'a> StringIndexConverter<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            utf8_ix: 0,
            utf16_ix: 0,
        }
    }

    fn advance_to_utf16_ix(&mut self, utf16_target: usize) {
        for (ix, c) in self.text[self.utf8_ix..].char_indices() {
            if self.utf16_ix >= utf16_target {
                self.utf8_ix += ix;
                return;
            }
            self.utf16_ix += c.len_utf16();
        }
        self.utf8_ix = self.text.len();
    }
}

/// The glyphs Core Text draws in color, which include `COLR` version 1 paint graphs.
const COLOR_GLYPH_SUPPORT: ColorGlyphSupport = ColorGlyphSupport {
    colr: ColrSupport::LayersAndPaintGraphs,
    bitmaps: ColorBitmapSupport::Drawn,
};

/// Core Text tells only whether a font has color glyphs, not which ones, so the tables are read
/// directly.
fn font_face_info(font: &FontKitFont) -> FontFaceInfo {
    let font = font.native_font();
    FontFaceInfo::from_tables(
        |tag| font.get_font_table(u32::from_be_bytes(tag)),
        COLOR_GLYPH_SUPPORT,
    )
}

fn font_kit_metrics_to_metrics(metrics: Metrics) -> FontMetrics {
    FontMetrics {
        units_per_em: metrics.units_per_em,
        ascent: metrics.ascent,
        descent: metrics.descent,
        line_gap: metrics.line_gap,
        underline_position: metrics.underline_position,
        underline_thickness: metrics.underline_thickness,
        cap_height: metrics.cap_height,
        x_height: metrics.x_height,
        bounding_box: bounds_from_rect(metrics.bounding_box),
    }
}

fn bounds_from_rect(rect: RectF) -> Bounds<f32> {
    Bounds {
        origin: point(rect.origin_x(), rect.origin_y()),
        size: size(rect.width(), rect.height()),
    }
}

fn bounds_from_rect_i(rect: RectI) -> Bounds<DevicePixels> {
    Bounds {
        origin: point(DevicePixels(rect.origin_x()), DevicePixels(rect.origin_y())),
        size: size(DevicePixels(rect.width()), DevicePixels(rect.height())),
    }
}

// impl From<Vector2I> for Size<DevicePixels> {
//     fn from(value: Vector2I) -> Self {
//         size(value.x().into(), value.y().into())
//     }
// }

// impl From<RectI> for Bounds<i32> {
//     fn from(rect: RectI) -> Self {
//         Bounds {
//             origin: point(rect.origin_x(), rect.origin_y()),
//             size: size(rect.width(), rect.height()),
//         }
//     }
// }

// impl From<Point<u32>> for Vector2I {
//     fn from(size: Point<u32>) -> Self {
//         Vector2I::new(size.x as i32, size.y as i32)
//     }
// }

fn size_from_vector2f(vec: Vector2F) -> Size<f32> {
    size(vec.x(), vec.y())
}

fn fontkit_weight(value: FontWeight) -> FontkitWeight {
    FontkitWeight(value.0)
}

fn fontkit_style(style: FontStyle) -> FontkitStyle {
    match style {
        FontStyle::Normal => FontkitStyle::Normal,
        FontStyle::Italic => FontkitStyle::Italic,
        FontStyle::Oblique => FontkitStyle::Oblique,
    }
}

// Some fonts may have no attributes despite `core_text` requiring them (and panicking).
// This is the same version as `core_text` has without `expect` calls.
mod lenient_font_attributes {
    use core_foundation::{
        base::{CFRetain, CFType, TCFType},
        string::{CFString, CFStringRef},
    };
    use core_text::font_descriptor::{
        CTFontDescriptor, CTFontDescriptorCopyAttribute, kCTFontFamilyNameAttribute,
    };

    pub(super) fn family_name(descriptor: &CTFontDescriptor) -> Option<String> {
        unsafe { get_string_attribute(descriptor, kCTFontFamilyNameAttribute) }
    }

    fn get_string_attribute(
        descriptor: &CTFontDescriptor,
        attribute: CFStringRef,
    ) -> Option<String> {
        unsafe {
            let value = CTFontDescriptorCopyAttribute(descriptor.as_concrete_TypeRef(), attribute);
            if value.is_null() {
                return None;
            }

            let value = CFType::wrap_under_create_rule(value);
            assert!(value.instance_of::<CFString>());
            let s = wrap_under_get_rule(value.as_CFTypeRef() as CFStringRef);
            Some(s.to_string())
        }
    }

    unsafe fn wrap_under_get_rule(reference: CFStringRef) -> CFString {
        unsafe {
            assert!(!reference.is_null(), "Attempted to create a NULL object.");
            let reference = CFRetain(reference as *const ::std::os::raw::c_void) as CFStringRef;
            TCFType::wrap_under_create_rule(reference)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MAX_SIZED_FONTS;
    use crate::AppleTextSystem;
    use core_foundation::base::TCFType;
    use gpui::{
        FontFallbacks, FontFeatures, FontId, FontRun, GlyphId, PlatformTextSystem, font, px,
    };
    use std::sync::Arc;

    #[cfg(target_os = "macos")]
    #[test]
    fn system_glyphs_fit_the_measured_bitmap_at_display_sizes() {
        use gpui::{DevicePixels, RenderGlyphParams, point};

        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font(".AppleSystemUIFont")).unwrap();
        let border = 3;
        for font_size in [16., 48., 96.] {
            for scale_factor in [1., 2.] {
                for character in ['A', 'f', 'j', 'W'] {
                    let params = RenderGlyphParams {
                        font_id, glyph_id: fonts.glyph_for_char(font_id, character).unwrap(),
                        font_size: px(font_size), subpixel_variant: point(0, 0), scale_factor,
                        is_emoji: false, subpixel_rendering: false, dilation: 0,
                    };
                    let bounds = fonts.glyph_raster_bounds(&params).unwrap();
                    let (size, pixels) = fonts.rasterize_glyph(&params, bounds.dilate(DevicePixels(border))).unwrap();
                    let (width, height, border) = (size.width.0 as usize, size.height.0 as usize, border as usize);
                    assert!(pixels.iter().any(|alpha| *alpha != 0));
                    for (y, row) in pixels.chunks_exact(width).enumerate() {
                        for (x, alpha) in row.iter().enumerate() {
                            if x < border || x >= width - border || y < border || y >= height - border {
                                assert_eq!(*alpha, 0, "{character} at {font_size} pt and scale {scale_factor}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn korean_and_japanese_fallback_faces_keep_their_glyph_identity() {
        let fonts = AppleTextSystem::new();
        for (family, letters) in [("Apple SD Gothic Neo", "한글"), ("Hiragino Sans", "日本語かな")] {
            for explicit in [false, true] {
                let mut request = font("Helvetica");
                if explicit {
                    request.fallbacks = Some(FontFallbacks(Arc::new(vec![family.into()])));
                }
                let primary = fonts.font_id(&request).unwrap();
                let chosen = fonts.font_id(&font(family)).unwrap();
                for character in letters.chars() {
                    assert!(fonts.glyph_for_char(primary, character).is_none());
                    let text = character.to_string();
                    let layout = fonts.layout_line(&text, px(20.), &[FontRun { font_id: primary, len: text.len() }]);
                    let run = &layout.runs[0];
                    let actual = run.glyphs[0].id;
                    assert_ne!(run.font_id, primary);
                    assert_eq!(Some(actual), fonts.glyph_for_char(run.font_id, character));
                    if explicit {
                        assert_eq!(Some(actual), fonts.glyph_for_char(chosen, character), "fallback for {character}");
                    }
                }
            }
        }
    }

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
                    let state = system.0.read();
                    assert_eq!(state.fonts[plain_run.font_id.0].family_name(), CJK);
                    assert_eq!(state.bold.face(bold_run.font_id), plain_run.font_id);
                    assert_eq!(state.italics.contains(plain_run.font_id), style == FontStyle::Italic);
                    drop(state);
                    let (plain_bounds, plain_ink) = raster(&plain);
                    let (bold_bounds, bold_ink) = raster(&bold);
                    assert!(bold_bounds.size.width > plain_bounds.size.width);
                    assert!(bold_bounds.size.height > plain_bounds.size.height);
                    assert!(bold_ink > plain_ink && plain_ink > 0);
                }
            }
        }
        for weight in [FontWeight::SEMIBOLD, FontWeight::BOLD] {
            let real = shape(".AppleSystemUIFont", weight, FontStyle::Normal, None, "S");
            let id = real.runs[0].font_id;
            assert_eq!(system.0.read().bold.face(id), id);
        }
        let emoji = shape(CJK, FontWeight::BOLD, FontStyle::Italic, None, "😀");
        let run = &emoji.runs[0];
        assert!(run.glyphs[0].is_emoji);
        assert_eq!(system.0.read().bold.face(run.font_id), run.font_id);
    }

    #[test]
    fn glyph_outlines_use_font_units_and_the_synthetic_italic_shear() {
        use gpui::GlyphOutlineCmd::{Close, MoveTo};

        let system = AppleTextSystem::new();
        let normal = system.font_id(&font("Helvetica")).unwrap();
        let glyph = system.glyph_for_char(normal, 'S').unwrap();
        let italic = {
            let mut state = system.0.write();
            let super::AppleTextSystemState { italics, fonts, .. } = &mut *state;
            italics.select(fonts, normal, true)
        };
        assert_ne!(normal, italic);

        let upright = system.glyph_outline(normal, glyph).unwrap();
        let tilted = system.glyph_outline(italic, glyph).unwrap();
        let (Some(MoveTo([x, y])), Some(MoveTo([tilted_x, tilted_y]))) = (upright.first(), tilted.first()) else {
            panic!("a contour starts with a move");
        };
        assert!(*y > system.font_metrics(normal).units_per_em as f32 / 10.0);
        assert_eq!(y, tilted_y);
        let skew = crate::fast::synthetic_italic::skew(true);
        assert!((tilted_x - (x + y * skew)).abs() < 0.01);
        assert_eq!(upright.last(), Some(&Close));
        assert!(system.glyph_outline(normal, GlyphId(u32::MAX)).is_none());
    }

    #[test]
    fn color_glyph_support_is_detected_from_tables() {
        let fonts = AppleTextSystem::new();
        fonts
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../../../assets/fonts/lilex/Lilex-Regular.ttf"
                )),
                std::borrow::Cow::Borrowed(include_bytes!(
                    "../../gpui/test_fonts/GpuiTestColor.ttf"
                )),
            ])
            .unwrap();

        let monochrome_id = fonts.font_id(&font("Lilex")).unwrap();
        let color_id = fonts.font_id(&font("GpuiTestColor")).unwrap();
        let state = fonts.0.read();
        assert!(!state.is_color_glyph(monochrome_id, state.glyph_for_char(monochrome_id, 'A').unwrap()));
        assert!(state.is_color_glyph(color_id, state.glyph_for_char(color_id, 'A').unwrap()));
        assert!(!state.is_color_glyph(color_id, state.glyph_for_char(color_id, 'm').unwrap()));
    }

    #[test]
    fn test_reload_family_with_features_and_fallbacks() {
        let fonts = AppleTextSystem::new();
        let mut font = font("Helvetica");
        let original_id = fonts.font_id(&font).unwrap();
        font.features = FontFeatures::disable_ligatures();
        font.fallbacks = Some(FontFallbacks(Arc::new(vec!["Times".into()])));
        let configured_id = fonts.font_id(&font).unwrap();
        assert_ne!(original_id, configured_id);
        assert_eq!(fonts.font_id(&font).unwrap(), configured_id);
        assert!(fonts.glyph_for_char(configured_id, 'm').is_some());
        let layout = fonts.layout_line(
            "office",
            px(16.),
            &[FontRun {
                font_id: configured_id,
                len: 6,
            }],
        );
        assert_eq!(layout.len, 6);
        assert!(!layout.runs.is_empty());
    }

    #[test]
    fn test_layout_line_sets_a_lone_run_at_its_exact_size() {
        use core_foundation::attributed_string::CFMutableAttributedString;
        use core_foundation::base::{CFRange, TCFType};
        use core_foundation::string::CFString;
        use core_text::line::CTLine;
        use core_text::string_attributes::kCTFontAttributeName;

        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font(".SystemUIFont")).unwrap();
        let text = "Hamburgefonstiv 0123 Wafer";
        let bom = "\u{feff}";
        let with_bom = format!("{bom}{text}");
        for size in [11., 17., 22.] {
            let exact = fonts.0.read().fonts[font_id.0]
                .native_font()
                .clone_with_font_size(size as f64);
            let mut string = CFMutableAttributedString::new();
            string.replace_str(&CFString::new(text), CFRange::init(0, 0));
            let range = CFRange::init(0, string.char_len());
            unsafe { string.set_attribute(range, kCTFontAttributeName, &exact) };
            let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());
            let width = line.get_typographic_bounds().width as f32;

            let layout = fonts.layout_line(
                text,
                px(size),
                &[FontRun {
                    font_id,
                    len: text.len(),
                }],
            );
            assert_eq!(f32::from(layout.width), width, "{size} px");

            // A run of only a BOM draws nothing, so it must not count as the previous run.
            let layout = fonts.layout_line(
                &with_bom,
                px(size),
                &[
                    FontRun {
                        font_id,
                        len: bom.len(),
                    },
                    FontRun {
                        font_id,
                        len: text.len(),
                    },
                ],
            );
            assert_eq!(f32::from(layout.width), width, "{size} px after a BOM run");
        }
    }

    #[test]
    fn test_tab_paragraph_styles_are_cached_by_font_and_size() {
        let fonts = AppleTextSystem::new();
        let font_ids = [
            fonts.font_id(&font("Helvetica")).unwrap(),
            fonts.font_id(&font("Times")).unwrap(),
        ];
        let mut entry_count = 0;
        for font_id in font_ids {
            for font_size in [px(12.), px(24.)] {
                fonts.layout_line("abc", font_size, &[FontRun { font_id, len: 3 }]);
                entry_count += 1;
                let style = {
                    let state = fonts.0.read();
                    assert_eq!(state.tab_paragraph_styles.len(), entry_count);
                    state
                        .tab_paragraph_styles
                        .get(&(font_id, font_size))
                        .map(|style| style.0.as_CFTypeRef())
                };
                assert!(style.is_some());
                for text in ["def", "\t", "a\tb"] {
                    fonts.layout_line(
                        text,
                        font_size,
                        &[FontRun {
                            font_id,
                            len: text.len(),
                        }],
                    );
                    let state = fonts.0.read();
                    assert_eq!(state.tab_paragraph_styles.len(), entry_count);
                    assert_eq!(
                        state
                            .tab_paragraph_styles
                            .get(&(font_id, font_size))
                            .map(|style| style.0.as_CFTypeRef()),
                        style
                    );
                }
            }
        }
    }

    #[test]
    fn test_layout_line_tabs_use_four_space_intervals_at_font_size() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        for size in [12., 24.] {
            let space = fonts.layout_line(" ", px(size), &[FontRun { font_id, len: 1 }]);
            let interval = 4. * f32::from(space.width);
            let position_after_tabs = |text: &str| {
                let layout = fonts.layout_line(
                    text,
                    px(size),
                    &[FontRun {
                        font_id,
                        len: text.len(),
                    }],
                );
                let marker_index = text.find('X').unwrap();
                let marker = layout
                    .runs
                    .iter()
                    .flat_map(|run| &run.glyphs)
                    .find(|glyph| glyph.index == marker_index)
                    .unwrap();
                f32::from(marker.position.x)
            };
            assert!((position_after_tabs("\tX") - interval).abs() < 0.01);
            assert!((position_after_tabs("\t\tX") - 2. * interval).abs() < 0.01);
            assert!((position_after_tabs(" \tX") - interval).abs() < 0.01);

            let trailing = fonts.layout_line("\t\t", px(size), &[FontRun { font_id, len: 2 }]);
            assert!((f32::from(trailing.width) - 2. * interval).abs() < 0.01);
        }
    }

    #[test]
    fn test_layout_line_tabs_use_initial_font_across_runs() {
        let fonts = AppleTextSystem::new();
        let first = fonts.font_id(&font("Helvetica")).unwrap();
        let second = fonts.font_id(&font("Times")).unwrap();
        let size = px(18.);
        let first_space = fonts.layout_line(
            " ",
            size,
            &[FontRun {
                font_id: first,
                len: 1,
            }],
        );
        let second_space = fonts.layout_line(
            " ",
            size,
            &[FontRun {
                font_id: second,
                len: 1,
            }],
        );
        assert!((f32::from(first_space.width) - f32::from(second_space.width)).abs() > 0.01);

        let text = " \t\tX";
        let layout = fonts.layout_line(
            text,
            size,
            &[
                FontRun {
                    font_id: first,
                    len: 1,
                },
                FontRun {
                    font_id: second,
                    len: text.len() - 1,
                },
            ],
        );
        let marker = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .find(|glyph| glyph.index == text.find('X').unwrap())
            .unwrap();
        assert!((f32::from(marker.position.x) - 8. * f32::from(first_space.width)).abs() < 0.01);
    }

    #[test]
    fn test_layout_line_breaks_ligatures_between_runs() {
        let fonts = AppleTextSystem::new();
        fonts
            .add_fonts(vec![
                include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf")
                    .as_slice()
                    .into(),
            ])
            .unwrap();
        let glyphs = |text: &str, runs: &[(FontId, usize)]| -> Vec<GlyphId> {
            let runs = runs
                .iter()
                .map(|&(font_id, len)| FontRun { font_id, len })
                .collect::<Vec<_>>();
            fonts
                .layout_line(text, px(16.), &runs)
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
                .collect()
        };

        let lilex = fonts.font_id(&font("Lilex")).unwrap();
        let gt = glyphs(">", &[(lilex, 1)])[0];
        assert_ne!(glyphs(">>>", &[(lilex, 3)]), vec![gt; 3], ">>> as one run");
        assert_eq!(
            glyphs(">>>", &[(lilex, 1), (lilex, 1), (lilex, 1)]),
            vec![gt; 3]
        );
        let mut split = glyphs(">>", &[(lilex, 2)]);
        split.push(gt);
        assert_eq!(glyphs(">>>", &[(lilex, 2), (lilex, 1)]), split);
        let mut split = vec![gt];
        split.extend(glyphs(">>", &[(lilex, 2)]));
        assert_eq!(glyphs(">>>", &[(lilex, 1), (lilex, 2)]), split);

        // Distinct font ids that resolve to the same font.
        let mut with_fallback = font("Lilex");
        with_fallback.fallbacks = Some(FontFallbacks::from_fonts(vec!["Helvetica".into()]));
        let with_fallback = fonts.font_id(&with_fallback).unwrap();
        let mut no_fallbacks = font("Lilex");
        no_fallbacks.fallbacks = Some(FontFallbacks(Arc::new(Vec::new())));
        let no_fallbacks = fonts.font_id(&no_fallbacks).unwrap();
        for other in [with_fallback, no_fallbacks] {
            assert_ne!(lilex, other);
            assert_eq!(
                glyphs(">>>", &[(lilex, 1), (other, 1), (lilex, 1)]),
                vec![gt; 3]
            );
        }

        // Empty runs between two runs of one font.
        let times = fonts.font_id(&font("Times")).unwrap();
        let helvetica = fonts.font_id(&font("Helvetica")).unwrap();
        let system = fonts.font_id(&font(".SystemUIFont")).unwrap();
        let mut split = glyphs("f", &[(times, 1)]);
        split.extend(glyphs("i", &[(times, 1)]));
        assert_ne!(glyphs("fi", &[(times, 2)]), split, "fi as one run");
        assert_eq!(
            glyphs("fi", &[(times, 1), (helvetica, 0), (system, 0), (times, 1)]),
            split
        );

        // Runs of different fonts that both fall back to Geeza Pro for Arabic.
        assert_eq!(glyphs("لا", &[(helvetica, 4)]).len(), 1, "لا as one run");
        assert_eq!(glyphs("لا", &[(helvetica, 2), (times, 2)]).len(), 2);
    }

    #[test]
    fn cached_cjk_fallbacks_preserve_glyphs_faces_and_positions() {
        use gpui::FontStyle;

        let fonts = AppleTextSystem::new();
        for style in [FontStyle::Normal, FontStyle::Italic] {
            let mut request = font("Helvetica");
            request.style = style;
            let font_id = fonts.font_id(&request).unwrap();
            let shape = |text: &str, size| {
                let layout = fonts.layout_line(text, px(size), &[FontRun { font_id, len: text.len() }]);
                let glyphs = layout.runs.iter().flat_map(|run| {
                    run.glyphs.iter().map(|glyph| (run.font_id, glyph.id, glyph.position, glyph.index))
                }).collect::<Vec<_>>();
                (layout.width, glyphs)
            };
            for size in [14., 21.] {
                let line = "한국어 문장과 英語の文章 (2026)";
                fonts.0.write().cjk_fallbacks.clear();
                let cold = shape(line, size);
                assert!(fonts.0.read().cjk_fallbacks.len() > 0, "CoreText supplied a fallback face");
                assert_eq!(shape(line, size), cold);
                let other = "英語の文章 / 한국어 문장과";
                let warm = shape(other, size);
                fonts.0.write().cjk_fallbacks.clear();
                assert_eq!(shape(other, size), warm);
            }
            fonts.0.write().cjk_fallbacks.clear();
            shape("か\u{3099}と葛\u{e0100}", 14.);
            assert_eq!(fonts.0.read().cjk_fallbacks.len(), 0, "leave joined character variants to CoreText");
        }
    }

    #[test]
    #[ignore = "measures CoreText on a local CJK corpus"]
    fn time_cjk_fallback_shaping() {
        use std::time::Instant;

        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        let lines = (0..3000).map(|line| {
            format!("{line} 한국어 문장과 일본어 문장을 읽습니다. 用紙の余白と見出しを調整します。")
        }).collect::<Vec<_>>();
        for keep in [false, true, true, false, false, true] {
            fonts.0.write().cjk_fallbacks.clear();
            let start = Instant::now();
            for text in &lines {
                if !keep { fonts.0.write().cjk_fallbacks.clear(); }
                std::hint::black_box(fonts.layout_line(text, px(16.), &[FontRun { font_id, len: text.len() }]));
            }
            eprintln!("3000 lines, fallback cache={keep}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn test_layout_line_reuses_sized_fonts() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        let runs = [FontRun { font_id, len: 2 }, FontRun { font_id, len: 3 }];
        fonts.layout_line("fi fl", px(16.), &runs);
        let first = fonts.0.read().sized_fonts.clone();
        fonts.layout_line("fi fl", px(16.), &runs);
        let second = fonts.0.read().sized_fonts.clone();

        // The exact size and its `next_up()` neighbour for the second run.
        assert_eq!(first.len(), 2);
        for (key, font) in &first {
            // `CTFont`'s `==` is `CFEqual`, which holds for a rebuilt copy too.
            assert_eq!(
                font.as_concrete_TypeRef(),
                second[key].as_concrete_TypeRef()
            );
        }
    }

    #[test]
    fn test_layout_line_bounds_its_sized_fonts() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        for step in 0..MAX_SIZED_FONTS + 10 {
            let size = px(10. + step as f32 / 64.);
            fonts.layout_line("a", size, &[FontRun { font_id, len: 1 }]);
        }
        assert!(fonts.0.read().sized_fonts.len() <= MAX_SIZED_FONTS);
    }
}
