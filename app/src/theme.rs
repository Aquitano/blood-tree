//! Colours, type and table look. One accent, flat surfaces, thin rules.

use blood_tree_engine::kind::Kind;
use rune::{Anim, Color, Spring, TextStyle, oklch};
use rune_kit::{Kit, PaletteSeed, ScrollBarStyle, TableStyle};

const TABULAR: &str = "'tnum' 1";

pub fn kit(dark: bool) -> Kit {
    let seed = if dark {
        PaletteSeed { bg: oklch(0.20, 0.0, 0.0), fg: oklch(0.93, 0.0, 0.0), accent: accent(dark) }
    } else {
        PaletteSeed { bg: oklch(0.99, 0.0, 0.0), fg: oklch(0.24, 0.0, 0.0), accent: accent(dark) }
    };
    let mut kit = Kit::from_palette(seed);
    kit.radius.sm = 3.0;
    kit.radius.md = 4.0;
    // Every change shows whole in the next frame. Anything slower reads as lag.
    kit.motion.control = Spring::NONE;
    kit.motion.overlay = Spring::NONE;
    kit.motion.disclosure = Spring::NONE;
    kit.motion.hover = Some((Anim::INSTANT, Anim::INSTANT));
    kit.motion.press = Some((Anim::INSTANT, Anim::INSTANT));
    kit
}

pub fn accent(dark: bool) -> Color {
    if dark { oklch(0.64, 0.19, 27.0) } else { oklch(0.54, 0.20, 27.0) }
}

/// The thin line between regions.
pub fn rule(k: &Kit) -> Color {
    k.c.text_base.alpha(if k.dark { 0.10 } else { 0.12 })
}

/// Fill behind toolbars and headers, one step off the page.
pub fn chrome(k: &Kit) -> Color {
    if k.dark { oklch(0.235, 0.0, 0.0) } else { oklch(0.965, 0.0, 0.0) }
}

/// Fill of the share bar in a table cell. Neutral, because colour stands for file types.
pub fn bar(k: &Kit) -> Color {
    k.c.text_base.alpha(if k.dark { 0.18 } else { 0.12 })
}

pub fn numbers(style: TextStyle) -> TextStyle {
    style.features(TABULAR)
}

pub fn table(k: &Kit) -> TableStyle {
    TableStyle {
        row_height: 25.0,
        header_height: 26.0,
        cell_pad: 10.0,
        font: numbers(k.ty.ui),
        mono: numbers(k.ty.ui),
        header_font: k.ty.small,
        rule: rule(k),
        selected: k.c.text_base.alpha(if k.dark { 0.13 } else { 0.09 }),
        ..TableStyle::from_kit(k)
    }
}

/// Always there and never gliding, unlike the kit's own bar.
pub fn scroll_bar(k: &Kit) -> ScrollBarStyle {
    let thumb = |strength| k.c.text_base.alpha(strength);
    ScrollBarStyle::native(thumb(0.28), thumb(0.5)).webkit_parts(10.0, 2.0, 0.0).inside().always_visible()
}

/// Colour of a file category, in the map and beside file names.
pub fn kind(kind: Kind) -> Color {
    let (lightness, chroma, hue) = match kind {
        Kind::Video => (0.54, 0.15, 308.0),
        Kind::Image => (0.60, 0.12, 150.0),
        Kind::Audio => (0.62, 0.10, 190.0),
        Kind::Archive => (0.64, 0.13, 85.0),
        Kind::Document => (0.62, 0.11, 350.0),
        Kind::Code => (0.64, 0.11, 228.0),
        Kind::Program => (0.50, 0.12, 265.0),
        Kind::Data => (0.58, 0.10, 48.0),
        Kind::Other => (0.50, 0.0, 0.0),
    };
    oklch(lightness, chroma, hue)
}

/// Colour of a file by how many days ago it changed: warm is recent, dull is old.
pub fn age(days: f32) -> Color {
    // 1 day maps to 0 and 10 years to 1, on a log scale.
    let t = (days.max(1.0).ln() / 3650.0_f32.ln()).min(1.0);
    oklch(0.64 - 0.18 * t, 0.15 - 0.10 * t, 55.0 + 205.0 * t)
}
