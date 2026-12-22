//! Transient feedback uses only published editor observations and recorded elapsed time.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::state::GridPlacement;

use super::motion::TileMotion;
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
    /// Maximum lifetime of a bell or edit accent, including any stagger.
    pub const ACCENT_MS: u16 = 180;
    /// Fade time for a typed glyph after its share of the stagger.
    pub const TYPING_MS: u16 = 120;
    const STAGGER_MS: u16 = Self::ACCENT_MS - Self::TYPING_MS;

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

/// Visual feedback from a published Neovim bell event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BellFeedback {
    /// A fixed workspace badge, held at constant opacity until expiry.
    Marker {
        /// Elapsed milliseconds since the bell or since settling a ripple.
        marker_age_ms: u16,
    },
    /// A ripple anchored to the cursor cell at bell publication.
    Ripple(Pulse),
}

impl BellFeedback {
    const MARKER_MS: u16 = 600;

    pub(crate) fn settle(&mut self) {
        if matches!(self, Self::Ripple(_)) {
            *self = Self::Marker { marker_age_ms: 0 };
        }
    }
}

/// Time from the latest structural change to its settled pose.
pub(crate) const STRUCTURAL_MS: u16 = 144;

pub(crate) fn remaining(age: u16, duration: u16) -> f32 {
    (1.0 - f32::from(age.min(duration)) / f32::from(duration)).powi(3)
}

/// A float translation in cell units, relative to its latest reported placement.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FloatTranslation {
    offset: [f32; 2],
    age_ms: u16,
}

impl FloatTranslation {
    /// Visible displacement `(column, row)` without changing dimensions or order.
    pub fn offset(self) -> [f32; 2] {
        self.offset
            .map(|d| d * remaining(self.age_ms, STRUCTURAL_MS))
    }
}

/// Signed cell difference for the presentation coordinate space.
#[expect(
    clippy::cast_precision_loss,
    reason = "grid positions fit logical pixel precision"
)]
pub(crate) fn cell_delta(a: u32, b: u32) -> f32 {
    (i64::from(a) - i64::from(b)) as f32
}

/// A bounded set of presentation-only transients. Never changes the input cursor.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedbackClock {
    /// Host preference recorded alongside the frame for Auto motion.
    pub reduce_motion: bool,
    /// Published redraws awaiting a host paint when this frame replaced its predecessor.
    pub backlog: usize,
    /// Cursor position before a move within one editor window.
    pub jump: Option<Pulse>,
    /// Bell feedback retained until its recorded elapsed time expires.
    pub bell: Option<BellFeedback>,
    /// Phase within a 1200 ms busy sweep.
    pub sweep_ms: u16,
    /// Localized changed cells or typed cells, in publication order.
    pub cells: Vec<Pulse>,
    /// Floating grid edge accents and their elapsed times. No retained pixels.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub float_edges: BTreeMap<u64, u16>,
    /// Ongoing same-window translations, keyed by live grid.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub float_moves: BTreeMap<u64, FloatTranslation>,
    /// Nonzero origins of floating grids from the last paint, keyed by grid.
    #[serde(default)]
    pub origins: Vec<CursorPosition>,
    /// Current tiled transition; never retains cell contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tiles: Option<TileMotion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    glide: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inspection: Option<super::interline::Inspection>,
    /// Per-grid handoff accent. Focus itself is always the published cursor grid.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    focus: BTreeMap<u64, FocusPulse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completion_age: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct FocusPulse {
    start: f32,
    peak: f32,
    age: u16,
}

const FOCUS_MS: u16 = 84;
const COMPLETION_EDGE_MS: u16 = 120;
const TRAIL_MS: u16 = 144;

impl FocusPulse {
    fn opacity(self) -> f32 {
        let t = f32::from(self.age) / f32::from(FOCUS_MS);
        self.start * (1.0 - t) + self.peak * (4.0 * t * (1.0 - t))
    }
}

impl FeedbackClock {
    /// Accent intensity for a live tiled grid, independent of the current focus cue.
    pub fn focus_emphasis(&self, grid: u64) -> f32 {
        self.focus.get(&grid).map_or(0.0, |p| p.opacity())
    }

    pub(crate) fn cursor_displacement(&self, duration_ms: u16) -> Option<[f32; 2]> {
        let progress = self.jump?.remaining(duration_ms).powi(3);
        Some(self.glide?.map(|distance| distance * progress))
    }

    /// Opening-edge intensity, independent of the completion list's paint and hit bounds.
    pub fn completion_emphasis(&self) -> f32 {
        self.completion_age
            .map_or(0.0, |age| remaining(age, COMPLETION_EDGE_MS))
    }

    pub(crate) fn publish_completion(
        previous: &PresentedFrame,
        frame: &mut PresentedFrame,
        opened: bool,
    ) {
        // Refreshes can invalidate indices without reopening the visual surface.
        let usable = frame.popupmenu.as_ref().is_some_and(|menu| {
            !menu.items.is_empty()
                && (menu.grid == -1
                    || u64::try_from(menu.grid).is_ok_and(|grid| frame.grids.contains_key(&grid)))
        });
        if usable
            && frame.tuning.motion_duration_ms == 0
            && !frame.high_contrast
            && frame.feedback.decorative(frame.tuning.motion_mode)
            && frame.feedback.backlog < super::scene::LOAD_SHED_BACKLOG_THRESHOLD
        {
            frame.feedback.completion_age = if opened {
                Some(0)
            } else {
                previous.feedback.completion_age
            };
        }
    }

    pub(crate) fn geometry_active(&self) -> bool {
        self.completion_age.is_some()
            || self.tiles.is_some()
            || self
                .inspection
                .is_some_and(super::interline::Inspection::active)
            || !self.focus.is_empty()
            || !self.float_edges.is_empty()
            || !self.float_moves.is_empty()
    }

    fn publish_focus(
        &mut self,
        previous: &PresentedFrame,
        frame_cursor: Option<CursorPosition>,
        placements: &BTreeMap<u64, GridPlacement>,
        interrupted: &BTreeSet<u64>,
        tab_changed: bool,
    ) {
        let Some(next) = frame_cursor
            .and_then(|c| placements.get(&c.grid))
            .filter(|p| !p.floating)
        else {
            return;
        };
        let prior = previous
            .cursor
            .and_then(|c| previous.placements.get(&c.grid))
            .filter(|p| !p.floating);
        let same_identity = |p: &GridPlacement| {
            !interrupted.contains(&p.grid)
                && placements
                    .get(&p.grid)
                    .is_some_and(|q| !q.floating && p.win == q.win)
        };
        if !tab_changed && prior.is_some_and(|p| p.grid == next.grid && same_identity(p)) {
            self.focus.extend(
                previous
                    .feedback
                    .focus
                    .iter()
                    .filter(|(grid, _)| previous.placements.get(grid).is_some_and(same_identity))
                    .map(|(&grid, &pulse)| (grid, pulse)),
            );
        } else if previous.editor_flush_index != 0
            && (tab_changed || prior.is_some_and(same_identity))
        {
            let start = |grid| {
                if tab_changed {
                    0.0
                } else {
                    previous.feedback.focus_emphasis(grid)
                }
            };
            if let Some(prior) = prior.filter(|p| !tab_changed && same_identity(p)) {
                self.focus.insert(
                    prior.grid,
                    FocusPulse {
                        start: previous
                            .feedback
                            .focus
                            .get(&prior.grid)
                            .map_or(0.16, |pulse| pulse.opacity()),
                        peak: 0.0,
                        age: 0,
                    },
                );
            }
            self.focus.insert(
                next.grid,
                FocusPulse {
                    start: start(next.grid),
                    peak: 0.65,
                    age: 0,
                },
            );
        }
    }
    /// True when the current policy permits decorative motion.
    pub fn decorative(&self, mode: MotionMode) -> bool {
        match mode {
            MotionMode::Full => true,
            MotionMode::Auto => !self.reduce_motion,
            MotionMode::None | MotionMode::Reduced => false,
        }
    }

    pub(crate) fn settle_geometry(&mut self) {
        self.float_edges.clear();
        self.float_moves.clear();
        self.completion_age = None;
        self.tiles = None;
        self.inspection = None;
        self.focus.clear();
    }

    fn publish_floats(
        previous: &PresentedFrame,
        frame: &mut PresentedFrame,
        seen: &mut BTreeMap<u64, i64>,
        interrupted: &BTreeSet<u64>,
        settle: bool,
    ) {
        let clock = &mut frame.feedback;
        let permitted = !settle
            && !frame.high_contrast
            && clock.decorative(frame.tuning.motion_mode)
            && clock.backlog < super::scene::LOAD_SHED_BACKLOG_THRESHOLD
            && previous.editor_flush_index != 0
            && previous.tabline.current_tab == frame.tabline.current_tab;
        let floats = frame.placements.values().filter(|p| p.floating);
        let order = |p: &GridPlacement| (p.zindex, p.compindex, p.grid);
        let same = |p: &GridPlacement| {
            previous
                .placements
                .get(&p.grid)
                .filter(|old| old.floating && old.win == p.win && !interrupted.contains(&p.grid))
        };
        for p in floats.clone() {
            let known = seen.insert(p.grid, p.win) == Some(p.win);
            if !permitted {
                continue;
            }
            let role = frame.ui2_windows.role(p.win);
            let Some(old) = same(p) else {
                if !known || role.is_some() {
                    clock.float_edges.insert(p.grid, 0);
                }
                continue;
            };
            let changes_depth = order(old) != order(p)
                && floats.clone().any(|other| {
                    p.grid != other.grid
                        && order(p) > order(other)
                        && same(other).is_some_and(|prior| order(old) < order(prior))
                        && p.screen_col < other.screen_col.saturating_add(other.width)
                        && other.screen_col < p.screen_col.saturating_add(p.width)
                        && p.screen_row < other.screen_row.saturating_add(other.height)
                        && other.screen_row < p.screen_row.saturating_add(p.height)
                });
            let changes_role_geometry =
                role.is_some() && (old.width, old.height) != (p.width, p.height);
            let pager_focus = role == Some(super::scene::FloatRole::Pager)
                && previous.cursor.is_some_and(|c| c.grid == p.grid)
                    != frame.cursor.is_some_and(|c| c.grid == p.grid);
            let command_input_began = role == Some(super::scene::FloatRole::Command)
                && !previous.mode.starts_with("cmdline")
                && frame.mode.starts_with("cmdline");
            if changes_depth || changes_role_geometry || pager_focus || command_input_began {
                clock.float_edges.insert(p.grid, 0);
            } else if let Some(&age) = previous.feedback.float_edges.get(&p.grid) {
                clock.float_edges.insert(p.grid, age);
            }
            if role.is_none() && (old.width, old.height) == (p.width, p.height) {
                let prior = previous.feedback.float_moves.get(&p.grid).copied();
                let delta = [
                    cell_delta(old.screen_col, p.screen_col),
                    cell_delta(old.screen_row, p.screen_row),
                ];
                if (old.screen_col, old.screen_row) != (p.screen_col, p.screen_row) {
                    let [x, y] = prior.map_or([0.0; 2], FloatTranslation::offset);
                    clock.float_moves.insert(
                        p.grid,
                        FloatTranslation {
                            offset: [x + delta[0], y + delta[1]],
                            age_ms: 0,
                        },
                    );
                } else if let Some(prior) = prior {
                    clock.float_moves.insert(p.grid, prior);
                }
            }
        }
    }

    pub(crate) fn publish(
        previous: &PresentedFrame,
        painted: Option<&PresentedFrame>,
        frame: &mut PresentedFrame,
        seen_floats: &mut BTreeMap<u64, i64>,
        interrupted: &BTreeSet<u64>,
        settle_geometry: bool,
        dragging: bool,
    ) {
        Self::publish_floats(previous, frame, seen_floats, interrupted, settle_geometry);
        let inspection = previous
            .feedback
            .inspection
            .filter(|p| !p.interrupted(frame, interrupted));
        Self::update_inspection(inspection, frame, !settle_geometry && !dragging);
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
        // A buffer replacement may retain the exact tiled window and grid. Its
        // previous caret still belongs to different text and must not lead a glide.
        let same_buffer = previous.tabline.current_tab == frame.tabline.current_tab
            && previous.tabline.current_buffer == frame.tabline.current_buffer;
        let before = previous.cursor.filter(|&c| same_buffer && same_window(c));
        let moved = before
            .zip(frame.cursor)
            .filter(|(a, b)| a.grid == b.grid && a != b);
        if mode != MotionMode::None
            && !frame.busy
            && !previous.busy
            && !frame.mode.starts_with("insert")
            && !frame.mode.starts_with("visual")
        {
            clock.jump = if let Some((a, b)) = moved {
                let [x, y] = previous
                    .feedback
                    .cursor_displacement(frame.tuning.cursor_glide_ms)
                    .unwrap_or([0.0; 2]);
                clock.glide = Some([x + cell_delta(a.col, b.col), y + cell_delta(a.row, b.row)]);
                Some(Pulse::new(a))
            } else if before.is_some() && before == frame.cursor {
                clock.glide = previous.feedback.glide;
                previous.feedback.jump
            } else {
                None
            };
        }
        let decorative = clock.decorative(mode)
            && clock.backlog < super::scene::LOAD_SHED_BACKLOG_THRESHOLD
            && !frame.high_contrast;
        if effects.bell_ripple {
            let rang = frame.bell_count != previous.bell_count
                || frame.visual_bell_count != previous.visual_bell_count;
            clock.bell = if rang {
                if decorative {
                    frame.cursor.map(|c| BellFeedback::Ripple(Pulse::new(c)))
                } else {
                    Some(BellFeedback::Marker { marker_age_ms: 0 })
                }
            } else {
                previous.feedback.bell
            };
            if !decorative && let Some(bell) = &mut clock.bell {
                bell.settle();
            }
            if frame.busy && matches!(clock.bell, Some(BellFeedback::Marker { .. })) {
                clock.bell = None;
            }
        }
        if !decorative {
            return;
        }
        if !settle_geometry {
            frame.feedback.tiles = TileMotion::observe(previous, frame, interrupted, dragging);
            if effects.focus_dim {
                frame.feedback.publish_focus(
                    previous,
                    frame.cursor,
                    &frame.placements,
                    interrupted,
                    previous.tabline.current_tab != frame.tabline.current_tab,
                );
            }
        }
        let clock = &mut frame.feedback;
        if frame.busy && effects.busy_shimmer {
            clock.sweep_ms = previous.feedback.sweep_ms;
        }
        let insert = frame.mode.starts_with("insert");
        let cell_limit = usize::from(frame.tuning.glow_cell_limit);
        if !same_buffer
            || frame.changed_cells.len() > cell_limit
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
                let sweep = span.saturating_mul(16).min(u32::from(Pulse::STAGGER_MS));
                let stagger = u16::try_from(u64::from(index) * u64::from(sweep) / u64::from(span))
                    .unwrap_or(Pulse::STAGGER_MS);
                pulse.delay_ms = pending.saturating_add(stagger).min(Pulse::STAGGER_MS);
            }
            clock.cells.push(pulse);
        }
        if clock.cells.len() > cell_limit {
            clock.cells.clear();
        }
    }

    pub(crate) fn update_inspection(
        previous: Option<super::interline::Inspection>,
        frame: &mut PresentedFrame,
        animate: bool,
    ) {
        let animate = animate
            && frame.feedback.decorative(frame.tuning.motion_mode)
            && frame.feedback.backlog < super::scene::LOAD_SHED_BACKLOG_THRESHOLD;
        frame.feedback.inspection = super::interline::Inspection::update(previous, frame, animate);
        if frame.feedback.inspection.is_some() {
            frame.feedback.tiles = None;
        }
    }

    pub(crate) fn tick(&mut self, delta_ms: u64, busy: bool, insert: bool, cursor_glide_ms: u16) {
        let delta = u16::try_from(delta_ms).unwrap_or(u16::MAX);
        self.completion_age = self
            .completion_age
            .map(|age| age.saturating_add(delta))
            .filter(|&age| age < COMPLETION_EDGE_MS);
        let advance_age = |age: &mut u16| {
            *age = age.saturating_add(delta);
            *age < STRUCTURAL_MS
        };
        if self
            .inspection
            .as_mut()
            .is_some_and(|motion| !motion.tick(delta))
        {
            self.inspection = None;
        }
        self.float_edges.retain(|_, age| advance_age(age));
        self.float_moves.retain(|_, mv| advance_age(&mut mv.age_ms));
        self.focus.retain(|_, p| {
            p.age = p.age.saturating_add(delta);
            p.age < FOCUS_MS
        });
        if self.tiles.as_mut().is_some_and(|tiles| !tiles.tick(delta)) {
            self.tiles = None;
        }
        let advance = |p: &mut Pulse, duration| {
            let hold = p.delay_ms.min(delta);
            p.delay_ms -= hold;
            p.age_ms = p.age_ms.saturating_add(delta - hold);
            p.age_ms < duration
        };
        if busy {
            self.sweep_ms = (self.sweep_ms + delta % 1200) % 1200;
        }
        // The same pulse drives the bounded decorative trail and independent glide.
        if self
            .jump
            .as_mut()
            .is_some_and(|p| !advance(p, cursor_glide_ms.max(TRAIL_MS)))
        {
            self.jump = None;
            self.glide = None;
        }
        if self.bell.as_mut().is_some_and(|bell| match bell {
            BellFeedback::Ripple(p) => !advance(p, Pulse::ACCENT_MS),
            BellFeedback::Marker { marker_age_ms } => {
                *marker_age_ms = marker_age_ms.saturating_add(delta);
                *marker_age_ms >= BellFeedback::MARKER_MS
            }
        }) {
            self.bell = None;
        }
        let fade_ms = if insert {
            Pulse::TYPING_MS
        } else {
            Pulse::ACCENT_MS
        };
        self.cells.retain_mut(|p| advance(p, fade_ms));
    }
}
