//! Nvim owns the window lifetime. A platform close is a non-forced request, not permission
//! to destroy the view: keep it visible until Nvim publishes a hide/close or the owner goes away.

use std::{cell::RefCell, rc::Rc};

use nina_core::presentation::scene::{PopupmenuSurface, SceneHit, TiledWindowSurface};

use super::HitTarget;
use gpui::{
    AppContext as _, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent,
    Size, WindowBounds, WindowOptions, accesskit,
};

use super::{
    App, Bounds, CellMetrics, Context, FocusHandle, InteractiveElement, IntoElement, MouseButton,
    NinaInputHandler, NinaWorkspaceView, ParentElement, PresentedFrame, Rect, Render,
    SidebarTarget, StatefulInteractiveElement, Styled, UserAction, WeakEntity, Window, canvas, div,
    paint_cursor, paint_scrolling_grid, px, rect_to_bounds, rgb_to_hsla, size,
};

const HEADER: f32 = 30.0;

struct External {
    owner: WeakEntity<NinaWorkspaceView>,
    grid: u64,
    win: i64,
    transport_epoch: u64,
    focus: FocusHandle,
    painted: Rc<RefCell<Option<Painted>>>,
    requested: Size<Pixels>,
    announcements: nina_core::accessibility::Announcements,
}

struct Painted {
    surface: TiledWindowSurface,
    metrics: CellMetrics,
    menu: Option<PopupmenuSurface>,
}

fn extent(cells: u32, length: f32) -> f32 {
    f32::from(u16::try_from(cells).unwrap_or(u16::MAX)) * length
}

fn grid_size(width: u32, height: u32, metrics: CellMetrics) -> Size<Pixels> {
    size(
        px(extent(width, metrics.cell_width).ceil().max(200.0)),
        px(HEADER + extent(height, metrics.line_height).ceil()),
    )
}

impl NinaWorkspaceView {
    pub(super) fn sync_external_windows(
        &mut self,
        frame: &PresentedFrame,
        metrics: CellMetrics,
        cx: &mut Context<'_, Self>,
    ) {
        let transport_epoch = self.session.transport_epoch();
        if frame.disconnected.is_some() {
            self.external.clear();
            return;
        }
        self.external.retain(|(grid, win, epoch)| {
            *epoch == transport_epoch && frame.external_windows.get(grid) == Some(win)
        });
        for (&grid, &win) in frame.external_windows.iter() {
            let Some(cells) = frame.grids.get(&grid) else {
                continue;
            };
            if !self.external.insert((grid, win, transport_epoch)) {
                continue;
            }
            // The native window opens at the cells' own size, before the grid has a surface.
            let requested = grid_size(
                cells.width,
                cells.height,
                frame.grid_metrics_for(frame.grid_role(grid), metrics),
            );
            let bounds = Bounds::centered(None, requested, cx);
            let workspace = cx.entity();
            let opening = cx.open_window(
                WindowOptions {
                    titlebar: None,
                    app_id: Some("nina".into()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: frame.active_external_window() == Some(win),
                    ..WindowOptions::default()
                },
                move |window, cx| {
                    window.set_window_title("Nina · External window");
                    let owner = workspace.downgrade();
                    let close = owner.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        External::close(&close, grid, win, transport_epoch, cx)
                    });
                    cx.new(|cx: &mut Context<'_, External>| {
                        cx.observe_release_in(&workspace, window, |_, _, window, _| {
                            window.remove_window();
                        })
                        .detach();
                        cx.observe_in(&workspace, window, move |_, owner, window, cx| {
                            let session = &owner.read(cx).session;
                            if session.transport_epoch() == transport_epoch
                                && session.presented_frame().disconnected.is_none()
                                && session.presented_frame().external_windows.get(&grid)
                                    == Some(&win)
                            {
                                cx.notify();
                            } else {
                                window.remove_window();
                            }
                        })
                        .detach();
                        let focus = cx.focus_handle();
                        cx.observe_window_activation(window, move |this, window, cx| {
                            let focused = window.is_window_active();
                            let _ = this.owner.update(cx, |view, cx| {
                                if view.session.transport_epoch() != transport_epoch {
                                    return;
                                }
                                if focused {
                                    if view.session.presented_frame().external_windows.get(&grid)
                                        != Some(&win)
                                    {
                                        return;
                                    }
                                    view.session.send_user_action(
                                        UserAction::FocusExternalWindow { grid, win },
                                    );
                                }
                                view.editor_window_activation(
                                    window.window_handle().window_id(),
                                    focused,
                                    cx,
                                );
                                if focused {
                                    view.session.poll();
                                }
                            });
                        })
                        .detach();
                        window.focus(&focus, cx);
                        External {
                            owner,
                            grid,
                            win,
                            transport_epoch,
                            focus,
                            painted: Rc::default(),
                            announcements: nina_core::accessibility::Announcements::default(),
                            requested,
                        }
                    })
                },
            );
            cx.spawn(async move |owner, cx| {
                if let Err(error) = opening.await {
                    tracing::error!(grid, win, %error, "cannot open external editor window");
                    let _ = owner.update(cx, |view, _| {
                        view.external.remove(&(grid, win, transport_epoch))
                    });
                }
            })
            .detach();
        }
    }
}

impl External {
    fn target(
        &self,
        view: &NinaWorkspaceView,
        pos: Point<Pixels>,
        wheel: bool,
    ) -> Option<(SceneHit, usize)> {
        if view.session.transport_epoch() != self.transport_epoch {
            return None;
        }
        let frame = view.session.core().grid_paint(self.grid)?;
        if frame.external_windows.get(&self.grid) != Some(&self.win)
            || view
                .session
                .presented_frame()
                .external_windows
                .get(&self.grid)
                != Some(&self.win)
        {
            return None;
        }
        let painted = self.painted.borrow();
        let painted = painted.as_ref()?;
        let (x, y) = (pos.x.into(), pos.y.into());
        let hit = painted
            .menu
            .as_ref()
            .and_then(|menu| menu.hit_test_px(frame, x, y))
            .or_else(|| {
                painted
                    .surface
                    .hit_test_px(frame, x, y)
                    .or_else(|| {
                        if wheel {
                            painted.surface.wheel_edge_target(frame, x, y)
                        } else {
                            None
                        }
                    })
                    .map(SceneHit::EditorCell)
            })?;
        Some((hit, frame.flush_index))
    }

    fn cell_at(&self, view: &NinaWorkspaceView, pos: Point<Pixels>) -> Option<HitTarget> {
        match self.target(view, pos, false)? {
            (SceneHit::EditorCell(cell), _) => Some(cell),
            _ => None,
        }
    }

    fn down(&mut self, e: &MouseDownEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let _ = self
            .owner
            .update(cx, |view, cx| match self.target(view, e.position, false) {
                Some((SceneHit::Completion { item }, flush)) => {
                    view.press_completion(e, item, flush, Some(self.grid), cx);
                }
                Some((SceneHit::EditorCell(hit), _)) => view.press_cell(e, hit, cx),
                _ => {}
            });
    }

    fn up(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let _ = self.owner.update(cx, |view, cx| {
            if view.session.transport_epoch() == self.transport_epoch {
                view.release_cell(e, self.cell_at(view, e.position), cx);
            }
        });
    }

    fn pointer_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let _ = self.owner.update(cx, |view, cx| {
            if view.session.transport_epoch() == self.transport_epoch {
                view.move_pointer(e, self.cell_at(view, e.position), cx);
            }
        });
    }

    fn scroll(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        let _ = self.owner.update(cx, |view, cx| {
            if view.session.transport_epoch() == self.transport_epoch
                && view.begin_scroll_event(e.touch_phase, cx)
                && let Some((SceneHit::EditorCell(hit), _)) = self.target(view, e.position, true)
                && let Some(painted) = self.painted.borrow().as_ref()
            {
                view.scroll_cell(e, &hit, painted.metrics, cx);
            }
        });
    }

    fn close(
        owner: &WeakEntity<NinaWorkspaceView>,
        grid: u64,
        win: i64,
        transport_epoch: u64,
        cx: &mut App,
    ) -> bool {
        owner
            .update(cx, |view, cx| {
                if view.session.transport_epoch() != transport_epoch
                    || view.session.presented_frame().external_windows.get(&grid) != Some(&win)
                {
                    return true;
                }
                view.session
                    .send_user_action(UserAction::CloseExternalWindow { win });
                view.session.poll();
                cx.notify();
                false
            })
            .unwrap_or(true)
    }
}

impl Render for External {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let (grid, win, transport_epoch) = (self.grid, self.win, self.transport_epoch);
        let Some(owner) = self.owner.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        owner.update(cx, |view, cx| {
            if view.session.presented_frame().external_windows.get(&grid) == Some(&win) {
                // The main surface can be occluded while this grid is still being painted.
                view.arm_motion_ticks(window, cx);
            }
        });
        let view = owner.read(cx);
        let frame = view.session.presented_frame_arc();
        if view.session.transport_epoch() != transport_epoch
            || frame.disconnected.is_some()
            || frame.external_windows.get(&grid) != Some(&win)
        {
            window.remove_window();
            return div().into_any_element();
        }
        let scene = view.scene.borrow();
        let Some(scene) = scene.as_ref() else {
            return div().into_any_element();
        };
        // A covered main window may stop painting entirely. Never pair a new grid with
        // its old completion layout or palette.
        let options_changed = view
            .session
            .core()
            .painted_frame()
            .is_none_or(|painted| frame.popup_options_changed(painted));
        let refreshed = (scene.flush_index != frame.flush_index || options_changed).then(|| {
            let params = view.scene_params(
                &frame,
                scene.viewport.width,
                scene.viewport.height,
                scene.metrics,
            );
            super::PresentationScene::build(&frame, &mut view.memory.clone(), params)
        });
        let scene = refreshed.as_ref().unwrap_or(scene);
        let metrics = scene.grid_metrics(&frame, grid);
        let depth_ink = scene.depth_ink();
        let font_resizing = view.font_changed_this_frame;
        if let Some(cells) = frame.grids.get(&grid) {
            let requested = grid_size(cells.width, cells.height, metrics);
            if requested != self.requested {
                self.requested = requested;
                window.resize(requested);
            }
        }
        let elevation = scene.feedback.elevation;
        let (fg, bg) = (scene.default_fg, scene.default_bg);
        let face = scene.grid_face;
        let word = scene.completion_word(grid);
        let family = view.font_family.clone();
        let wide_font = view.wide_font.clone();
        let font_fallbacks = view.font_fallbacks.clone();
        let font_size = view.font_size_px;
        let paste_notice = view.paste_notice(window);
        let role_fallbacks = view.role_fallbacks.clone();
        let cache = view.glyph_cache.clone();
        let size = window.viewport_size();
        let rect = Rect::new(
            0.0,
            HEADER,
            size.width.into(),
            (f32::from(size.height) - HEADER).max(0.0),
        );
        let mut cells = Vec::new();
        let text = window
            .is_a11y_active()
            .then(|| {
                nina_core::accessibility::external_window_with_cells(
                    &frame,
                    scene,
                    grid,
                    rect,
                    Some(&mut cells),
                )
            })
            .flatten()
            .map(|node| {
                let active = node.active.map(|_| node.id);
                crate::accessibility::surface::<fn(SidebarTarget, accesskit::Action, &mut App)>(
                    node,
                    active,
                    None,
                    cells,
                    window.scale_factor(),
                    None,
                )
                .left(px(rect.x))
                .top(px(rect.y))
                .w(px(rect.width))
                .h(px(rect.height))
            });
        let mut menu = scene
            .external_popupmenu
            .as_ref()
            .filter(|(anchor, _)| *anchor == grid)
            .map(|(_, layout)| layout.clone());
        if let Some(layout) = &mut menu {
            // Paint, hit testing and native bounds all use window coordinates.
            layout.rect.y += HEADER;
            if let Some(border) = &mut layout.border {
                border.panel.y += HEADER;
            }
            if let Some(info) = &mut layout.info_rect {
                info.y += HEADER;
            }
        }
        let options = window
            .is_a11y_active()
            .then(|| nina_core::accessibility::completion(&frame, menu.as_ref()))
            .flatten();
        let live = window.is_a11y_active().then(|| {
            let speech = self
                .announcements
                .external(&frame, options.as_ref())
                .join(". ");
            crate::accessibility::announcements(speech)
        });
        let completion = options.zip(menu.as_ref()).and_then(|(node, layout)| {
            let accept = nina_core::accessibility::completion_accept(&frame, &node);
            NinaWorkspaceView::completion_accessibility(
                node,
                accept,
                &frame,
                layout,
                Some(grid),
                self.owner.clone(),
                transport_epoch,
            )
        });
        let menu_font = scene.type_scale.size_px(
            frame
                .role_fonts
                .get(&super::Role::Completion)
                .map_or(font_size, |f| f.size_px),
            super::ChromeRole::Popupmenu,
        );
        let close = self.owner.clone();
        let button = self.owner.clone();
        let keys = self.owner.clone();
        let input = self.owner.clone();
        let focus = self.focus.clone();
        let paint_owner = self.owner.clone();
        let painted = Rc::clone(&self.painted);
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(Self::pointer_move))
            .on_scroll(cx.listener(Self::scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::up))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::down))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::up))
            .bg(rgb_to_hsla(bg, 1.0))
            .text_color(rgb_to_hsla(fg, 1.0))
            .on_key_down(move |event, window, cx| {
                let _ = keys.update(cx, |owner, cx| {
                    let frame = owner.session.presented_frame();
                    if owner.session.transport_epoch() == transport_epoch
                        && frame.external_windows.get(&grid) == Some(&win)
                        && (frame.active_external_window() == Some(win)
                            || frame.mode.starts_with("cmdline"))
                    {
                        owner.handle_key_down(event, window, cx);
                    }
                });
            })
            .child(
                div()
                    .h(px(HEADER))
                    .flex()
                    .items_center()
                    .bg(rgb_to_hsla(fg, 0.12))
                    .child(
                        div()
                            .flex_1()
                            .pl_2()
                            .child("External window")
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move();
                            }),
                    )
                    .child(
                        div()
                            .id("close-external")
                            .role(gpui::Role::Button)
                            .aria_label("Close external window")
                            .cursor_pointer()
                            .px_3()
                            .child("×")
                            .on_click(move |_, _, cx| {
                                Self::close(&button, grid, win, transport_epoch, cx);
                            })
                            .on_a11y_action(accesskit::Action::Click, move |_, _, cx| {
                                Self::close(&close, grid, win, transport_epoch, cx);
                            }),
                    ),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        let rect = Rect::new(
                            bounds.origin.x.into(),
                            bounds.origin.y.into(),
                            bounds.size.width.into(),
                            bounds.size.height.into(),
                        );
                        let grid_font = super::GridFont {
                            ink: frame.role_fonts.get(&super::Role::Editor).map(|f| &f.ink),
                            family: &family,
                            size_px: font_size,
                            face,
                            fallbacks: font_fallbacks.as_ref(),
                            wide: wide_font.as_deref(),
                        };
                        let completion = super::Role::Completion;
                        let menu_ink =
                            grid_font.for_role(&frame, completion, role_fallbacks.get(&completion));
                        let role = super::Role::window(
                            frame.split_buffers.get(&win).and_then(|b| b.kind),
                            None,
                        );
                        let grid_font = grid_font.for_role(&frame, role, role_fallbacks.get(&role));
                        let surface = TiledWindowSurface::external(
                            &frame,
                            grid,
                            rect,
                            metrics,
                            font_resizing,
                        );
                        let Some(surface) = surface else {
                            painted.replace(None);
                            return;
                        };
                        let pinned = paint_owner
                            .update(cx, |view, _| {
                                if view.session.transport_epoch() != transport_epoch
                                    || !std::ptr::eq(view.session.presented_frame(), frame.as_ref())
                                {
                                    return false;
                                }
                                view.session.mark_external_painted(grid);
                                if let Some(layout) = &menu {
                                    view.session.report_popupmenu_height(layout.visible_rows);
                                }
                                true
                            })
                            .unwrap_or(false);
                        painted.replace(pinned.then(|| Painted {
                            surface: surface.clone(),
                            metrics,
                            menu: menu.clone(),
                        }));
                        paint_scrolling_grid(
                            window,
                            &mut cache.borrow_mut(),
                            &frame,
                            &surface,
                            metrics,
                            grid_font,
                            (fg, bg),
                            word.map_or(
                                super::GridPaint::Opacity(1.0),
                                super::GridPaint::Completing,
                            ),
                        );
                        let cursor = frame
                            .cursor
                            .filter(|c| c.grid == grid)
                            .map(|c| surface.cell_rect(c.row, c.col, metrics));
                        let preedit_painted = !frame.busy
                            && cursor.zip(frame.ime.preedit.as_deref()).is_some_and(
                                |(cur, text)| {
                                    let cells = &frame.grids[&grid];
                                    let content = Rect::new(
                                        rect.x,
                                        rect.y,
                                        rect.width.min(extent(cells.width, metrics.cell_width)),
                                        rect.height.min(extent(cells.height, metrics.line_height)),
                                    );
                                    super::paint_ime_preedit(
                                        window,
                                        cx,
                                        text,
                                        cur,
                                        content,
                                        grid_font,
                                        (fg, bg),
                                    )
                                },
                            );
                        if elevation
                            && let Some(layout) = &menu
                            && layout.allows_elevation()
                        {
                            super::paint_shadow(
                                window,
                                layout.reveal(frame.menu_alpha),
                                depth_ink,
                                frame.menu_alpha,
                            );
                        }
                        super::paint_completion(
                            window,
                            cx,
                            &mut cache.borrow_mut(),
                            menu.as_ref(),
                            &frame,
                            menu_ink,
                            menu_font,
                        );
                        if let Some(cur) = cursor {
                            if !preedit_painted {
                                paint_cursor(
                                    window,
                                    &mut cache.borrow_mut(),
                                    &frame,
                                    cur,
                                    metrics,
                                    grid_font,
                                    (fg, bg),
                                );
                            }
                            window.handle_input(
                                &focus,
                                NinaInputHandler {
                                    view: input,
                                    transport_epoch,
                                    external: Some((win, rect_to_bounds(cur))),
                                },
                                cx,
                            );
                        }
                    },
                )
                .flex_1()
                .w_full(),
            )
            .children(text)
            .children(live)
            .children(completion)
            .children(paste_notice)
            .into_any_element()
    }
}
