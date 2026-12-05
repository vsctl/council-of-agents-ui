//! Self-hosted typefaces, embedded at build time.
//!
//! `build.rs` reads the TTFs we use out of the Alpine `font-dejavu` /
//! `font-liberation` packages (installed in the build stage via `apk`) and bakes
//! them into the binary, exposing each as `FONT_<NAME>_PATH`. We `include_bytes!`
//! them here so the runtime image needs no font files on disk and the page loads
//! offline (no Google Fonts). `find()` maps the request path to a font.

const DEJAVU_SANS: &[u8] = include_bytes!(env!("FONT_DEJAVU_SANS_PATH"));
const DEJAVU_SANS_BOLD: &[u8] = include_bytes!(env!("FONT_DEJAVU_SANS_BOLD_PATH"));
const DEJAVU_SANS_OBLIQUE: &[u8] = include_bytes!(env!("FONT_DEJAVU_SANS_OBLIQUE_PATH"));
const DEJAVU_SERIF: &[u8] = include_bytes!(env!("FONT_DEJAVU_SERIF_PATH"));
const DEJAVU_SERIF_BOLD: &[u8] = include_bytes!(env!("FONT_DEJAVU_SERIF_BOLD_PATH"));
const DEJAVU_SANS_MONO: &[u8] = include_bytes!(env!("FONT_DEJAVU_SANS_MONO_PATH"));
const DEJAVU_SANS_MONO_BOLD: &[u8] = include_bytes!(env!("FONT_DEJAVU_SANS_MONO_BOLD_PATH"));
const LIBERATION_SANS: &[u8] = include_bytes!(env!("FONT_LIBERATION_SANS_PATH"));
const LIBERATION_SANS_BOLD: &[u8] = include_bytes!(env!("FONT_LIBERATION_SANS_BOLD_PATH"));

/// Resolve a requested font file name to its embedded bytes. `None` if unknown —
/// only these exact names are served (no path traversal, no open set).
pub fn find(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "DejaVuSans.ttf" => DEJAVU_SANS,
        "DejaVuSans-Bold.ttf" => DEJAVU_SANS_BOLD,
        "DejaVuSans-Oblique.ttf" => DEJAVU_SANS_OBLIQUE,
        "DejaVuSerif.ttf" => DEJAVU_SERIF,
        "DejaVuSerif-Bold.ttf" => DEJAVU_SERIF_BOLD,
        "DejaVuSansMono.ttf" => DEJAVU_SANS_MONO,
        "DejaVuSansMono-Bold.ttf" => DEJAVU_SANS_MONO_BOLD,
        "LiberationSans-Regular.ttf" => LIBERATION_SANS,
        "LiberationSans-Bold.ttf" => LIBERATION_SANS_BOLD,
        _ => return None,
    })
}
