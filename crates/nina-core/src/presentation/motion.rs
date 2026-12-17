//! Window motion inferred conservatively from atomic, same-session placements.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::feedback::{STRUCTURAL_MS, cell_delta, remaining};
use super::scene::{CellMetrics, Rect, TiledWindowSurface};
use crate::state::{GridPlacement, PresentedFrame};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Cells {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl From<&GridPlacement> for Cells {
    fn from(p: &GridPlacement) -> Self {
        Self {
            x: p.screen_col,
            y: p.screen_row,
            w: p.width,
            h: p.height,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Axis {
    Across,
    Down,
}

impl Axis {
    fn cells(self, r: Cells) -> (u32, u32, u32, u32) {
        match self {
            Self::Across => (r.x, r.w, r.y, r.h),
            Self::Down => (r.y, r.h, r.x, r.w),
        }
    }

    fn pixels(self, r: Rect) -> (f32, f32, f32, f32) {
        match self {
            Self::Across => (r.x, r.width, r.y, r.height),
            Self::Down => (r.y, r.height, r.x, r.width),
        }
    }

    fn rect(self, u: f32, w: f32, v: f32, h: f32) -> Rect {
        match self {
            Self::Across => Rect::new(u, v, w, h),
            Self::Down => Rect::new(v, u, h, w),
        }
    }

    fn step(self, m: CellMetrics) -> f32 {
        match self {
            Self::Across => m.cell_width,
            Self::Down => m.line_height,
        }
    }

    fn orthogonal(self) -> Self {
        match self {
            Self::Across => Self::Down,
            Self::Down => Self::Across,
        }
    }
}

fn pair(a: &GridPlacement, b: &GridPlacement) -> Option<(Axis, Cells, bool, u32)> {
    for axis in [Axis::Across, Axis::Down] {
        let (x, width, y, height) = axis.cells(a.into());
        let (other, extent, row, rows) = axis.cells(b.into());
        let a_first = x < other;
        let (left, inner, right, end) = if a_first {
            (
                x,
                x.saturating_add(width),
                other,
                other.saturating_add(extent),
            )
        } else {
            (
                other,
                other.saturating_add(extent),
                x,
                x.saturating_add(width),
            )
        };
        if y == row && height == rows && inner <= right && right - inner <= 1 {
            let joined = match axis {
                Axis::Across => Cells {
                    x: left,
                    y,
                    w: end - left,
                    h: height,
                },
                Axis::Down => Cells {
                    x: y,
                    y: left,
                    w: height,
                    h: end - left,
                },
            };
            return Some((axis, joined, a_first, right - inner));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum Change {
    Split {
        new: u64,
        far_side: bool,
        projection: u32,
        gutter: u32,
    },
    Join {
        survivor: u64,
        origin_shift: f32,
        edge_shift: f32,
    },
    Resize {
        lead: u64,
        trail: u64,
        initial: f32,
        gutter: u32,
    },
    Exchange {
        grids: [u64; 2],
        initial: f32,
        period: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TileMotion {
    axis: Axis,
    region: Cells,
    change: Change,
    age: u16,
}

fn first_two<T>(mut iter: impl Iterator<Item = T>) -> (Option<T>, Option<T>) {
    (iter.next(), iter.next())
}

impl TileMotion {
    pub(crate) fn tick(&mut self, elapsed: u16) -> bool {
        self.age = self.age.saturating_add(elapsed);
        self.age < STRUCTURAL_MS
    }

    pub(crate) fn observe(
        previous: &PresentedFrame,
        frame: &PresentedFrame,
        interrupted: &BTreeSet<u64>,
        dragging: bool,
    ) -> Option<Self> {
        if previous.flush_index == 0
            || frame.tabline.current_tab != previous.tabline.current_tab
            || frame.busy
            || frame.popupmenu.is_some()
            || frame.ime.preedit.is_some()
            || frame.mode.starts_with("insert")
            || frame.mode.starts_with("visual")
            || (inspection(previous).is_some() && inspection(previous) != inspection(frame))
            || dragging
        {
            return None;
        }
        // Placement-only comparison: compindex, redraw churn and buffer titles cannot
        // manufacture a tiled transition. Do not retain superseded layout or content.
        let before = previous.placements.values().filter(|p| !p.floating);
        let after = frame.placements.values().filter(|p| !p.floating);
        let matches = |p: &GridPlacement, q: &GridPlacement| {
            !p.floating && p.win == q.win && !interrupted.contains(&p.grid)
        };
        let removed =
            |p: &&GridPlacement| !frame.placements.get(&p.grid).is_some_and(|q| matches(q, p));
        let added = |p: &&GridPlacement| {
            !previous
                .placements
                .get(&p.grid)
                .is_some_and(|q| matches(q, p))
        };
        let changed = |p: &&GridPlacement| {
            previous
                .placements
                .get(&p.grid)
                .is_some_and(|q| matches(q, p) && Cells::from(q) != Cells::from(*p))
        };
        // Only a single split, join or two-window boundary is unambiguous.
        let removed = first_two(before.filter(removed));
        let added = first_two(after.clone().filter(added));
        let mut changed = after.filter(changed);
        let (axis, region, change) = match (removed, added, changed.next(), changed.next()) {
            ((None, None), (None, None), None, None) => return previous.feedback.tiles,
            ((None, None), (Some(new), None), Some(survivor), None) => {
                let old = previous.placements.get(&survivor.grid)?;
                let in_source = |c: &crate::state::CursorPosition| {
                    c.grid == survivor.grid && c.row < old.height && c.col < old.width
                };
                let cursor = previous.cursor.filter(in_source).or_else(|| {
                    previous.cursor.filter(|c| {
                        previous.placements.get(&c.grid).is_some_and(|p| {
                            previous.ui2_windows.role(p.win)
                                == Some(super::scene::FloatRole::Command)
                        })
                    })?;
                    previous.last_editor_cursor.filter(in_source)
                })?;
                let (axis, region, far_side, gutter) = pair(survivor, new)?;
                if region != Cells::from(old) {
                    return None;
                }
                let projection = match axis {
                    Axis::Across => cursor.row,
                    Axis::Down => cursor.col,
                };
                (
                    axis,
                    region,
                    Change::Split {
                        new: new.grid,
                        far_side,
                        projection,
                        gutter,
                    },
                )
            }
            ((Some(old), None), (None, None), Some(survivor), None) => {
                let before = previous.placements.get(&survivor.grid)?;
                let (axis, region, _, _) = pair(before, old)?;
                if region != Cells::from(survivor) {
                    return None;
                }
                let (from, old_width, _, _) = axis.cells(before.into());
                let (to, width, _, _) = axis.cells(region);
                (
                    axis,
                    region,
                    Change::Join {
                        survivor: survivor.grid,
                        origin_shift: cell_delta(from, to),
                        edge_shift: cell_delta(
                            old_width.saturating_add(from),
                            width.saturating_add(to),
                        ),
                    },
                )
            }
            ((None, None), (None, None), Some(a), Some(b)) if changed.next().is_none() => {
                let old_a = previous.placements.get(&a.grid)?;
                let old_b = previous.placements.get(&b.grid)?;
                let (axis, region, first, gutter) = pair(a, b)?;
                let (old_axis, old_region, old_first, old_gutter) = pair(old_a, old_b)?;
                if (axis, region, gutter) != (old_axis, old_region, old_gutter) {
                    return None;
                }
                let (lead, trail) = if first { (a, b) } else { (b, a) };
                let old_trail = previous.placements.get(&trail.grid)?;
                let (from, _, _, _) = axis.cells(old_trail.into());
                let (to, _, _, _) = axis.cells(trail.into());
                let delta = cell_delta(from, to);
                let change = if first == old_first {
                    let prior = previous
                        .feedback
                        .tiles
                        .filter(|t| t.region == region && t.axis == axis);
                    let offset = prior
                        .and_then(|t| match t.change {
                            Change::Resize {
                                lead: l,
                                trail: r,
                                initial,
                                ..
                            } if l == lead.grid && r == trail.grid => {
                                Some(initial * remaining(t.age, STRUCTURAL_MS))
                            }
                            _ => None,
                        })
                        .unwrap_or(0.0);
                    Change::Resize {
                        lead: lead.grid,
                        trail: trail.grid,
                        initial: delta + offset,
                        gutter,
                    }
                } else {
                    let (_, w, _, _) = axis.cells(a.into());
                    let (_, old_w, _, _) = axis.cells(old_a.into());
                    if w != old_w {
                        return None;
                    }
                    let (_, width, _, _) = axis.cells(region);
                    let period = width.saturating_add(gutter);
                    let prior = previous
                        .feedback
                        .tiles
                        .filter(|t| t.region == region && t.axis == axis);
                    let offset = prior
                        .and_then(|t| match t.change {
                            Change::Exchange { grids, initial, .. }
                                if grids.contains(&a.grid) && grids.contains(&b.grid) =>
                            {
                                Some(initial * remaining(t.age, STRUCTURAL_MS))
                            }
                            _ => None,
                        })
                        .unwrap_or(0.0);
                    Change::Exchange {
                        grids: [a.grid, b.grid],
                        initial: delta + offset,
                        period,
                    }
                };
                (axis, region, change)
            }
            _ => return None,
        };
        Some(Self {
            axis,
            region,
            change,
            age: 0,
        })
    }

    pub(crate) fn bounds(self, editor: Rect, m: CellMetrics) -> Rect {
        let Cells { x, y, w, h } = self.region;
        Rect::new(
            editor.x + cell_delta(x, 0) * m.cell_width,
            editor.y + cell_delta(y, 0) * m.line_height,
            cell_delta(w, 0) * m.cell_width,
            cell_delta(h, 0) * m.line_height,
        )
    }

    pub(crate) fn apply(
        self,
        tile: &mut TiledWindowSurface,
        editor: Rect,
        metrics: CellMetrics,
        frame: &PresentedFrame,
    ) {
        // A live viewport glide or active text selection must not be reinterpreted
        // as a structural translation of the same pixels.
        let axis = self.axis;
        let (main, extent, cross_origin, cross_extent) = axis.pixels(tile.rect);
        let (left, width, _, _) = axis.cells(self.region);
        let step = axis.step(metrics);
        let start = axis.pixels(editor).0 + cell_delta(left, 0) * step;
        let end = start + cell_delta(width, 0) * step;
        let rest = remaining(self.age, STRUCTURAL_MS);
        let offset = |du| match axis {
            Axis::Across => [du, 0.0],
            Axis::Down => [0.0, du],
        };
        let piece = |a: f32, b: f32, c: f32, d: f32, du| {
            (a < b && c < d).then(|| TilePiece {
                clip: axis.rect(a, b - a, c, d - c),
                offset: offset(du),
            })
        };
        let mut seam = [None; 3];
        let mut incision = None;
        let pieces = match self.change {
            Change::Split {
                new,
                far_side,
                projection,
                gutter,
            } if tile.grid == new => {
                let growth = 1.0 - rest;
                let cross = axis.orthogonal().step(metrics);
                let center = cross_origin
                    + ((cell_delta(projection, 0) + 0.5) * cross).clamp(0.0, cross_extent);
                let reach = (growth / 0.9).min(1.0);
                let cut = if far_side {
                    main - cell_delta(gutter, 0) * step * 0.5
                } else {
                    main + extent + cell_delta(gutter, 0) * step * 0.5
                };
                incision = Some(axis.rect(
                    cut - 1.0,
                    2.0,
                    center + (cross_origin - center) * reach,
                    (cross_extent * reach).max(1.0),
                ));
                let caret = frame
                    .cursor
                    .filter(|c| c.grid == tile.grid)
                    .map(|c| axis.pixels(tile.cell_rect(c.row, c.col, metrics)));
                let (lo, hi, depth) = caret.map_or((center, center, 0.0), |(edge, cw, y, ch)| {
                    (
                        y.min(center),
                        (y + ch).max(center),
                        if far_side {
                            edge + cw * 2.0 - main
                        } else {
                            main + extent - edge
                        },
                    )
                });
                let depth = (extent * growth)
                    .max(step.min(extent))
                    .max(depth)
                    .min(extent);
                let lo = (lo - cross_extent * growth).max(cross_origin);
                let hi = (hi + cross_extent * growth).min(cross_origin + cross_extent);
                let inner_lo = (lo + cross * growth.min(rest)).min(hi);
                let inner_hi = (hi - cross * growth.min(rest)).max(inner_lo);
                let mut pieces = [None; 3];
                for (i, (a, b, d)) in [
                    (lo, inner_lo, depth * 0.67),
                    (inner_lo, inner_hi, depth),
                    (inner_hi, hi, depth * 0.67),
                ]
                .into_iter()
                .enumerate()
                {
                    let (left_edge, right) = if far_side {
                        (main, main + d)
                    } else {
                        (main + extent - d, main + extent)
                    };
                    pieces[i] = piece(left_edge, right, a, b, 0.0);
                    if a < b {
                        seam[i] = Some(axis.rect(
                            if far_side { right - 1.0 } else { left_edge },
                            1.0,
                            a,
                            b - a,
                        ));
                    }
                }
                pieces
            }
            Change::Join {
                survivor,
                origin_shift,
                edge_shift,
            } if tile.grid == survivor => {
                let du = origin_shift * step * rest;
                let left_edge = (main + du).max(start);
                let right = (main + extent + edge_shift * step * rest).min(end);
                let edge = if origin_shift > 0.0 {
                    left_edge
                } else {
                    right - 1.0
                };
                seam[0] = Some(axis.rect(edge, 1.0, cross_origin, cross_extent));
                [
                    piece(
                        left_edge,
                        right,
                        cross_origin,
                        cross_origin + cross_extent,
                        du,
                    ),
                    None,
                    None,
                ]
            }
            Change::Resize {
                lead,
                trail,
                initial,
                gutter,
            } if tile.grid == lead || tile.grid == trail => {
                let du = initial * step * rest;
                if tile.grid == lead {
                    let right = (main + extent + du).min(end);
                    seam[0] = Some(axis.rect(right - 1.0, 1.0, cross_origin, cross_extent));
                    [
                        piece(
                            main,
                            right.min(main + extent),
                            cross_origin,
                            cross_origin + cross_extent,
                            0.0,
                        ),
                        None,
                        None,
                    ]
                } else {
                    let left_edge = (main + du).max(start + cell_delta(gutter, 0) * step);
                    [
                        piece(
                            left_edge,
                            (main + extent + du).min(end),
                            cross_origin,
                            cross_origin + cross_extent,
                            left_edge - main,
                        ),
                        None,
                        None,
                    ]
                }
            }
            Change::Exchange {
                grids,
                initial,
                period,
            } if grids.contains(&tile.grid) => {
                let period = cell_delta(period, 0);
                let du = ((initial * rest).round().rem_euclid(period)) * step;
                let wrap = du - period * step;
                [
                    piece(
                        (main + du).max(start),
                        (main + du + extent).min(end),
                        cross_origin,
                        cross_origin + cross_extent,
                        du,
                    ),
                    piece(
                        (main + wrap).max(start),
                        (main + wrap + extent).min(end),
                        cross_origin,
                        cross_origin + cross_extent,
                        wrap,
                    ),
                    None,
                ]
            }
            _ => return,
        };
        tile.set_motion(pieces, seam, rest);
        tile.set_incision(incision);
    }
}

/// Verified preview and the one source that can lend unused tail space to it.
pub(crate) fn inspection(frame: &PresentedFrame) -> Option<(u64, u64, u32)> {
    use crate::state::WindowKind;
    if !frame.tuning.effects.interline
        || frame.high_contrast
        || frame.popupmenu.is_some()
        || frame.busy
        || frame.ime.preedit.is_some()
        || frame.mode.starts_with("visual")
    {
        return None;
    }
    let mut candidates = frame.placements.values().filter_map(|float| {
        if !float.floating || frame.ui2_windows.role(float.win).is_some() {
            return None;
        }
        let meta = frame.split_buffers.get(&float.win)?;
        if !matches!(
            meta.kind,
            Some(WindowKind::LspHover | WindowKind::LspSignature)
        ) {
            return None;
        }
        let anchor = meta.inspection?;
        let source_grid = float.anchor_grid?;
        let source = frame.placements.get(&source_grid)?;
        let cursor = frame.last_editor_cursor.or(frame.cursor)?;
        let viewport = frame.viewports.get(&source_grid)?;
        let corner = float.anchor.as_deref()?;
        if source.floating
            || source.win != anchor.window
            || frame
                .split_buffers
                .get(&source.win)
                .is_some_and(|b| b.buffer != anchor.buffer)
            || cursor.grid != source_grid
            || cursor.row != anchor.row
            || cursor.col != anchor.col
            || viewport.win != source.win
            || viewport.topline != anchor.topline
            || source.height != anchor.height
            || anchor.row >= anchor.text_rows
            || anchor.col >= source.width
            || float.height == 0
            || source.height.saturating_sub(anchor.text_rows) < float.height
            || float.anchor_row != Some(anchor.row + u32::from(corner.starts_with('N')))
            || float.anchor_col != Some(anchor.col + u32::from(corner.ends_with('E')))
            || frame.scroll.contains_key(&source_grid)
            || frame
                .viewport_margins
                .get(&source_grid)
                .is_some_and(|m| m.top != 0 || m.bottom != 0)
        {
            return None;
        }
        Some((source_grid, float.grid, anchor.row))
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

/// One non-overlapping piece of a live grid, with cell origin offset and a paint/input clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TilePiece {
    /// Visible part of the grid in logical pixels.
    pub clip: Rect,
    /// Translation `(x, y)` from the settled grid origin, in logical pixels.
    pub offset: [f32; 2],
}
