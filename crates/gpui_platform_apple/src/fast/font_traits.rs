// Modified by Longbridge for gpui-fast.
//! Fonts whose traits CoreText can't read.
//!
//! font-kit reads a font's weight, width, slant and symbolic traits as
//! numbers and panics when one isn't. Upstream skips such a font when it
//! loads a family. On some Macs that is every font of the families on disk
//! (Menlo, Helvetica, Arial, each face of each) while the system UI font
//! reads fine, so a family of them loaded as no fonts, and text asking for
//! one had nothing to draw with.
//!
//! Such a font is now kept (upstream still logs it), its traits taken as
//! regular wherever they're read: it draws as itself, and the family's faces
//! can't be told apart by weight or style.

use core_foundation::{number::CFNumber, string::CFStringRef};
use core_text::font_descriptor::{
    kCTFontSlantTrait, kCTFontSymbolicTrait, kCTFontWeightTrait, kCTFontWidthTrait,
};
use font_kit::{font::Font, properties::{Properties, Weight}};

/// Whether CoreText gives each of `font`'s traits as a number.
pub(crate) fn readable(font: &Font) -> bool {
    let traits = font.native_font().all_traits();
    let keys: [CFStringRef; 4] = unsafe {
        [
            kCTFontSymbolicTrait,
            kCTFontWidthTrait,
            kCTFontWeightTrait,
            kCTFontSlantTrait,
        ]
    };
    keys.into_iter().all(|key| {
        traits
            .find(key)
            .is_some_and(|value| value.downcast::<CFNumber>().is_some())
    })
}

/// `font`'s properties, or regular ones when its traits can't be read.
pub(crate) fn properties(font: &Font) -> Properties {
    if !readable(font) { return Properties::default(); }
    let mut properties = font.properties();
    let traits = font.native_font().all_traits();
    let weight = traits.find(unsafe { kCTFontWeightTrait })
        .and_then(|value| value.downcast::<CFNumber>())
        .and_then(|number| number.to_f64()).filter(|weight| weight.is_finite()).unwrap_or(0.);
    properties.weight = Weight(css_weight(weight));
    properties
}

fn css_weight(weight: f64) -> f32 {
    // The NSFontWeight constants from UltraLight to Black. CoreText may have
    // widened an f32 by the time we see it, particularly for Medium.
    const WEIGHTS: [f64; 9] = [-0.8, -0.6, -0.4, 0., 0.23, 0.3, 0.4, 0.56, 0.62];
    match WEIGHTS.iter().position(|&value| weight <= value + 1e-6) {
        Some(0) => 100.,
        Some(index) => {
            let before = WEIGHTS[index - 1];
            let part = ((weight - before) / (WEIGHTS[index] - before)).min(1.);
            (100. * (index as f64 + part)) as f32
        }
        None => 900.,
    }
}

#[cfg(test)]
mod tests {
    use super::css_weight;

    #[test]
    fn appkit_weight_constants_map_to_their_css_hundreds() {
        for (index, weight) in [-0.8f32, -0.6, -0.4, 0., 0.23, 0.3, 0.4, 0.56, 0.62].into_iter().enumerate() {
            let css = css_weight(f64::from(weight));
            assert!((css - 100. * (index + 1) as f32).abs() < 0.001);
        }
        assert_eq!(css_weight(0.115), 450.);
        assert_eq!(css_weight(-1.), 100.);
        assert_eq!(css_weight(1.), 900.);
    }
}
