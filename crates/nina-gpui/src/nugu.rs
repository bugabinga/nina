//! Unmodified desktop faces from the pinned Nugu release.

/// One released TTF. Variable alternatives share names with static faces;
/// select one representation per family before registration.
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
    /// Original TTF bytes, independent of the build cache and host font database.
    pub fn bytes(&self) -> &'static [u8] {
        &include_bytes!(concat!(env!("OUT_DIR"), "/nugu.bin"))[self.range.clone()]
    }
}

/// Complete desktop inventory, regular faces first for GPUI fallback selection.
pub static FACES: &[NuguFace] = include!(concat!(env!("OUT_DIR"), "/nugu.rs"));

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::FACES;
    use crate::cell_painter::{install_fonts, make_font};
    use gpui::{FontWeight, PlatformTextSystem, TextRun, TextSystem, WindowTextSystem, px};
    use gpui_renderer_wgpu::CosmicTextSystem;
    use std::{collections::HashSet, sync::Arc};

    #[test]
    fn variable_alternatives_resolve_in_isolation() {
        let platform = CosmicTextSystem::new_without_system_fonts("Nugu Code");
        let variable = FACES.iter().filter(|face| face.variable);
        platform
            .add_fonts(variable.map(|face| face.bytes().into()).collect())
            .unwrap();
        let mut ids = HashSet::new();
        for family in ["Nugu Code", "Nugu Mono", "Nugu Sans", "Nugu Serif"] {
            for italic in [false, true] {
                let font = gpui::Font {
                    fallbacks: None,
                    ..make_font(family, false, italic)
                };
                let id = platform.font_id(&font).unwrap();
                assert!(ids.insert(id));
                assert_eq!(
                    platform.font_weight_and_style(id).unwrap(),
                    (font.weight, font.style)
                );
            }
        }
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
        for (family, sample, italics) in [
            ("Nugu Code", "m", true),
            ("Nugu Mono", "m", true),
            ("Nugu Sans", "m", true),
            ("Nugu Sans Condensed", "m", true),
            ("Nugu Serif", "m", true),
            ("Nugu Math", "∑", false),
            ("Nugu Sans Arabic", "م", false),
            ("Nugu Sans Devanagari", "क", false),
            ("Nugu Sans Hebrew", "א", false),
            ("Nugu Sans JP", "あ", false),
            ("Nugu Sans KR", "한", false),
            ("Nugu Sans SC", "汉", false),
            ("Nugu Sans TC", "漢", false),
            ("Nugu Sans Thai", "ก", false),
            ("Nugu Sans Thai Looped", "ก", false),
        ] {
            assert!(available.iter().any(|name| name == family), "{family}");
            let styles: &[bool] = if italics { &[false, true] } else { &[false] };
            for weight in [100_u16, 200, 300, 400, 450, 500, 600, 700] {
                if family == "Nugu Math" && weight != 400 {
                    continue;
                }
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
        assert_eq!(ids.len(), 153);
    }
}
