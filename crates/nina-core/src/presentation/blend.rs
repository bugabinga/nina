//! Ordinary multigrid float composition, in Nvim's integer RGB space.

use super::scene::{FloatRole, FloatingSurface, PresentationScene, px_to_index};
use super::sidebar::Rgb;
use crate::protocol::HlAttr;
use crate::state::{GridCell, PresentedFrame};

/// Resolve reverse video before blending. `None` leaves the canvas unchanged.
pub fn resolve_cell_colors(attr: Option<&HlAttr>, ink: Rgb, canvas: Rgb) -> (Rgb, Option<Rgb>) {
    let Some(a) = attr else { return (ink, None) };
    let fg = a.foreground.map_or(ink, Rgb);
    let bg = a.background.map(Rgb);
    if a.reverse {
        (bg.unwrap_or(canvas), Some(fg))
    } else {
        (fg, bg)
    }
}

/// Borrowed glyph and final colors for one opaque paint operation.
pub struct FloatCell<'a> {
    /// Visible glyph, possibly from underneath a space.
    pub cell: &'a GridCell,
    /// Style belonging to the visible glyph, not necessarily the upper grid.
    pub attr: Option<&'a HlAttr>,
    /// Resolved text color.
    pub foreground: Rgb,
    /// Composited canvas color.
    pub background: Rgb,
    /// Explicit decoration color, if any.
    pub special: Option<Rgb>,
    /// Whether this glyph spans two cells.
    pub wide: bool,
}

// v0.13.0 highlight.c:rgb_blend truncates each channel, including at intermediate layers.
fn mix(back: Rgb, front: Rgb, percent: u8) -> Rgb {
    let a = u32::from(percent.min(100));
    let channel = |shift: u32| {
        let component = |rgb: Rgb| (rgb.0 >> shift) & 255;
        ((component(back) * a + component(front) * (100 - a)) / 100) << shift
    };
    Rgb(channel(16) | channel(8) | channel(0))
}

impl FloatCell<'_> {
    fn over(mut self, back: &Self, next: Option<&GridCell>) -> Self {
        let ratio = self.attr.and_then(|a| a.blend).unwrap_or_default();
        if ratio == 0 {
            return self;
        }
        // Negative space transmits the lower glyph. Never resurrect half a wide glyph.
        let through = self.cell.text == " "
            && !back.cell.text.is_empty()
            && (!back.wide || next.is_some_and(|c| c.text == " " && c.hl_id == self.cell.hl_id));
        if through {
            self.cell = back.cell;
            self.wide = back.wide;
            self.attr = back.attr;
            self.foreground = mix(back.foreground, self.background, ratio);
            self.special = back.special.map(|sp| mix(sp, self.background, ratio));
        } else {
            self.foreground = mix(back.foreground, self.foreground, ratio / 2);
            self.special = self.special.map(|sp| mix(back.background, sp, ratio / 2));
        }
        self.background = mix(back.background, self.background, ratio);
        self
    }
}

impl PresentationScene {
    /// Sample an ordinary float at a logical cell center, or `None` outside its grid.
    /// Uses the presented geometry, independent of mouse eligibility and input targets.
    /// Nvim already applied window-local `winblend` to the cell attributes.
    pub fn float_cell<'a>(
        &self,
        frame: &'a PresentedFrame,
        surface: &FloatingSurface,
        x: f32,
        y: f32,
    ) -> Option<FloatCell<'a>> {
        let sample = |grid, row, col: u32, canvas| {
            let grid = frame.grids.get(&grid)?;
            let cell = grid.cell(row, col)?;
            let next = grid.cell(row, col.saturating_add(1));
            let attr = frame.hl_attrs.get(&cell.hl_id);
            let (foreground, bg) = resolve_cell_colors(attr, self.default_fg, canvas);
            Some((
                FloatCell {
                    cell,
                    attr,
                    foreground,
                    background: bg.unwrap_or(canvas),
                    special: attr.and_then(|a| a.special).map(Rgb),
                    wide: next.is_some_and(|c| c.text.is_empty()),
                },
                next,
            ))
        };
        let at = |f: &FloatingSurface| {
            if !matches!(f.role, FloatRole::PluginFloat | FloatRole::UnknownFloat)
                || !f.visible_rect().contains(x, y)
            {
                return None;
            }
            let row = px_to_index(y - f.rect.y, self.metrics.line_height) + f.scroll_row_start;
            let col = px_to_index(x - f.rect.x, self.metrics.cell_width) + f.scroll_col_start;
            sample(f.grid, row, col, f.background)
        };
        let (front, next) = at(surface)?;
        if frame.high_contrast || front.attr.and_then(|a| a.blend).unwrap_or_default() == 0 {
            return Some(front);
        }
        let tile = self
            .windows
            .iter()
            .rev()
            .find(|win| win.contains_painted(x, y));
        let base = if let Some(win) = tile {
            win.source_cell(self.metrics, x, y)
                .and_then(|(row, col)| sample(win.grid, row, col, self.default_bg))
        } else {
            sample(
                1,
                px_to_index(y - self.editor_rect.y, self.metrics.line_height),
                px_to_index(x - self.editor_rect.x, self.metrics.cell_width),
                self.default_bg,
            )
        };
        let Some((mut back, _)) = base else {
            return Some(front);
        };
        if tile.is_some_and(|win| win.dimmed) {
            back.foreground = back.foreground.inactive(self.default_bg);
            back.background = back.background.inactive(self.default_bg);
            back.special = back.special.map(|sp| sp.inactive(self.default_bg));
        }
        // Scene order is (zindex, compindex). Only the last covering grid in each
        // lower layer participates. The front cell replaces its entire own layer.
        for layer in self.floats.chunk_by(|a, b| a.zindex == b.zindex) {
            if layer[0].zindex >= surface.zindex {
                break;
            }
            if let Some((cell, adjacent)) = layer.iter().rev().find_map(at) {
                back = cell.over(&back, adjacent);
            }
        }
        Some(front.over(&back, next))
    }
}
