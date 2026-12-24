//! Unmodified default faces from the pinned Nugu release.

/// One bundled TTF.
pub struct NuguFace {
    /// Typographic family name used for GPUI selection.
    pub family: &'static str,
    /// OpenType weight class, or default weight for a variable face.
    pub weight: u16,
    /// Whether this is the italic design.
    pub italic: bool,
    /// Whether the face supports variation axes.
    pub variable: bool,
    range: std::ops::Range<usize>,
}

impl NuguFace {
    /// Original TTF bytes, or an empty slice if the embedded data is corrupt.
    pub fn bytes(&self) -> &'static [u8] {
        static DATA: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
            let compressed = include_bytes!(concat!(env!("OUT_DIR"), "/nugu.zst"));
            let size = FACES.last().map_or(0, |face| face.range.end);
            zstd::bulk::decompress(compressed, size).unwrap_or_else(|error| {
                tracing::error!(%error, "cannot decompress bundled fonts");
                Vec::new()
            })
        });
        DATA.get(self.range.clone()).unwrap_or_default()
    }
}

/// Default desktop faces, regular first for GPUI fallback selection.
pub static FACES: &[NuguFace] = include!(concat!(env!("OUT_DIR"), "/nugu.rs"));

/// Simulate the user's separately installed fonts in typography tests only.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn install_test_fonts(system: &gpui::TextSystem) {
    crate::cell_painter::install_fonts(system);
    let fixtures: &[&[u8]] = include!(concat!(env!("OUT_DIR"), "/test-fonts.rs"));
    assert!(
        system
            .add_fonts(fixtures.iter().copied().map(Into::into).collect())
            .is_ok()
    );
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::FACES;
    use crate::cell_painter::{install_fonts, make_font};
    use gpui::{FontWeight, PlatformTextSystem, TextRun, TextSystem, WindowTextSystem, px};
    use gpui_renderer_wgpu::CosmicTextSystem;
    use std::{collections::HashSet, sync::Arc};

    #[test]
    fn pinned_backend_instances_variable_faces_only_at_their_default_weight() {
        // Why Nina registers the static faces (NINA-SPEC-QBPHA3YR L52-L53): GPUI 0.3 with
        // cosmic-text 0.19 shapes a registered variable face at the weight fontdb reports
        // for it, whatever weight is requested, so a `wght` request can only select among
        // static faces and no other axis reaches the shaper. When this fails, the backend
        // grew variation support and the manual's axis notes must change with it.
        let platform = Arc::new(CosmicTextSystem::new_without_system_fonts("Nugu Code"));
        platform
            .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/NuguCodeVar-Roman.ttf"
            )))])
            .unwrap();
        let text = WindowTextSystem::new(Arc::new(TextSystem::new(platform.clone())));
        let shape = |weight: FontWeight| {
            let mut font = make_font("Nugu Code", false, false);
            font.weight = weight;
            let run = TextRun {
                len: 1,
                font,
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = text.shape_line("M".into(), px(32.0), &[run], None);
            (
                line.runs[0].font_id,
                line.runs[0].glyphs[0].id,
                f32::from(line.width),
            )
        };
        assert_eq!(shape(FontWeight::NORMAL), shape(FontWeight::BOLD));
        assert_eq!(shape(FontWeight(100.0)), shape(FontWeight(900.0)));
    }

    #[test]
    fn released_faces_resolve_without_installed_fonts() {
        let platform = Arc::new(CosmicTextSystem::new_without_system_fonts("Nugu Code"));
        let system = Arc::new(TextSystem::new(platform.clone()));
        assert_eq!(system.all_font_names(), Vec::<String>::new());
        install_fonts(&system);
        let available = system.all_font_names();
        let text = WindowTextSystem::new(system);
        let mut ids = HashSet::new();
        assert_eq!(FACES.len(), 6);
        assert!(FACES.iter().all(|face| !face.variable));
        assert_eq!(available.len(), 2);
        let sample = "m";
        for (family, styles) in [
            ("Nugu Code", &[false, true][..]),
            ("Nugu Sans Condensed", &[false][..]),
        ] {
            assert!(available.iter().any(|name| name == family), "{family}");
            for weight in [400_u16, 700] {
                for &italic in styles {
                    let mut font = make_font(family, false, italic);
                    font.weight = FontWeight(f32::from(weight));
                    // Unlike resolve_font, the platform lookup fails on a missing family.
                    let id = platform.font_id(&font).unwrap();
                    assert!(ids.insert(id), "{font:?}");
                    assert_eq!(
                        platform.font_weight_and_style(id).unwrap(),
                        (font.weight, font.style),
                        "{font:?}"
                    );
                    let run = TextRun {
                        len: sample.len(),
                        font,
                        color: gpui::white(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = text.shape_line(sample.into(), px(16.0), &[run], None);
                    assert_eq!(line.runs.len(), 1, "{family}");
                    assert_eq!(line.runs[0].font_id, id, "{family} {weight} {italic}");
                    assert_ne!(line.runs[0].glyphs[0].id.0, 0, "{family}");
                }
            }
        }
        assert_eq!(ids.len(), 6);
    }
}
