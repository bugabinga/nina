//! Shared presentation for actionable CLI and desktop failures.

use std::fmt;

use gpui::{
    Div, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Role, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, rgb,
};
use miette::Diagnostic;
use nina_core::config::ConfigSource;
use nina_core::protocol::RefusalReason;
use thiserror::Error;

/// The selected desktop window could not open. No fallback window is opened.
#[derive(Debug, Error, Diagnostic)]
pub enum WindowFailure {
    /// A workspace window could not open, so the editor was not started.
    #[error("Could not open the Nina workspace window")]
    #[diagnostic(
        code(nina::desktop::open_window),
        help("Check your graphical session, or use `nina --check` without a window.")
    )]
    Workspace,
    /// Frame lab could not open. A live workspace, if any, can still be used.
    #[error("Could not open the Frame lab window")]
    #[diagnostic(
        code(nina::desktop::open_window),
        help("Check your graphical session, or use `nina replay` without a window.")
    )]
    FrameLab,
}

/// One report, with the cause, correction and stable code kept separate.
///
/// Rendered from a typed diagnostic without following its source chain: the
/// relevant cause is already in its message and raw sources may contain private data.
pub struct FailureReport {
    summary: String,
    correction: Option<String>,
    code: Option<String>,
}

impl FailureReport {
    /// Builds a presentation from the diagnostic's public, user-facing fields.
    pub fn new(problem: &dyn Diagnostic) -> Self {
        Self {
            summary: problem.to_string(),
            correction: problem.help().map(|value| value.to_string()),
            code: problem.code().map(|value| value.to_string()),
        }
    }

    /// Presents a startup refusal, with a specific edit target if launch configuration chose one.
    pub fn session(reason: &RefusalReason, source: &ConfigSource, attached: bool) -> Self {
        let mut report = Self::new(reason);
        let key = if attached { "server" } else { "nvim" };
        let setting = match source {
            ConfigSource::Cli => format!("--{key}"),
            ConfigSource::Env => format!("NINA_{}", key.to_ascii_uppercase()),
            ConfigSource::ConfigFile(path) => format!("`{key}` in {}", path.display()),
            ConfigSource::Default => return report,
        };
        if let Some(correction) = &mut report.correction {
            use std::fmt::Write as _;
            let _ = write!(correction, " Selected by {setting}.");
        }
        report
    }

    /// Renders a terminal launch refusal with a keyboard and accessibility close action.
    ///
    /// The caller owns finalization and may need to show a separate capture failure before quitting.
    #[must_use]
    pub fn refusal_view(
        &self,
        focus: &FocusHandle,
        close: impl Fn(&mut gpui::App) + Clone + 'static,
    ) -> Stateful<Div> {
        let key_close = close.clone();
        let click_close = close.clone();
        div()
            .id("launch-refusal")
            .role(Role::Application)
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_start()
            .p_4()
            .bg(rgb(0x0033_262b))
            .text_color(gpui::white())
            .child(self.notice())
            .child(
                div()
                    .id("close-refusal")
                    .role(Role::Button)
                    .aria_label("Close Nina")
                    .track_focus(focus)
                    .tab_stop(true)
                    .mt_4()
                    .px_3()
                    .py_1()
                    .border_1()
                    .border_color(rgb(0x009b_8490))
                    .focus_visible(|style| style.border_color(gpui::white()))
                    .cursor_pointer()
                    .on_key_down(move |event, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | "escape") {
                            key_close(cx);
                        }
                    })
                    .on_click(move |_, _, cx| click_close(cx))
                    .on_a11y_action(gpui::accesskit::Action::Click, move |_, _, cx| close(cx))
                    .child("Close Nina"),
            )
    }

    fn notice(&self) -> impl IntoElement + use<> {
        div()
            .id("failure-report")
            .role(Role::Alert)
            .aria_label(self.to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .whitespace_normal()
            .child(
                div()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.summary.clone()),
            )
            .children(self.correction.clone())
            .children(self.code.clone().map(|code| div().text_sm().child(code)))
    }
}

impl fmt::Display for FailureReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.summary)?;
        if let Some(correction) = &self.correction {
            write!(out, "\n{correction}")?;
        }
        if let Some(code) = &self.code {
            write!(out, "\n{code}")?;
        }
        Ok(())
    }
}
