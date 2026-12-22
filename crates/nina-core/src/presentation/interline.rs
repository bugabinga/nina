//! A temporary gap lent by verified, unused viewport rows.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::feedback::{STRUCTURAL_MS, remaining};
use super::motion::TilePiece;
use super::scene::{CellMetrics, PresentationMemory, PresentationScene, Rect};
use crate::state::{GridPlacement, InspectionAnchor, PresentedFrame, WindowKind};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Inspection {
    source: u64,
    preview: u64,
    preview_win: i64,
    preview_buffer: i64,
    tab: i64,
    anchor: InspectionAnchor,
    region: [u32; 4],
    left: u32,
    width: u32,
    height: u32,
    above: bool,
    closing: bool,
    age: u16,
    from: f32,
}

fn region(p: &GridPlacement) -> [u32; 4] {
    [p.screen_col, p.screen_row, p.width, p.height]
}

pub(crate) fn allowed(frame: &PresentedFrame) -> bool {
    frame.editable
        && frame.tuning.effects.interline
        && !frame.high_contrast
        && !frame.busy
        && frame.popupmenu.is_none()
        && frame.ime.preedit.is_none()
        && !frame.mode.starts_with("visual")
        && !frame.mode.starts_with("cmdline")
}

impl Inspection {
    // Use real window and buffer identities. A physical row remains the same cut
    // when the builtin signature cycles emphasis or the argument column changes.
    fn same_cut(self, other: Self) -> bool {
        self.tab == other.tab
            && self.source == other.source
            && self.preview == other.preview
            && self.preview_win == other.preview_win
            && self.preview_buffer == other.preview_buffer
            && self.anchor.window == other.anchor.window
            && self.anchor.buffer == other.anchor.buffer
            && self.anchor.row == other.anchor.row
            && self.anchor.topline == other.anchor.topline
            && self.region == other.region
            && self.height == other.height
            && self.width == other.width
    }

    fn source_is_current(self, frame: &PresentedFrame) -> bool {
        frame.tabline.current_tab == self.tab
            && frame.placements.get(&self.source).is_some_and(|p| {
                !p.floating && p.win == self.anchor.window && region(p) == self.region
            })
            && frame
                .split_buffers
                .get(&self.anchor.window)
                .is_none_or(|b| b.buffer == self.anchor.buffer)
            && frame
                .viewports
                .get(&self.source)
                .is_some_and(|v| v.win == self.anchor.window && v.topline == self.anchor.topline)
            && frame
                .last_editor_cursor
                .or(frame.cursor)
                .is_some_and(|c| c.grid == self.source && c.row == self.anchor.row)
            && !frame.scroll.contains_key(&self.source)
            && frame
                .viewport_margins
                .get(&self.source)
                .is_none_or(|m| m.top == 0 && m.bottom == 0)
    }

    fn above_fits(self, frame: &PresentedFrame) -> bool {
        if self.anchor.row < self.height || self.anchor.leading_fill < self.height {
            return false;
        }
        // Filler can carry visible diff/virtual decoration; don't discard it.
        // This tests blank paint only, never inspect role or intent from cells.
        let blank = frame.grids.get(&self.source).is_some_and(|grid| {
            (0..self.height).all(|row| {
                grid.row_slice(row).is_some_and(|cells| {
                    cells.iter().all(|cell| {
                        cell.text == " "
                            && (cell.hl_id == 0
                                || frame.hl_attrs.get(&cell.hl_id).is_some_and(|attr| {
                                    !attr.reverse
                                        && !attr.underline
                                        && !attr.undercurl
                                        && !attr.strikethrough
                                        && attr.blend.unwrap_or(0) == 0
                                        && (attr.background.is_none()
                                            || attr.background
                                                == frame.default_colors.map(|(_, bg, _)| bg))
                                }))
                    })
                })
            })
        });
        tracing::trace!(
            source = self.anchor.window,
            leading_fill = self.anchor.leading_fill,
            preview_height = self.height,
            blank_prefix = blank,
            "checked interline leading space"
        );
        blank
    }

    fn below_fits(self, frame: &PresentedFrame) -> bool {
        let usable = self.region[3];
        frame.viewports.get(&self.source).is_some_and(|viewport| {
            viewport.line_count.and_then(|lines| lines.checked_add(1)) == Some(viewport.botline)
        }) && usable.saturating_sub(self.anchor.text_rows) >= self.height
            && usable.saturating_sub(self.anchor.row.saturating_add(1)) >= self.height
    }

    fn candidate(frame: &PresentedFrame, old: Option<Self>, float: &GridPlacement) -> Option<Self> {
        if !float.floating || frame.ui2_windows.role(float.win).is_some() {
            return None;
        }
        let meta = frame.split_buffers.get(&float.win)?;
        let kind = meta.kind?;
        if !matches!(
            kind,
            WindowKind::LspHover | WindowKind::LspSignature | WindowKind::DiagnosticInspection
        ) {
            return None;
        }
        let anchor = meta.inspection?;
        let source_grid = float.anchor_grid?;
        let source = frame.placements.get(&source_grid)?;
        let cursor = frame.last_editor_cursor.or(frame.cursor)?;
        let corner = float.anchor.as_deref()?;
        let protocol_col = float
            .anchor_col?
            .checked_sub(u32::from(corner.ends_with('E')))?;
        let mut next = Self {
            source: source_grid,
            preview: float.grid,
            preview_win: float.win,
            preview_buffer: meta.buffer,
            tab: frame.tabline.current_tab,
            anchor,
            region: region(source),
            left: float.screen_col,
            width: float.width,
            height: float.height,
            above: false,
            closing: false,
            age: 0,
            from: 0.0,
        };
        let continuity = old.filter(|previous| !previous.closing && previous.same_cut(next));
        let continuing_signature = kind == WindowKind::LspSignature && continuity.is_some();
        if !next.source_is_current(frame)
            || frame
                .cursor
                .is_none_or(|c| c.grid != source_grid && c.grid != float.grid)
            || source.height != anchor.height
            || anchor.row >= anchor.text_rows
            || anchor.col >= source.width
            || next.height == 0
            || next.width == 0
            || float.anchor_row != anchor.row.checked_add(u32::from(corner.starts_with('N')))
            || if continuing_signature {
                protocol_col != cursor.col
                    && protocol_col != anchor.fixed_col.unwrap_or(anchor.col)
                    && !continuity.is_some_and(|prior| {
                        protocol_col == prior.anchor.fixed_col.unwrap_or(prior.anchor.col)
                    })
            } else {
                cursor.col != anchor.col || anchor.fixed_col.is_some() || protocol_col != anchor.col
            }
        {
            return None;
        }
        if let Some(prior) = continuity {
            next.left = prior.left;
        }
        if next.left < source.screen_col
            || next.left.checked_add(next.width)? > source.screen_col.checked_add(source.width)?
        {
            return None;
        }
        next.above = match continuity.map(|prior| prior.above) {
            Some(false) if next.below_fits(frame) => false,
            _ if next.above_fits(frame) => true,
            _ if next.below_fits(frame) => false,
            _ => return None,
        };
        Some(next)
    }

    pub(crate) fn interrupted(self, frame: &PresentedFrame, grids: &BTreeSet<u64>) -> bool {
        grids.contains(&self.source)
            || (grids.contains(&self.preview) && frame.placements.contains_key(&self.preview))
    }

    pub(crate) fn update(old: Option<Self>, frame: &PresentedFrame, animate: bool) -> Option<Self> {
        if !allowed(frame) {
            return None;
        }
        let mut candidates = frame
            .placements
            .values()
            .filter_map(|p| Self::candidate(frame, old, p));
        if let Some(mut next) = candidates.next() {
            if candidates.next().is_some() {
                return None;
            }
            if !animate || frame.cursor.is_some_and(|c| c.grid == next.preview) {
                next.age = STRUCTURAL_MS;
            } else if let Some(prior) =
                old.filter(|p| !p.closing && p.same_cut(next) && p.above == next.above)
            {
                next.age = prior.age;
            }
            return Some(next);
        }
        let mut prior = old?;
        if !animate
            || !prior.source_is_current(frame)
            || frame
                .changed_cells
                .iter()
                .any(|&(grid, _, _)| grid == prior.source)
            || frame.placements.values().any(|p| {
                p.grid == prior.preview
                    || p.win == prior.preview_win
                    || (p.floating && p.anchor_grid == Some(prior.source))
            })
            || !(if prior.above {
                prior.above_fits(frame)
            } else {
                prior.below_fits(frame)
            })
        {
            return None;
        }
        if !prior.closing {
            prior.from = prior.amount();
            prior.closing = true;
            prior.age = 0;
        }
        (prior.from > 0.0).then_some(prior)
    }

    pub(crate) fn settled(mut self) -> Option<Self> {
        self.age = STRUCTURAL_MS;
        (!self.closing).then_some(self)
    }

    pub(crate) fn active(self) -> bool {
        self.age < STRUCTURAL_MS
    }

    pub(crate) fn tick(&mut self, elapsed: u16) -> bool {
        self.age = self.age.saturating_add(elapsed).min(STRUCTURAL_MS);
        !self.closing || self.active()
    }

    fn amount(self) -> f32 {
        let rest = remaining(self.age, STRUCTURAL_MS);
        if self.closing {
            self.from * rest
        } else {
            1.0 - rest
        }
    }

    pub(crate) fn apply(
        self,
        scene: &mut PresentationScene,
        memory: &mut PresentationMemory,
        editor: Rect,
        m: CellMetrics,
    ) {
        let motion = scene.feedback.decorative_motion;
        let Some(tile) = scene
            .windows
            .iter_mut()
            .find(|tile| tile.grid == self.source)
        else {
            return;
        };
        // Fractional wheel input can move a retained frame before the next flush.
        // Its live displacement takes precedence over the decorative cut.
        if tile.scroll_frac_px != 0.0 {
            return;
        }
        let r = tile.rect;
        // Verified blank source rows bound the loan; the preview's own cell size sets it,
        // so a face at smaller metrics still fits the rows it was lent.
        let lent = super::scene::row_px(self.height, m.line_height);
        let h = if self.closing {
            memory
                .interline_gap
                .filter(|(source, _)| *source == self.source)
                .map_or(lent, |(_, px)| px)
        } else {
            let Some(float) = scene.floats.iter().find(|float| float.grid == self.preview) else {
                return;
            };
            let h = super::scene::row_px(self.height, float.metrics.line_height);
            if h > lent + 0.01 {
                tracing::trace!(
                    source = self.anchor.window,
                    preview = self.preview_win,
                    preview_height = h,
                    lent = lent,
                    "interline preview is taller than its lent rows"
                );
                return;
            }
            h
        };
        let cut =
            r.y + super::scene::row_px(self.anchor.row + u32::from(!self.above), m.line_height);
        let bottom = r.y + r.height;
        if cut > bottom
            || (self.above && cut - h < r.y)
            || (!self.above && cut + h > bottom)
            || (self.closing && !motion)
        {
            return;
        }
        let shift = h * if motion { self.amount() } else { 1.0 };
        let (lo, hi) = if self.above {
            (cut - shift, cut)
        } else {
            (cut, cut + shift)
        };
        if !self.closing {
            let Some(float) = scene
                .floats
                .iter_mut()
                .find(|float| float.grid == self.preview)
            else {
                return;
            };
            let x = editor.x + super::scene::col_px(self.left, m.cell_width);
            let width = float.rect.width;
            if (float.rect.height - h).abs() >= 0.01 || x < r.x || x + width > r.x + r.width + 0.01
            {
                tracing::trace!(
                    source = self.anchor.window,
                    preview = self.preview_win,
                    source_x = r.x,
                    source_width = r.width,
                    projected_x = x,
                    preview_width = width,
                    preview_height = h,
                    "interline preview does not fit"
                );
                return;
            }
            memory.interline_gap = Some((self.source, h));
            float.rect.x = x;
            // Reveal from the source edge without painting over undisplaced text.
            float.rect.y = if self.above { cut - h } else { cut };
            float.inspection_clip = Some(Rect::new(x, lo, width, shift));
            float.edge_emphasis = 0.0;
        }
        if shift <= 0.0 {
            return;
        }
        let piece = |a, b, offset| {
            (a < b).then(|| TilePiece {
                clip: Rect::new(r.x, a, r.width, b - a),
                offset: [0.0, offset],
            })
        };
        let edge = Rect::new(r.x, if self.above { cut - 1.0 } else { cut }, r.width, 1.0);
        tile.set_motion(
            [
                piece(r.y, lo, if self.above { -shift } else { 0.0 }),
                piece(hi, bottom, if self.above { 0.0 } else { shift }),
                None,
            ],
            [Some(edge), None, None],
            (shift / m.line_height).min(1.0),
        );
        scene.tile_motion_rect = Some(r);
        scene.inspection_gap = Some(Rect::new(r.x, lo, r.width, shift));
    }
}
