//! Ordered launch declarations and host-independent decisions for grid and chrome text.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::font::{EffectiveFont, GridFace, UI_FONT_FAMILY};
use crate::presentation::scene::{CellMetrics, FloatRole};
use crate::state::WindowKind;

/// Targets recognized from workspace metadata, never from cell contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Baseline for all text and shared grid metrics.
    Editor,
    /// Terminal emulator buffer.
    Terminal,
    /// Builtin LSP hover.
    Hover,
    /// Builtin signature preview.
    Signature,
    /// Verified diagnostic details.
    Diagnostic,
    /// Command line.
    Command,
    /// Message surface.
    Message,
    /// Modal dialog.
    Dialog,
    /// Pager surface.
    Pager,
    /// Completion menu.
    Completion,
    /// Workspace navigation.
    Sidebar,
}

impl Role {
    /// Classify current metadata on every paint, including after window reuse.
    pub fn window(kind: Option<WindowKind>, float: Option<FloatRole>) -> Self {
        match float {
            Some(FloatRole::Command) => Self::Command,
            Some(FloatRole::Message) => Self::Message,
            Some(FloatRole::Dialog) => Self::Dialog,
            Some(FloatRole::Pager) => Self::Pager,
            _ => match kind {
                Some(WindowKind::Terminal) => Self::Terminal,
                Some(WindowKind::LspHover) => Self::Hover,
                Some(WindowKind::LspSignature) => Self::Signature,
                Some(WindowKind::DiagnosticInspection) => Self::Diagnostic,
                _ => Self::Editor,
            },
        }
    }
}

/// Face slot selected after combining the base style with highlight attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Emphasis {
    /// Plain text.
    Regular,
    /// Bold text.
    Bold,
    /// Italic text.
    Italic,
    /// Simultaneously bold and italic text.
    BoldItalic,
}

impl Emphasis {
    /// Lowercase name for inspection.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::BoldItalic => "bold-italic",
        }
    }
}

impl From<GridFace> for Emphasis {
    fn from(face: GridFace) -> Self {
        match (face.bold, face.italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }
}

/// Shaping inputs recorded alongside the host's available family choices.
/// Feature requests are not evidence that a selected font implements them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Ink {
    /// Requested family order, including unavailable names.
    pub requested_families: Vec<String>,
    /// Requested overrides, including unavailable names.
    pub requested_faces: BTreeMap<Emphasis, String>,
    /// Available emphasis families in canonical host spelling.
    pub faces: BTreeMap<Emphasis, String>,
    /// Requested percentages keyed by fallback family, never by list position.
    pub requested_scales: BTreeMap<String, u16>,
    /// Canonical available names; only matching shaped fallback runs are scaled.
    pub fallback_scales: BTreeMap<String, u16>,
    /// OpenType tags and toggles submitted to the shaper.
    pub features: BTreeMap<String, bool>,
    /// Requested integer axis coordinates. Unsupported axes remain requests only.
    pub axes: BTreeMap<String, i32>,
    /// Why the effective ink differs from the request, in resolution order. Painted
    /// cells add their own fitting and weight notes; the inspector lists both.
    pub reasons: Vec<Reason>,
}

/// Why an effective face differs from the request, or why a request has no effect.
///
/// Resolution reasons are recorded with the role so replay and the inspector explain
/// the same choices; fitting notes come from the painter, which alone sees the ink.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// A requested family is not installed; later families apply.
    FamilyUnavailable {
        /// Requested name, in the user's spelling.
        family: String,
    },
    /// A requested emphasis face is not installed; the role's family list applies.
    FaceUnavailable {
        /// Emphasis slot the face was asked for.
        emphasis: Emphasis,
        /// Requested name, in the user's spelling.
        family: String,
    },
    /// A fallback scale names a family that is not installed.
    FallbackScaleUnavailable {
        /// Requested name, in the user's spelling.
        family: String,
        /// Requested percentage.
        percent: u16,
    },
    /// `wght` is ignored under bold emphasis: bold selects the bold face.
    WeightUnderBold,
    /// `wght` reaches the host only as a weight request, which selects the nearest
    /// installed face; the pinned text backend does not instance variable fonts.
    WeightFaceMatch {
        /// Requested weight.
        weight: u16,
    },
    /// The pinned text backend exposes no variation axis other than `wght`.
    AxisUnsupported {
        /// Four-character OpenType tag.
        axis: String,
        /// Requested coordinate.
        value: i32,
    },
    /// Ink was scaled down to stay inside its cell.
    Fitted {
        /// Applied percentage of the requested size, below 100.
        percent: u16,
        /// The row height, rather than the span width, was the limit.
        taller_than_row: bool,
    },
}

impl Reason {
    /// One sentence for the inspector, never containing buffer text.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::FamilyUnavailable { family } => {
                format!("family {family:?} is not installed; later families apply")
            }
            Self::FaceUnavailable { emphasis, family } => format!(
                "{} face {family:?} is not installed; the role's families apply",
                emphasis.label()
            ),
            Self::FallbackScaleUnavailable { family, percent } => {
                format!("fallback scale {percent}% for {family:?} dropped: family not installed")
            }
            Self::WeightUnderBold => {
                "wght ignored under bold emphasis: bold selects the bold face".into()
            }
            Self::WeightFaceMatch { weight } => format!(
                "wght {weight} is a weight request: the host selects the nearest installed face"
            ),
            Self::AxisUnsupported { axis, value } => {
                format!("axis {axis}={value} is not supported by the text backend")
            }
            Self::Fitted {
                percent,
                taller_than_row,
            } => format!(
                "ink fitted to {percent}%: {}",
                if *taller_than_row {
                    "taller than the row"
                } else {
                    "wider than the cell"
                }
            ),
        }
    }
}

impl Ink {
    /// GPUI selects a matching weight, not an arbitrary variable font instance.
    /// Explicit bold emphasis retains priority over the base weight.
    pub fn weight(&self, face: GridFace) -> Option<u16> {
        let weight = u16::try_from(*self.axes.get("wght")?).ok()?;
        (!face.bold && (1..=1000).contains(&weight)).then_some(weight)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
    #[serde(rename = "use")]
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    families: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    italic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    linespace: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    faces: BTreeMap<Emphasis, String>,
    #[serde(
        default,
        rename = "fallback-scales",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    fallback_scales: BTreeMap<String, u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    features: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    axes: BTreeMap<String, i32>,
}

fn overlay_scales(target: &mut BTreeMap<String, u16>, patch: &BTreeMap<String, u16>) {
    for (name, &scale) in patch {
        target.retain(|old, _| !old.eq_ignore_ascii_case(name));
        target.insert(name.clone(), scale);
    }
}

impl Declaration {
    fn overlay(&mut self, patch: &Self) {
        if patch.families.is_some() {
            self.families.clone_from(&patch.families);
        }
        if patch.size.is_some() || patch.scale.is_some() {
            self.size = patch.size;
            self.scale = patch.scale;
        }
        self.bold = patch.bold.or(self.bold);
        self.italic = patch.italic.or(self.italic);
        self.linespace = patch.linespace.or(self.linespace);
        self.faces.extend(patch.faces.clone());
        overlay_scales(&mut self.fallback_scales, &patch.fallback_scales);
        self.features.extend(patch.features.clone());
        self.axes.extend(patch.axes.clone());
    }

    fn apply(&self, base: &RoleFont, installed: &[String]) -> RoleFont {
        let mut font = base.clone();
        let ink = Arc::make_mut(&mut font.ink);
        ink.features.extend(self.features.clone());
        ink.axes.extend(self.axes.clone());
        overlay_scales(&mut ink.requested_scales, &self.fallback_scales);
        for (name, &scale) in &self.fallback_scales {
            if let Some(family) = installed.iter().find(|f| f.eq_ignore_ascii_case(name)) {
                ink.fallback_scales.insert(family.clone(), scale);
            } else {
                ink.reasons.push(Reason::FallbackScaleUnavailable {
                    family: name.clone(),
                    percent: scale,
                });
            }
        }
        for (&slot, name) in &self.faces {
            ink.requested_faces.insert(slot, name.clone());
            if let Some(family) = installed.iter().find(|f| f.eq_ignore_ascii_case(name)) {
                ink.faces.insert(slot, family.clone());
            } else {
                ink.faces.remove(&slot);
                ink.reasons.push(Reason::FaceUnavailable {
                    emphasis: slot,
                    family: name.clone(),
                });
            }
        }
        if let Some(requested) = &self.families {
            ink.requested_families.clone_from(requested);
            let mut available = Vec::new();
            for name in requested {
                if let Some(canonical) = installed.iter().find(|f| f.eq_ignore_ascii_case(name))
                    && !available.contains(canonical)
                {
                    available.push(canonical.clone());
                } else if !installed.iter().any(|f| f.eq_ignore_ascii_case(name)) {
                    ink.reasons.push(Reason::FamilyUnavailable {
                        family: name.clone(),
                    });
                }
            }
            if !available.is_empty() {
                font.families = available;
            }
        }
        font.face.bold = self.bold.unwrap_or(base.face.bold);
        // Axis notes depend on the final emphasis, so inherited ones are stated again.
        ink.reasons.retain(|reason| {
            !matches!(
                reason,
                Reason::WeightUnderBold
                    | Reason::WeightFaceMatch { .. }
                    | Reason::AxisUnsupported { .. }
            )
        });
        for (axis, &value) in &ink.axes {
            let reason = match (axis.as_str(), u16::try_from(value)) {
                ("wght", Ok(weight)) if (1..=1000).contains(&weight) => {
                    if font.face.bold {
                        Reason::WeightUnderBold
                    } else {
                        Reason::WeightFaceMatch { weight }
                    }
                }
                _ => Reason::AxisUnsupported {
                    axis: axis.clone(),
                    value,
                },
            };
            ink.reasons.push(reason);
        }
        font.explicit_size = self.size.is_some() || self.scale.is_some();
        font.size_px = self.size.map_or_else(
            || {
                self.scale
                    .map_or(base.size_px, |pct| base.size_px * f32::from(pct) / 100.0)
            },
            f32::from,
        );
        font.face.italic = self.italic.unwrap_or(base.face.italic);
        font.linespace_px = self.linespace.map_or(base.linespace_px, f32::from);
        font
    }
}

/// Launch snapshot. Each role contains only properties supplied by matching rules.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Typography(BTreeMap<Role, Declaration>);

impl Typography {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let declarations: Vec<Declaration> =
            serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let mut styles = BTreeMap::new();
        let mut roles = Self::default();
        for rule in declarations {
            if rule.size == Some(0)
                || rule.scale == Some(0)
                || (rule.size.is_some() && rule.scale.is_some())
            {
                return Err("choose positive size (px) or scale (percent), not both".into());
            }
            if rule.families.as_ref().is_some_and(|names| {
                names.is_empty() || names.iter().any(|name| name.trim().is_empty())
            }) {
                return Err("expected a nonempty family list without blank names".into());
            }
            if rule.faces.values().any(|name| name.trim().is_empty())
                || rule
                    .fallback_scales
                    .iter()
                    .any(|(name, pct)| name.trim().is_empty() || !(1..=400).contains(pct))
            {
                return Err(
                    "expected nonblank faces and fallback scales in 1..=400 percent".into(),
                );
            }
            if rule
                .features
                .keys()
                .chain(rule.axes.keys())
                .any(|tag| tag.len() != 4 || !tag.bytes().all(|b| (32..=126).contains(&b)))
            {
                return Err("OpenType tags require four printable ASCII bytes".into());
            }
            let mut patch = Declaration::default();
            if let Some(name) = &rule.style {
                patch.overlay(
                    styles
                        .get(name)
                        .ok_or_else(|| format!("unknown style {name:?}"))?,
                );
            }
            patch.overlay(&rule);
            match (rule.name, rule.role) {
                (Some(name), None) if !name.trim().is_empty() => {
                    if styles.insert(name.clone(), patch).is_some() {
                        return Err(format!("duplicate style {name:?}"));
                    }
                }
                (None, Some(role)) => {
                    if role == Role::Sidebar && patch.linespace.is_some() {
                        return Err("sidebar does not support linespace".into());
                    }
                    roles.0.entry(role).or_default().overlay(&patch);
                }
                _ => return Err("expected either a style name or a role".into()),
            }
        }
        Ok(roles)
    }

    /// Whether no roles override the native baseline.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Resolve from fresh native settings, never a previously scaled result.
    /// `installed` includes the bundled inventory; absent families inherit the baseline.
    pub fn resolve(&self, native: &EffectiveFont, installed: &[String]) -> RoleFonts {
        if self.is_empty() {
            return BTreeMap::new();
        }
        let mut families = vec![native.family.clone()];
        for candidate in &native.candidates {
            if let Some(name) = installed
                .iter()
                .find(|f| f.eq_ignore_ascii_case(&candidate.family))
                && !families.contains(name)
            {
                families.push(name.clone());
            }
        }
        let mut editor = RoleFont {
            ink: Arc::new(Ink {
                requested_families: native.candidates.iter().map(|c| c.family.clone()).collect(),
                ..Ink::default()
            }),
            families,
            size_px: native.size_px,
            explicit_size: false,
            completion_metrics: None,
            grid_metrics: None,
            linespace_px: native.linespace_px,
            face: GridFace {
                bold: native.bold,
                italic: native.italic,
            },
        };
        if let Some(rule) = self.0.get(&Role::Editor) {
            editor = rule.apply(&editor, installed);
        }
        let mut fonts = BTreeMap::new();
        for (&role, rule) in &self.0 {
            if matches!(role, Role::Sidebar | Role::Completion) {
                // A size-only rule must not switch native labels to the editor face.
                let mut ui = editor.clone();
                ui.families[0] = UI_FONT_FAMILY.into();
                ui.face = GridFace::default();
                ui.ink = Arc::default();
                fonts.insert(role, rule.apply(&ui, installed));
            } else if role != Role::Editor {
                fonts.insert(role, rule.apply(&editor, installed));
            }
        }
        fonts.insert(Role::Editor, editor);
        fonts
    }
}

/// Host-selected choices captured together; absent roles use their native defaults.
pub type RoleFonts = BTreeMap<Role, RoleFont>;

/// Effective ink choices, independent of host enumeration during replay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoleFont {
    /// Original requests and host-resolved emphasis choices, also on retained frames.
    #[serde(default)]
    pub ink: Arc<Ink>,
    /// Primary family followed by available configured fallbacks.
    pub families: Vec<String>,
    /// Logical pixels before per-span fitting and chrome hierarchy.
    pub size_px: f32,
    /// A role-specific absolute or relative size wins over compact sizing.
    pub explicit_size: bool,
    /// Host-measured completion geometry at the default chrome type scale.
    /// Only completion uses this; missing measurements retain editor-based layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_metrics: Option<CellMetrics>,
    /// Host-measured cell geometry of this role's face for the grids it owns.
    ///
    /// Recorded so replay lays those grids out as painted, never re-measured on the
    /// replaying host. `None` leaves the grid on the editor's metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_metrics: Option<CellMetrics>,
    /// Extra row padding in logical pixels, inherited from the effective editor
    /// unless overridden. Non-editor padding applies only to the role's own surface.
    pub linespace_px: f32,
    /// Base emphasis before highlight attributes.
    pub face: GridFace,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::resolve_effective_font;

    #[test]
    fn later_rules_replace_properties_without_compounding_native_changes() {
        let config = Typography::parse(
            r#"[
            {"name":"reading","families":["missing","nugu serif","Nugu Sans"],
             "italic":true,"size":18},
            {"name":"small","use":"reading","scale":80},
            {"role":"signature","use":"small","bold":true},
            {"role":"signature","italic":false},
            {"role":"hover","use":"reading"},
            {"role":"terminal","families":["missing"],"scale":90},
            {"role":"editor","scale":150}
        ]"#,
        )
        .unwrap();
        let installed = ["Nugu Mono".into(), "Nugu Sans".into(), "Nugu Serif".into()];
        for (height, spacing) in [(10, 0), (15, 3), (10, 0)] {
            let native = resolve_effective_font(
                Some(&format!("Nugu_Mono:h{height}:i")),
                Some(spacing),
                1000,
            );
            let fonts = config.resolve(&native, &installed);
            let signature = &fonts[&Role::Signature];
            assert_eq!(signature.families, ["Nugu Serif", "Nugu Sans"]);
            assert!(signature.face.bold && !signature.face.italic);
            let editor_px = if height == 10 { 20.0 } else { 30.0 };
            assert_eq!(fonts[&Role::Editor].size_px, editor_px);
            assert_eq!(signature.size_px, editor_px * 0.8);
            assert_eq!(fonts[&Role::Hover].size_px, 18.0);
            assert!(fonts[&Role::Hover].face.italic);
            let terminal = &fonts[&Role::Terminal];
            assert_eq!(terminal.families, ["Nugu Mono"]);
            assert_eq!(terminal.size_px, editor_px * 0.9);
            assert_eq!(terminal.linespace_px, native.linespace_px);
        }
    }

    #[test]
    fn sizing_native_labels_keeps_their_family_unless_overridden() {
        let config = Typography::parse(
            r#"[{"role":"sidebar","size":20},{"role":"completion","families":["Custom"]}]"#,
        )
        .unwrap();
        let fonts = config.resolve(&EffectiveFont::default_with_scale(1.0), &["Custom".into()]);
        assert_eq!(fonts[&Role::Sidebar].families, ["Nugu Sans Condensed"]);
        assert_eq!(fonts[&Role::Completion].families, ["Custom"]);
        assert_eq!(fonts[&Role::Editor].families, ["Nugu Code"]);
    }

    #[test]
    fn linespace_inherits_the_effective_editor_unless_overridden() {
        let roles = r#"
            {"name":"spaced","linespace":8},
            {"role":"terminal","use":"spaced"},
            {"role":"hover","use":"spaced"},
            {"role":"hover","linespace":0},
            {"role":"dialog","italic":true}
        "#;
        let native_rules = Typography::parse(&format!("[{roles}]")).unwrap();
        let editor_override =
            Typography::parse(&format!(r#"[{{"role":"editor","linespace":4}},{roles}]"#)).unwrap();
        for (config, native_padding, inherited) in [
            (&native_rules, 2, 2.0),
            (&native_rules, 7, 7.0),
            (&editor_override, 7, 4.0),
        ] {
            let native = resolve_effective_font(None, Some(native_padding), 1000);
            let fonts = config.resolve(&native, &[]);
            assert_eq!(fonts[&Role::Editor].linespace_px, inherited);
            assert_eq!(fonts[&Role::Dialog].linespace_px, inherited);
            assert_eq!(fonts[&Role::Terminal].linespace_px, 8.0);
            assert_eq!(fonts[&Role::Hover].linespace_px, 0.0);
        }
    }

    #[test]
    fn replay_keeps_requests_separate_from_host_choices_and_partial_overrides() {
        let config = Typography::parse(
            r#"[
            {"role":"editor","families":["missing","nugu code"],
             "faces":{"bold":"missing","italic":"Nugu Mono"},
             "features":{"ss01":true},"axes":{"wght":500,"XXXX":99},
             "fallback-scales":{"Missing":110,"Nugu Sans Arabic":140}},
            {"name":"reading","faces":{"bold":"nugu serif"},"features":{"zero":true}},
            {"role":"hover","use":"reading","features":{"ss01":false}},
            {"role":"hover","fallback-scales":{"nugu sans arabic":95}}
        ]"#,
        )
        .unwrap();
        let installed =
            ["Nugu Code", "Nugu Mono", "Nugu Serif", "Nugu Sans Arabic"].map(String::from);
        let fonts = config.resolve(&EffectiveFont::default_with_scale(1.0), &installed);
        let input = crate::state::CoreInput::Typography {
            fonts: fonts.into(),
        };
        let bytes = serde_json::to_vec(&input).unwrap();
        let crate::state::CoreInput::Typography { fonts } = serde_json::from_slice(&bytes).unwrap()
        else {
            panic!("expected typography")
        };
        let editor = &fonts[&Role::Editor];
        assert_eq!(editor.families, ["Nugu Code"]);
        assert_eq!(editor.ink.requested_families, ["missing", "nugu code"]);
        assert_eq!(editor.ink.requested_faces[&Emphasis::Bold], "missing");
        assert!(!editor.ink.faces.contains_key(&Emphasis::Bold));
        assert_eq!(editor.ink.fallback_scales["Nugu Sans Arabic"], 140);
        let hover = &fonts[&Role::Hover].ink;
        assert_eq!(hover.faces[&Emphasis::Bold], "Nugu Serif");
        assert_eq!(hover.faces[&Emphasis::Italic], "Nugu Mono");
        assert_eq!(hover.requested_scales["Missing"], 110);
        assert_eq!(hover.fallback_scales.len(), 1);
        assert_eq!(hover.fallback_scales["Nugu Sans Arabic"], 95);
        assert!(hover.features["zero"] && !hover.features["ss01"]);
        assert_eq!(hover.axes["XXXX"], 99);
        assert_eq!(hover.weight(GridFace::default()), Some(500));
    }

    #[test]
    fn replay_keeps_completion_ink_space_independent_of_editor_resize() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::{LayoutParams, MotionMode, SceneHit, Tuning};
        use crate::protocol::{PopupmenuItem, RedrawEvent};
        use crate::replay::{Capture, Recorder, replay_capture, scenes_at_step};
        use crate::state::CoreInput;

        for explicit in [false, true] {
            let rules = if explicit {
                r#"[{"role":"sidebar","size":18},
                    {"role":"completion","families":["Nugu Serif"],"size":42}]"#
            } else {
                r#"[{"role":"sidebar","families":["Nugu Sans"]}]"#
            };
            let config = Typography::parse(rules).unwrap();
            let mut recorder = Recorder::new(
                LaunchMode::Owned {
                    executable: None,
                    args: vec![],
                },
                80,
                24,
                "clean",
                "font resize with identical candidates",
            );
            recorder.record(CoreInput::Tuning {
                value: Tuning {
                    compact_sidebar: true,
                    motion_mode: MotionMode::None,
                    ..Tuning::default()
                },
            });
            let show = RedrawEvent::PopupmenuShow {
                items: ["abcdefghijklmnopqrstuvwxyz", "abcdefghijklmnopqrstuvwxyZ"]
                    .map(|word| PopupmenuItem {
                        word: word.into(),
                        kind: String::new(),
                        menu: String::new(),
                        info: String::new(),
                    })
                    .to_vec(),
                selected: 0,
                row: 0,
                col: 0,
                grid: 1,
            };
            recorder.record(CoreInput::RedrawBatch {
                events: vec![
                    RedrawEvent::GridResize {
                        grid: 1,
                        width: 80,
                        height: 24,
                    },
                    RedrawEvent::Flush,
                ],
            });
            let mut samples = Vec::new();
            for fresh in [false, true] {
                for (n, (height, editor_px, cell_width, row_height)) in [
                    (22.5, 30.0, 18.0, 44.0),
                    (7.5, 10.0, 6.0, 15.0),
                    (22.5, 30.0, 18.0, 44.0),
                ]
                .into_iter()
                .enumerate()
                {
                    let native =
                        resolve_effective_font(Some(&format!("Nugu_Code:h{height}")), None, 1000);
                    let mut fonts =
                        config.resolve(&native, &["Nugu Serif".into(), "Nugu Sans".into()]);
                    if let Some(font) = fonts.get_mut(&Role::Completion) {
                        // Synthetic host observation, independent of the editor metrics.
                        font.completion_metrics = Some(CellMetrics {
                            cell_width: 26.0,
                            line_height: 58.0,
                        });
                    }
                    recorder.record(CoreInput::Typography {
                        fonts: fonts.into(),
                    });
                    recorder.record(CoreInput::Presentation {
                        layout: LayoutParams {
                            metrics: CellMetrics {
                                cell_width,
                                line_height: row_height,
                            },
                            font_size_px: editor_px,
                            ..LayoutParams::default()
                        },
                    });
                    recorder.record(CoreInput::RedrawBatch {
                        events: if fresh || n == 0 {
                            vec![show.clone(), RedrawEvent::Flush]
                        } else {
                            vec![RedrawEvent::Flush]
                        },
                    });
                    samples.push((fresh, n, row_height));
                    if fresh || n == 2 {
                        recorder.record(CoreInput::RedrawBatch {
                            events: vec![RedrawEvent::PopupmenuHide, RedrawEvent::Flush],
                        });
                    }
                }
            }
            let capture: Capture =
                serde_json::from_slice(&serde_json::to_vec(&recorder.finish()).unwrap()).unwrap();
            let run = replay_capture(&capture);
            // Observe the flush immediately after each recorded layout (one-based steps).
            let steps = capture.inputs.iter().enumerate().filter_map(|(i, input)| {
                matches!(input, CoreInput::Presentation { .. }).then_some(i + 2)
            });
            let mut held_generation = None;
            for (step, (fresh, n, row_height)) in steps.zip(samples) {
                let (frame, scene, _) = scenes_at_step(&run, step).unwrap();
                let generation = frame.popupmenu.as_ref().unwrap().generation;
                if !fresh {
                    assert_eq!(*held_generation.get_or_insert(generation), generation);
                }
                let menu = scene.popupmenu.as_ref().unwrap();
                let (row, width, sidebar_width) = if explicit {
                    (58.0, 808.0, 312.0)
                } else if n == 1 {
                    (
                        15.0,
                        if fresh { 208.0 } else { 568.0 },
                        260.0 * (10.0 / 15.0),
                    )
                } else {
                    (44.0, 568.0, 260.0)
                };
                assert_eq!(
                    menu.row_height_px, row,
                    "explicit={explicit}, fresh={fresh}, n={n}"
                );
                assert_eq!(menu.rect.width, width);
                assert!((scene.sidebar.width_px - sidebar_width).abs() < 0.001);
                assert_eq!(menu.rect.y, row_height, "anchor stays in editor rows");
                assert_eq!(
                    scene.hit_test_px(frame, menu.rect.x + 10.0, menu.first_row_y() + 1.5 * row),
                    Some(SceneHit::Completion { item: Some(1) })
                );
            }
        }
    }

    #[test]
    fn reasons_explain_unavailable_ink_axes_and_weights() {
        let config = Typography::parse(
            r#"[
            {"role":"editor","families":["missing","nugu code"],
             "faces":{"bold":"missing","italic":"Nugu Mono"},
             "features":{"ss01":true},"axes":{"wght":500,"XXXX":99},
             "fallback-scales":{"Missing":110,"Nugu Sans Arabic":140}},
            {"role":"signature","bold":true,"axes":{"wght":600,"wdth":75}}
        ]"#,
        )
        .unwrap();
        let installed = ["Nugu Code", "Nugu Mono", "Nugu Sans Arabic"].map(String::from);
        let fonts = config.resolve(&EffectiveFont::default_with_scale(1.0), &installed);
        let editor = &fonts[&Role::Editor].ink;
        // In resolution order: scales, faces, families, then axes by tag.
        assert_eq!(
            editor.reasons,
            [
                Reason::FallbackScaleUnavailable {
                    family: "Missing".into(),
                    percent: 110
                },
                Reason::FaceUnavailable {
                    emphasis: Emphasis::Bold,
                    family: "missing".into()
                },
                Reason::FamilyUnavailable {
                    family: "missing".into()
                },
                Reason::AxisUnsupported {
                    axis: "XXXX".into(),
                    value: 99
                },
                Reason::WeightFaceMatch { weight: 500 },
            ]
        );
        // A later rule inherits the editor's reasons; under its bold emphasis the
        // inherited weight is reported as ignored, and its own axis as unsupported.
        let signature = &fonts[&Role::Signature].ink;
        assert_eq!(
            signature.reasons,
            [
                editor.reasons[0].clone(),
                editor.reasons[1].clone(),
                editor.reasons[2].clone(),
                Reason::AxisUnsupported {
                    axis: "XXXX".into(),
                    value: 99
                },
                Reason::AxisUnsupported {
                    axis: "wdth".into(),
                    value: 75
                },
                Reason::WeightUnderBold,
            ]
        );
        assert_eq!(
            Reason::FaceUnavailable {
                emphasis: Emphasis::BoldItalic,
                family: "Gone".into()
            }
            .describe(),
            "bold-italic face \"Gone\" is not installed; the role's families apply"
        );
        // Features and sizes that apply leave no reason.
        assert!(!editor.reasons.iter().any(|reason| matches!(
            reason,
            Reason::AxisUnsupported { axis, .. } if axis == "ss01"
        )));
    }

    #[test]
    fn invalid_declarations_fail_at_launch() {
        for rule in [
            r#"{"role":"editor","size":0}"#,
            r#"{"role":"terminal","size":16,"scale":90}"#,
            r#"{"role":"signature","use":"undefined"}"#,
            r#"{"role":"hover","families":[" "]}"#,
            r#"{"role":"typo"}"#,
            r#"{"role":"editor","szie":15}"#,
            r#"{"role":"sidebar","linespace":0}"#,
            r#"{"name":"spaced","linespace":8},{"role":"sidebar","use":"spaced"}"#,
            r#"{"role":"editor","faces":{"bold":" "}}"#,
            r#"{"role":"editor","fallback-scales":{"Nugu Mono":0}}"#,
            r#"{"role":"editor","features":{"bad":true}}"#,
            r#"{"role":"editor","axes":{"éé":700}}"#,
            r#"{"name":"shared"},{"name":"shared"}"#,
        ] {
            assert!(Typography::parse(&format!("[{rule}]")).is_err(), "{rule}");
        }
    }

    #[test]
    fn replay_observes_host_faces_and_reflows_a_retained_compact_sidebar() {
        use crate::config::LaunchMode;
        use crate::presentation::scene::{LayoutParams, Tuning};
        use crate::protocol::RedrawEvent;
        use crate::replay::{Recorder, replay_capture, scenes_at_step};
        use crate::state::CoreInput;

        let mut recorder = Recorder::new(
            LaunchMode::Owned {
                executable: None,
                args: vec![],
            },
            80,
            24,
            "clean",
            "workshop",
        );
        recorder.record(CoreInput::Tuning {
            value: Tuning {
                compact_sidebar: true,
                ..Tuning::default()
            },
        });
        recorder.record(CoreInput::Presentation {
            layout: LayoutParams {
                font_size_px: 30.0,
                ..LayoutParams::default()
            },
        });
        recorder.record(CoreInput::RedrawBatch {
            events: vec![RedrawEvent::Flush],
        });
        let native = resolve_effective_font(Some("Nugu_Code:h22.5"), None, 1000);
        for rules in [
            r#"[{"role":"sidebar","size":21,"families":["Host only"]}]"#,
            r#"[{"role":"sidebar","italic":true}]"#,
        ] {
            let fonts = Typography::parse(rules)
                .unwrap()
                .resolve(&native, &["Host only".into()]);
            recorder.record(CoreInput::Typography {
                fonts: fonts.into(),
            });
            recorder.record(CoreInput::RedrawBatch {
                events: vec![RedrawEvent::Flush],
            });
        }
        let bytes = serde_json::to_vec(&recorder.finish()).unwrap();
        let run = replay_capture(&serde_json::from_slice(&bytes).unwrap());
        for (step, expected) in [(3, 1.0), (4, 1.4), (5, 1.4), (6, 1.0), (7, 1.0)] {
            let (frame, scene, _) = scenes_at_step(&run, step).unwrap();
            assert_eq!(scene.sidebar.font_scale, expected, "step {step}");
            assert_eq!(scene.editor_rect.x, scene.sidebar.width_px);
            if step == 4 || step == 5 {
                assert_eq!(frame.role_fonts[&Role::Sidebar].families, ["Host only"]);
            }
        }
    }
}
