//! Ordered launch declarations and host-independent decisions for grid and chrome text.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::font::{EffectiveFont, GridFace};
use crate::presentation::scene::FloatRole;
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
    }

    fn apply(&self, base: &RoleFont, installed: &[String]) -> RoleFont {
        let mut font = base.clone();
        if let Some(requested) = &self.families {
            let mut available = Vec::new();
            for name in requested {
                if let Some(canonical) = installed.iter().find(|f| f.eq_ignore_ascii_case(name))
                    && !available.contains(canonical)
                {
                    available.push(canonical.clone());
                }
            }
            if !available.is_empty() {
                font.families = available;
            }
        }
        font.explicit_size = self.size.is_some() || self.scale.is_some();
        font.size_px = self.size.map_or_else(
            || {
                self.scale
                    .map_or(base.size_px, |pct| base.size_px * f32::from(pct) / 100.0)
            },
            f32::from,
        );
        font.face.bold = self.bold.unwrap_or(base.face.bold);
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
                    if role != Role::Editor && patch.linespace.is_some() {
                        return Err("only editor controls shared grid linespace".into());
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
            families,
            size_px: native.size_px,
            explicit_size: false,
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
            if role != Role::Editor {
                fonts.insert(role, rule.apply(&editor, installed));
            }
        }
        fonts.insert(Role::Editor, editor);
        fonts
    }
}

/// Host-selected choices captured together; missing roles use the editor.
pub type RoleFonts = BTreeMap<Role, RoleFont>;

/// Effective ink choices, independent of host enumeration during replay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoleFont {
    /// Primary family followed by available configured fallbacks.
    pub families: Vec<String>,
    /// Logical pixels before per-span fitting and chrome hierarchy.
    pub size_px: f32,
    /// A role-specific absolute or relative size wins over compact sizing.
    pub explicit_size: bool,
    /// Shared grid row padding in logical pixels.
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
    fn invalid_declarations_fail_at_launch() {
        for rule in [
            r#"{"role":"editor","size":0}"#,
            r#"{"role":"terminal","size":16,"scale":90}"#,
            r#"{"role":"signature","use":"undefined"}"#,
            r#"{"role":"hover","families":[" "]}"#,
            r#"{"role":"typo"}"#,
            r#"{"role":"editor","szie":15}"#,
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
