//! Short-lived visual offsets. Nvim owns the viewport, including folds and wrapped lines.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::scene::{MotionMode, Tuning};
use crate::state::{Grid, PresentedFrame, ViewportState, scroll_window};

/// One window's displacement from its published grid, in displayed rows.
/// The host feeds fractional wheel input and elapsed time, never a guessed buffer line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrollMotion {
    win: i64,
    rows: f32,
    age_ms: u64,
    // Time between overlapping editor displacements, never a frame count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_ms: Option<u16>,
    outgoing: Option<Arc<Grid>>,
}

impl ScrollMotion {
    /// A trackpad gesture retains the fractional part briefly before settling.
    pub(crate) fn wheel(win: i64, rows: f32) -> Self {
        Self {
            win,
            rows: rows.clamp(-1.0, 1.0),
            age_ms: 0,
            interval_ms: None,
            outgoing: None,
        }
    }

    pub(crate) fn tick(&mut self, delta_ms: u64, tuning: Tuning) -> bool {
        self.age_ms = self.age_ms.saturating_add(delta_ms);
        self.active(tuning)
    }

    pub(crate) fn active(&self, tuning: Tuning) -> bool {
        tuning.motion_mode != MotionMode::None
            && self.age_ms < self.hold_ms(tuning) + u64::from(tuning.scroll_settle_ms)
    }

    fn hold_ms(&self, tuning: Tuning) -> u64 {
        if self.outgoing.is_none() {
            u64::from(tuning.scroll_hold_ms)
        } else {
            0
        }
    }

    fn rows(&self, tuning: Tuning) -> f32 {
        let Some(elapsed) = self.age_ms.checked_sub(self.hold_ms(tuning)) else {
            return self.rows;
        };
        let duration = tuning.scroll_settle_ms;
        if duration == 0 {
            return 0.0;
        }
        let elapsed = u16::try_from(elapsed).unwrap_or(duration).min(duration);
        let remaining = 1.0 - f32::from(elapsed) / f32::from(duration);
        // Starting every repeat from the entire previous grid hides the newest
        // row indefinitely under continuous input. Shorten only the visible
        // offset, not the old grid's alignment with the new one.
        let interval = self.interval_ms.unwrap_or(duration).min(duration);
        let fraction = f32::from(interval) / f32::from(duration);
        self.rows * fraction * remaining.powi(3)
    }

    pub(crate) fn viewport(
        previous: &PresentedFrame,
        grid: u64,
        next: ViewportState,
    ) -> Option<Self> {
        let old = previous.viewports.get(&grid)?;
        if old.win != next.win
            || scroll_window(&previous.placements, &previous.external_windows, grid)
                != Some(next.win)
        {
            return None;
        }
        let active = previous.scroll.get(&grid).filter(|s| s.win == next.win);
        let delta = next.scroll_delta.unwrap_or(0);
        // Wheel requests already moved the presentation. Do not animate their acknowledgement.
        if delta == 0 || active.is_some_and(|s| s.outgoing.is_none()) {
            return active.cloned();
        }
        // Keep overlapping rows aligned. For jumps beyond a screen the delta
        // is approximate; only the old viewport can supply outgoing rows.
        let old_grid = previous.grids.get(&grid)?;
        let margins = previous
            .viewport_margins
            .get(&grid)
            .copied()
            .unwrap_or_default();
        let height = old_grid
            .height
            .saturating_sub(margins.top)
            .saturating_sub(margins.bottom);
        let limit = i64::from(height).min(i64::from(i16::MAX));
        let shift = i16::try_from(delta.clamp(-limit, limit)).unwrap_or_default();
        Some(Self {
            win: next.win,
            rows: -f32::from(shift),
            age_ms: 0,
            interval_ms: active.and_then(|s| u16::try_from(s.age_ms).ok()),
            outgoing: Some(Arc::clone(old_grid)),
        })
    }

    /// Rows still leaving the viewport during editor-driven scroll and their
    /// displacement from the *new* grid. They are historical, never input targets.
    pub fn outgoing(&self) -> Option<(&Grid, f32)> {
        Some((self.outgoing.as_deref()?, self.rows))
    }

    pub(crate) fn matches(&self, win: i64) -> bool {
        self.win == win
    }

    pub(crate) fn offset(
        &self,
        frame: &PresentedFrame,
        grid: u64,
        viewport_rows: std::ops::Range<u32>,
        line_height: f32,
    ) -> f32 {
        let std::ops::Range { start: top, end } = viewport_rows;
        if top >= end {
            return 0.0;
        }
        let mut rows = self.rows(frame.tuning);
        if let Some(vp) = frame.viewports.get(&grid) {
            if rows > 0.0 && vp.line_count.is_some_and(|count| vp.botline >= count) {
                return 0.0;
            }
            if self.outgoing.is_none() && rows < 0.0 && vp.topline == 0 {
                rows *= 0.3;
            }
        }
        if let Some(c) = frame
            .cursor
            .filter(|c| c.grid == grid && (top..end).contains(&c.row))
        {
            let above = u16::try_from(c.row - top).unwrap_or(u16::MAX);
            let below = u16::try_from(end - 1 - c.row).unwrap_or(u16::MAX);
            rows = rows.clamp(-f32::from(below), f32::from(above));
        }
        rows * line_height
    }
}
