//! Transient feedback uses only published editor observations and recorded elapsed time.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

use super::sidebar::Rgb;
use crate::protocol::HlAttr;
use crate::state::{Grid, GridPlacement};

use super::scene::MotionMode;
use crate::state::{CursorPosition, PresentedFrame};

/// Start point and virtual age of a cursor-relative effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pulse {
    /// Original editor cell, not a sampled pixel position.
    pub origin: CursorPosition,
    /// Elapsed milliseconds of the effect after its optional typing delay.
    pub age_ms: u16,
    /// Time left before this cell starts returning to its normal color.
    #[serde(default)]
    pub delay_ms: u16,
}

impl Pulse {
    fn new(origin: CursorPosition) -> Self {
        Self {
            origin,
            age_ms: 0,
            delay_ms: 0,
        }
    }

    /// Fraction remaining, clamped to the unit interval. Zero duration settles immediately.
    pub fn remaining(self, duration_ms: u16) -> f32 {
        if duration_ms == 0 {
            return 0.0;
        }
        1.0 - f32::from(self.age_ms.min(duration_ms)) / f32::from(duration_ms)
    }
}

/// Virtual time from publishing a new floating window to its settled bounds.
pub(crate) const FLOAT_OPEN_MS: u16 = 160;

/// Visual remnant of a dismissed plugin float. Never a source of input or accessible controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FadingFloat {
    /// Last painted geometry in protocol cells.
    pub placement: GridPlacement,
    /// First painted row and column of this grid.
    pub start: (u32, u32),
    /// Only this grid survives dismissal, never a chain of complete frames.
    pub cells: Arc<Grid>,
    /// Original highlight definitions, unaffected by later theme changes.
    pub attrs: Arc<BTreeMap<u64, HlAttr>>,
    /// Fallback foreground and panel background at the last paint.
    pub colors: (Rgb, Rgb),
    age_ms: u16,
}

impl FadingFloat {
    /// Remaining opacity on the virtual clock.
    pub fn opacity(&self) -> f32 {
        1.0 - f32::from(self.age_ms) / f32::from(FLOAT_OPEN_MS)
    }
}

/// A bounded set of presentation-only transients. Never changes the input cursor.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackClock {
    /// Host preference recorded alongside the frame for Auto motion.
    pub reduce_motion: bool,
    /// Published redraws awaiting a host paint when this frame replaced its predecessor.
    pub backlog: usize,
    /// Cursor position before a move within one editor window.
    pub jump: Option<Pulse>,
    /// Cursor position at bell publication.
    pub bell: Option<Pulse>,
    /// Phase within a 1200 ms busy sweep.
    pub sweep_ms: u16,
    /// Localized changed cells or typed cells, in publication order.
    pub cells: Vec<Pulse>,
    /// Grid and elapsed milliseconds for each newly published floating window.
    #[serde(default)]
    pub opening: Vec<(u64, u16)>,
    /// Retired cells that still need a paint, ordered back to front.
    #[serde(default)]
    pub fading: Vec<FadingFloat>,
    /// Nonzero origins of floating grids from the last paint, keyed by grid.
    #[serde(default)]
    pub origins: Vec<CursorPosition>,
}

impl FeedbackClock {
    /// True when the current policy permits decorative motion.
    pub fn decorative(&self, mode: MotionMode) -> bool {
        match mode {
            MotionMode::Full => true,
            MotionMode::Auto => !self.reduce_motion,
            MotionMode::None | MotionMode::Reduced => false,
        }
    }

    pub(crate) fn publish(
        previous: &PresentedFrame,
        painted: Option<&PresentedFrame>,
        frame: &mut PresentedFrame,
    ) {
        let clock = &mut frame.feedback;
        if let Some(painted) = painted {
            clock
                .origins
                .extend(painted.feedback.origins.iter().copied().filter(|origin| {
                    frame.placements.get(&origin.grid).is_some_and(|p| {
                        p.floating
                            && painted
                                .placements
                                .get(&origin.grid)
                                .is_some_and(|old| old.win == p.win)
                    })
                }));
        }
        let mode = frame.tuning.motion_mode;
        let effects = frame.tuning.effects;
        let same_window = |c: CursorPosition| {
            frame.placements.get(&c.grid).is_some_and(|p| {
                !p.floating
                    && previous.placements.get(&c.grid) == Some(p)
                    && !frame.scroll.contains_key(&c.grid)
            })
        };
        let before = previous.cursor.filter(|&c| same_window(c));
        let moved = before
            .zip(frame.cursor)
            .filter(|(a, b)| a.grid == b.grid && a != b);
        if mode != MotionMode::None && !frame.busy && !previous.busy {
            clock.jump = if let Some((a, _)) = moved {
                Some(Pulse::new(a))
            } else if before.is_some() && before == frame.cursor {
                previous.feedback.jump
            } else {
                None
            };
        }
        if !clock.decorative(mode)
            || clock.backlog >= super::scene::LOAD_SHED_BACKLOG_THRESHOLD
            || frame.high_contrast
        {
            return;
        }
        let absent = |grid: &u64| {
            !frame.placements.contains_key(grid) && !frame.external_windows.contains_key(grid)
        };
        clock.fading.extend(
            previous
                .feedback
                .fading
                .iter()
                .filter(|f| absent(&f.placement.grid))
                .cloned(),
        );
        if let Some(painted) = painted.filter(|p| !p.high_contrast) {
            for p in painted.placements.values().filter(|p| p.floating) {
                if p.anchor_grid.is_some()
                    && painted.ui2_windows.role(p.win).is_none()
                    && absent(&p.grid)
                    && previous
                        .placements
                        .get(&p.grid)
                        .is_some_and(|last| last.win == p.win)
                    && let Some(cells) = painted.grids.get(&p.grid)
                {
                    clock.fading.push(FadingFloat {
                        placement: p.clone(),
                        start: painted
                            .feedback
                            .origins
                            .iter()
                            .find(|c| c.grid == p.grid)
                            .map_or((0, 0), |c| (c.row, c.col)),
                        cells: Arc::clone(cells),
                        attrs: Arc::clone(&painted.hl_attrs),
                        colors: super::scene::float_colors(painted),
                        age_ms: 0,
                    });
                }
            }
            clock
                .fading
                .sort_by_key(|f| (f.placement.zindex, f.placement.compindex));
        }
        if previous.flush_index != 0 {
            for p in frame.placements.values().filter(|p| p.floating) {
                if previous
                    .placements
                    .get(&p.grid)
                    .is_some_and(|old| old.floating && old.win == p.win)
                {
                    if let Some(age) = previous
                        .feedback
                        .opening
                        .iter()
                        .find(|(grid, _)| *grid == p.grid)
                    {
                        clock.opening.push(*age);
                    }
                } else {
                    clock.opening.push((p.grid, 0));
                }
            }
        }
        if frame.busy && effects.busy_shimmer {
            clock.sweep_ms = previous.feedback.sweep_ms;
        }
        if effects.bell_ripple {
            clock.bell = if frame.bell_count != previous.bell_count
                || frame.visual_bell_count != previous.visual_bell_count
            {
                frame.cursor.map(Pulse::new)
            } else {
                previous.feedback.bell
            };
        }
        let insert = frame.mode.starts_with("insert");
        let cell_limit = usize::from(frame.tuning.glow_cell_limit);
        if frame.changed_cells.len() > cell_limit
            || (insert && !effects.typing_ghost)
            || (!insert && !effects.change_glow)
        {
            return;
        }
        if previous.mode == frame.mode {
            clock.cells.extend(
                previous
                    .feedback
                    .cells
                    .iter()
                    .copied()
                    .filter(|p| same_window(p.origin)),
            );
        }
        // A later flush may arrive before the first tick of the previous burst.
        let pending = clock.cells.iter().map(|p| p.delay_ms).max().unwrap_or(0);
        for &(grid, row, col) in &frame.changed_cells {
            let origin = CursorPosition { grid, row, col };
            if !same_window(origin) {
                continue;
            }
            clock.cells.retain(|p| p.origin != origin);
            let mut pulse = Pulse::new(origin);
            if insert {
                let Some((a, b)) = moved.filter(|(a, b)| {
                    a.grid == grid && a.row == row && b.row == row && (a.col..b.col).contains(&col)
                }) else {
                    continue;
                };
                // Stagger a coalesced advance by column, not grid_line arrival order.
                // Both halves of a wide glyph share the leading cell's clock.
                let continuation = frame
                    .grids
                    .get(&grid)
                    .and_then(|g| g.cell(row, col))
                    .is_some_and(|cell| cell.text.is_empty());
                let index = (col - a.col).saturating_sub(u32::from(continuation));
                let span = b.col - a.col;
                let sweep = span.saturating_mul(16).min(100);
                let stagger = u16::try_from(u64::from(index) * u64::from(sweep) / u64::from(span))
                    .unwrap_or(100);
                pulse.delay_ms = pending.saturating_add(stagger).min(100);
            }
            clock.cells.push(pulse);
        }
        if clock.cells.len() > cell_limit {
            clock.cells.clear();
        }
    }

    pub(crate) fn tick(&mut self, delta_ms: u64, busy: bool, insert: bool, cursor_glide_ms: u16) {
        let delta = u16::try_from(delta_ms).unwrap_or(u16::MAX);
        self.fading.retain_mut(|f| {
            f.age_ms = f.age_ms.saturating_add(delta);
            f.age_ms < FLOAT_OPEN_MS
        });
        self.opening.retain_mut(|(_, age)| {
            *age = age.saturating_add(delta);
            *age < FLOAT_OPEN_MS
        });
        let advance = |p: &mut Pulse, duration| {
            let hold = p.delay_ms.min(delta);
            p.delay_ms -= hold;
            p.age_ms = p.age_ms.saturating_add(delta - hold);
            p.age_ms < duration
        };
        if busy {
            self.sweep_ms = (self.sweep_ms + delta % 1200) % 1200;
        }
        // The same pulse drives the 260 ms decorative trail and the independent glide.
        if self
            .jump
            .as_mut()
            .is_some_and(|p| !advance(p, cursor_glide_ms.max(260)))
        {
            self.jump = None;
        }
        if self.bell.as_mut().is_some_and(|p| !advance(p, 700)) {
            self.bell = None;
        }
        self.cells
            .retain_mut(|p| advance(p, if insert { 190 } else { 900 }));
    }
}
