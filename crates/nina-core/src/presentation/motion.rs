//! Window motion inferred conservatively from atomic, same-session placements.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::feedback::{STRUCTURAL_MS, cell_delta, remaining};
use super::scene::{CellMetrics, Rect, TiledWindowSurface, col_px, row_px};
use crate::state::{CursorPosition, GridPlacement, PresentedFrame};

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
struct SplitPose {
    far_side: bool,
    projection: u32,
    rest: f32,
    caret: Option<CursorPosition>,
    wide_caret: bool,
}

impl SplitPose {
    fn caret_rect(self, rect: Rect, metrics: CellMetrics) -> Option<Rect> {
        // Structural clips paint unscrolled cells, including the caret.
        self.caret.map(|c| {
            Rect::new(
                rect.x + col_px(c.col, metrics.cell_width),
                rect.y + row_px(c.row, metrics.line_height),
                metrics.cell_width,
                metrics.line_height,
            )
        })
    }

    fn contour(
        self,
        axis: Axis,
        rect: Rect,
        metrics: CellMetrics,
        caret: Option<Rect>,
    ) -> (f32, [Rect; 3]) {
        let (main, extent, cross_origin, cross_extent) = axis.pixels(rect);
        let step = axis.step(metrics);
        let cross = axis.orthogonal().step(metrics);
        let growth = 1.0 - self.rest;
        let center = cross_origin
            + ((cell_delta(self.projection, 0) + 0.5) * cross).clamp(0.0, cross_extent);
        let (lo, hi, depth) = caret.map_or((center, center, 0.0), |r| {
            let (edge, cw, y, ch) = axis.pixels(r);
            (
                y.min(center),
                (y + ch).max(center),
                if self.far_side {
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
        let inner_lo = (lo + cross * growth.min(self.rest)).min(hi);
        let inner_hi = (hi - cross * growth.min(self.rest)).max(inner_lo);
        let bands = [
            (lo, inner_lo, depth * 0.67),
            (inner_lo, inner_hi, depth),
            (inner_hi, hi, depth * 0.67),
        ];
        (
            center,
            bands.map(|(a, b, d)| {
                let left = if self.far_side {
                    main
                } else {
                    main + extent - d
                };
                axis.rect(left, d, a, b - a)
            }),
        )
    }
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reveal: Option<SplitPose>,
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
        if previous.editor_flush_index == 0
            || frame.tabline.current_tab != previous.tabline.current_tab
            || frame.busy
            || frame.popupmenu.is_some()
            || frame.ime.preedit.is_some()
            || frame.mode.starts_with("insert")
            || frame.mode.starts_with("visual")
            || frame.feedback.inspection.is_some()
            || previous.feedback.inspection.is_some()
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
                let in_source = |c: &CursorPosition| {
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
                // Only the entering pane is clipped by Split. Keep its pose if it
                // survives this join; the original pane already occupies its full rect.
                let reveal = previous.feedback.tiles.and_then(|tile| match tile.change {
                    Change::Split {
                        new,
                        far_side,
                        projection,
                        ..
                    } if tile.axis == axis && tile.region == region && new == survivor.grid => {
                        let caret = previous.cursor.filter(|c| c.grid == survivor.grid);
                        let wide_caret = caret.is_some_and(|c| {
                            previous
                                .grids
                                .get(&c.grid)
                                .and_then(|grid| grid.cell(c.row, c.col.saturating_add(1)))
                                .is_some_and(|cell| cell.text.is_empty())
                        });
                        Some(SplitPose {
                            far_side,
                            projection,
                            rest: remaining(tile.age, STRUCTURAL_MS),
                            caret,
                            wide_caret,
                        })
                    }
                    _ => None,
                });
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
                        reveal,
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
                let pose = SplitPose {
                    far_side,
                    projection,
                    rest,
                    caret: frame.cursor.filter(|c| c.grid == tile.grid),
                    wide_caret: false,
                };
                let (center, clips) = pose.contour(
                    axis,
                    tile.rect,
                    metrics,
                    pose.caret_rect(tile.rect, tile.metrics),
                );
                let reach = ((1.0 - rest) / 0.9).min(1.0);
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
                std::array::from_fn(|i| {
                    let clip = clips[i];
                    let (a, w, c, h) = axis.pixels(clip);
                    if h > 0.0 {
                        let edge = if far_side { a + w - 1.0 } else { a };
                        seam[i] = Some(axis.rect(edge, 1.0, c, h));
                    }
                    (w > 0.0 && h > 0.0).then_some(TilePiece {
                        clip,
                        offset: [0.0; 2],
                    })
                })
            }
            Change::Join {
                survivor,
                origin_shift,
                edge_shift,
                reveal,
            } if tile.grid == survivor => {
                let du = origin_shift * step * rest;
                let mut join_piece = |i: usize, a: f32, b: f32, c: f32, d: f32| {
                    let edge = if origin_shift > 0.0 { a } else { b - 1.0 };
                    let part = piece(a, b, c, d, du)?;
                    seam[i] = Some(axis.rect(edge, 1.0, c, d - c));
                    Some(part)
                };
                let cross_end = cross_origin + cross_extent;
                let clips = reveal.and_then(|pose| {
                    let old_rect = axis.rect(
                        main + origin_shift * step,
                        extent + (edge_shift - origin_shift) * step,
                        cross_origin,
                        cross_extent,
                    );
                    let caret = pose.caret_rect(old_rect, tile.metrics);
                    let (_, clips) = pose.contour(axis, old_rect, metrics, caret);
                    // Match the scene's fallback if the previous reveal could not
                    // show its caret. In that case the full pane was already visible.
                    let visible = caret.is_none_or(|r| {
                        let width = if pose.wide_caret {
                            r.width * 2.0
                        } else {
                            r.width
                        };
                        clips.iter().any(|clip| {
                            clip.contains(r.x + 0.01, r.y + 0.01)
                                && clip.contains(r.x + width - 0.01, r.y + r.height - 0.01)
                        })
                    });
                    visible.then_some(clips)
                });
                if let Some(clips) = clips {
                    // Adjacent bands keep their shared edges; only the outer edges
                    // expand across the pane. No overlap or change of cell scale.
                    let expand = |from, to| from + (to - from) * (1.0 - rest);
                    std::array::from_fn(|i| {
                        let (a, w, c, h) = axis.pixels(clips[i]);
                        let lo = if i == 0 { expand(c, cross_origin) } else { c };
                        let hi = if i == 2 {
                            expand(c + h, cross_end)
                        } else {
                            c + h
                        };
                        join_piece(i, expand(a, main), expand(a + w, main + extent), lo, hi)
                    })
                } else {
                    let left_edge = (main + du).max(start);
                    let right = (main + extent + edge_shift * step * rest).min(end);
                    [
                        join_piece(0, left_edge, right, cross_origin, cross_end),
                        None,
                        None,
                    ]
                }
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

/// One non-overlapping piece of a live grid, with cell origin offset and a paint/input clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TilePiece {
    /// Visible part of the grid in logical pixels.
    pub clip: Rect,
    /// Translation `(x, y)` from the settled grid origin, in logical pixels.
    pub offset: [f32; 2],
}
