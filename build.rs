//! Embed the frontend + self-hosted fonts into the binary so the release build is
//! fully self-contained (a single static file, `distroless/static`-able).
//!
//! Fonts come from the *Alpine packages* `font-dejavu` / `font-liberation`, which
//! the build stage installs with `apk` (signed, versioned, reproducible — see the
//! Containerfile). We read the TTFs we actually use out of the package install
//! path and bake them in via `include_bytes!` (see src/fonts.rs). On a bare dev
//! host (no `/usr/share/fonts` from alpine) we fall back to a checked-in
//! `templates/fonts/` dir so `cargo test` still works.
//!
//! Each font gets a stable env var name `FONT_<KEY>_PATH` where `<KEY>` is the
//! explicit key below (NOT derived from the filename — filenames have no dashes
//! between words, which would mangle the name). Re-runs when index.html or any
//! font source changes.

use std::path::{Path, PathBuf};

/// (stable key, stable output file name, source candidates in priority order)
/// Priority 1 = the alpine package path (present in the container build);
/// Priority 2 = the checked-in fallback (present on a dev host).
const FONTS: &[(&str, &str, &[&str])] = &[
    (
        "DEJAVU_SANS",
        "DejaVuSans.ttf",
        &["/usr/share/fonts/dejavu/DejaVuSans.ttf", "templates/fonts/DejaVuSans.ttf"],
    ),
    (
        "DEJAVU_SANS_BOLD",
        "DejaVuSans-Bold.ttf",
        &["/usr/share/fonts/dejavu/DejaVuSans-Bold.ttf", "templates/fonts/DejaVuSans-Bold.ttf"],
    ),
    (
        "DEJAVU_SANS_OBLIQUE",
        "DejaVuSans-Oblique.ttf",
        &[
            "/usr/share/fonts/dejavu/DejaVuSans-Oblique.ttf",
            "templates/fonts/DejaVuSans-Oblique.ttf",
        ],
    ),
    (
        "DEJAVU_SERIF",
        "DejaVuSerif.ttf",
        &["/usr/share/fonts/dejavu/DejaVuSerif.ttf", "templates/fonts/DejaVuSerif.ttf"],
    ),
    (
        "DEJAVU_SERIF_BOLD",
        "DejaVuSerif-Bold.ttf",
        &[
            "/usr/share/fonts/dejavu/DejaVuSerif-Bold.ttf",
            "templates/fonts/DejaVuSerif-Bold.ttf",
        ],
    ),
    (
        "DEJAVU_SANS_MONO",
        "DejaVuSansMono.ttf",
        &[
            "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
            "templates/fonts/DejaVuSansMono.ttf",
        ],
    ),
    (
        "DEJAVU_SANS_MONO_BOLD",
        "DejaVuSansMono-Bold.ttf",
        &[
            "/usr/share/fonts/dejavu/DejaVuSansMono-Bold.ttf",
            "templates/fonts/DejaVuSansMono-Bold.ttf",
        ],
    ),
    (
        "LIBERATION_SANS",
        "LiberationSans-Regular.ttf",
        &[
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "templates/fonts/LiberationSans-Regular.ttf",
        ],
    ),
    (
        "LIBERATION_SANS_BOLD",
        "LiberationSans-Bold.ttf",
        &[
            "/usr/share/fonts/liberation/LiberationSans-Bold.ttf",
            "templates/fonts/LiberationSans-Bold.ttf",
        ],
    ),
];

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    // Frontend
    let html_path = Path::new(&manifest).join("templates/index.html");
    println!("cargo:rerun-if-changed={}", html_path.display());
    let html = std::fs::read_to_string(&html_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", html_path.display()));
    let html_out = out.join("index.html");
    std::fs::write(&html_out, html).expect("write embedded index.html");
    println!("cargo:rustc-env=INDEX_HTML_PATH={}", html_out.display());

    // Fonts → $OUT_DIR/fonts/{name}, each exposed as FONT_<KEY>_PATH
    let fonts_out = out.join("fonts");
    std::fs::create_dir_all(&fonts_out).expect("create fonts out dir");

    for (key, name, candidates) in FONTS {
        let mut found = None;
        for c in candidates.iter() {
            let p = Path::new(&manifest).join(*c);
            println!("cargo:rerun-if-changed={}", p.display());
            if p.exists() {
                found = Some(p);
                break;
            }
        }
        let src = found
            .unwrap_or_else(|| panic!("no source found for font {key} (tried: {:?})", candidates as &[&str]));
        let bytes = std::fs::read(&src)
            .unwrap_or_else(|e| panic!("failed to read font {key} from {}: {e}", src.display()));
        let dst = fonts_out.join(name);
        std::fs::write(&dst, &bytes).unwrap_or_else(|e| panic!("write {key}: {e}"));
        println!("cargo:rustc-env=FONT_{key}_PATH={}", dst.display());
    }
}
