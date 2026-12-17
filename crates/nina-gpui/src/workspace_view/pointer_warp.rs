//! Reverse mousefocus on native X11 only. Never use DISPLAY for a Wayland window.
use gpui::Window;
use nina_core::presentation::scene::{PresentationScene, Rect, SceneHit};
use nina_core::protocol::OptionValue;
use nina_core::state::PresentedFrame;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::protocol::xproto::{ConnectionExt, KeyButMask};

#[derive(Default)]
pub(super) struct PointerWarp {
    last: Option<(i64, Rect)>,
}

impl PointerWarp {
    pub(super) fn follow_focus(
        &mut self,
        window: &Window,
        frame: &PresentedFrame,
        scene: &PresentationScene,
        captured: bool,
        pointer_led: bool,
    ) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Xcb(handle) = handle.as_raw() else {
            return;
        };
        if !window.is_window_active()
            || !scene.editable
            || frame.options.get("mousefocus") != Some(&OptionValue::Bool(true))
            || captured
        {
            self.last = None;
            return;
        }
        // A :wincmd or :split can pass through several command-line paints.
        if !frame.follows_pointer() || scene.tile_motion_rect.is_some() {
            return;
        }
        let Some(tile) = scene.windows.iter().find(|tile| tile.focused) else {
            return;
        };
        let next = (tile.win, tile.rect);
        let Some(old) = self.last.replace(next) else {
            return;
        };
        // Don't chase a pointer already crossing into the next split while
        // Nvim is still publishing the previous hover's redraw.
        if old == next || (pointer_led && old.0 != tile.win) {
            return;
        }
        let rect = tile.rect;
        let x = rect.x + rect.width * 0.5;
        let y = rect.y + rect.height * 0.5;
        let destination = scene.hit_test_px(frame, x, y);
        if !matches!(destination, Some(SceneHit::EditorCell(hit)) if hit.grid == tile.grid) {
            return;
        }
        let id = handle.window.get();
        let scale = window.scale_factor();
        let Ok((conn, _)) = x11rb::connect(None) else {
            return;
        };
        let Ok(query) = conn.query_pointer(id) else {
            return;
        };
        let Ok(pos) = query.reply() else { return };
        let buttons = KeyButMask::BUTTON1
            | KeyButMask::BUTTON2
            | KeyButMask::BUTTON3
            | KeyButMask::BUTTON4
            | KeyButMask::BUTTON5;
        if !pos.same_screen || pos.mask.intersects(buttons) {
            return;
        }
        let source = scene.hit_test_px(
            frame,
            f32::from(pos.win_x) / scale,
            f32::from(pos.win_y) / scale,
        );
        let Some(SceneHit::EditorCell(hit)) = source else {
            return;
        };
        if hit.grid == tile.grid || frame.placements.get(&hit.grid).is_none_or(|p| p.floating) {
            return;
        }
        // Restrict the source to the queried pixel: X rejects a stale request if
        // the user has since moved away or another surface covers the source.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "X11 protocol uses signed pixel coordinates"
        )]
        let dest = ((x * scale).round() as i16, (y * scale).round() as i16);
        if let Ok(cookie) = conn.warp_pointer(id, id, pos.win_x, pos.win_y, 1, 1, dest.0, dest.1) {
            let _ = cookie.check();
        }
    }
}
