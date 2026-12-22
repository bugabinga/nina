//! Live Neovim v0.13 workspace presentation acceptance tests (`NINA-SPEC-RUIBTQWT`).

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nina::msgpack::Value;
use nina::session::LiveSession;
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::presentation::scene::{
    CellMetrics, FloatRole, PresentationMemory, PresentationScene, SceneHit, SceneParams,
};
use nina_core::presentation::sidebar::{
    BUFFER_ROW_HEIGHT_PX, MIN_CONTRAST_BASE, MIN_CONTRAST_DISTINGUISHING, MIN_CONTRAST_REMAINING,
    SIDEBAR_WIDTH_PX, SidebarTarget, TAB_CARD_HEIGHT_PX, TITLE_BAND_HEIGHT_PX,
};
use nina_core::protocol::OptionValue;
use nina_core::replay::{Recorder, replay_capture};
use nina_core::state::{CoreEffect, SessionLifecycle, SystemBackground, UserAction};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh_temp_dir(label: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "nina-pres-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    TempDir(dir)
}

#[path = "../../../tests/support/nvim.rs"]
mod test_nvim;
use test_nvim::isolated_spawn_env;

#[cfg(unix)]
#[test]
fn owned_disconnect_reports_only_observed_process_status() {
    use nina_core::state::{DisconnectCause, RetryOffer};
    use std::os::unix::fs::PermissionsExt;

    let TempDir(ref dir) = fresh_temp_dir("owned-disconnect");
    let init = dir.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('UIEnter', {
           once = true,
           callback = function() require('vim._core.ui2').enable({}) end,
         })\n",
    )
    .unwrap();
    let wrapper = dir.join("nvim-wrapper");
    let executable = wrapper.display().to_string();
    let args = vec!["--clean".into(), "-u".into(), init.display().to_string()];
    let config = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(executable.clone()),
            nvim_args: Some(args.clone()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let env = isolated_spawn_env(dir, None);

    for (after_nvim, observed) in [
        ("exec 0<&- 1>&-\nexec /bin/sleep 30", None),
        ("exit 42", Some((Some(42), None))),
        ("kill -TERM $$", Some((None, Some(15)))),
        // A launcher can return success even when the editor was killed.
        ("exit 0", Some((Some(0), None))),
    ] {
        std::fs::write(&wrapper, format!("#!/bin/sh\nnvim \"$@\"\n{after_nvim}\n")).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut session = LiveSession::start(config.clone(), env.clone(), None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(5)),
            SessionLifecycle::Active
        );
        if after_nvim == "exit 0" {
            session.send_user_action(UserAction::KeyInput {
                keys: "iunsaved<Esc>".into(),
            });
            assert!(session.wait_until(Duration::from_secs(5), |s| {
                s.presented_frame().cursor.is_some_and(|cursor| {
                    s.presented_frame().cell_text(cursor.grid, 0, 0) == Some("u")
                })
            }));
            let pid = session
                .rpc_call_sync(
                    "nvim_eval",
                    vec![Value::Str("getpid()".into())],
                    Duration::from_secs(5),
                )
                .unwrap()
                .as_u64()
                .unwrap();
            assert!(
                std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status()
                    .unwrap()
                    .success()
            );
        } else {
            session.send_user_action(UserAction::RequestClose);
        }
        assert!(
            session.wait_until(Duration::from_secs(5), |s| {
                matches!(s.lifecycle(), SessionLifecycle::Disconnected { .. })
            }),
            "unexpected lifecycle: {:?}",
            session.lifecycle()
        );
        let SessionLifecycle::Disconnected { info } = session.lifecycle() else {
            unreachable!()
        };
        match (&info.cause, observed) {
            (
                DisconnectCause::ChildStatusUnknown {
                    executable: path,
                    detail,
                },
                None,
            ) => {
                assert_eq!(path, &executable);
                assert_ne!(detail, "");
            }
            (
                DisconnectCause::ChildExited {
                    executable: path,
                    exit_code,
                    signal,
                },
                Some(status),
            ) => {
                assert_eq!(path, &executable);
                assert_eq!((*exit_code, *signal), status);
            }
            (cause, _) => panic!("{after_nvim}: unexpected disconnect cause {cause:?}"),
        }
        assert!(!session.presented_frame().editable);
        assert_eq!(
            info.retry,
            RetryOffer::NewOwnedLaunch {
                executable: Some(executable.clone()),
                args: args.clone()
            }
        );
        assert_eq!(
            session.send_user_action(UserAction::KeyInput { keys: "i".into() }),
            []
        );
    }
}

fn scene_params() -> SceneParams {
    SceneParams::baseline(1280.0, 720.0, CellMetrics::default())
}

#[test]
fn showtabline_counts_tabs_not_listed_buffers_on_attach_and_live_changes() {
    use nina_core::accessibility::{self, Id};

    for (initial, initial_cards) in [(0, 0), (1, 0), (2, 1), (3, 1), (-1, 1)] {
        let dir = fresh_temp_dir("showtabline");
        let init = dir.0.join("init.lua");
        std::fs::write(
            &init,
            format!(
                "vim.o.showtabline = {initial}\n\
                 vim.api.nvim_create_autocmd('UIEnter', {{once=true, callback=function()\n\
                   require('vim._core.ui2').enable({{}})\n\
                   vim.cmd('badd beta.txt')\n\
                 end}})"
            ),
        )
        .unwrap();
        let mut session = start_presentation_session(&dir.0, &init);
        let mut memory = PresentationMemory::new();
        for (command, option, count, cards) in [
            ("", initial, 1, initial_cards),
            ("set showtabline=1", 1, 1, 0),
            ("tab split", 1, 2, 2),
            ("set showtabline=0", 0, 2, 0),
            ("set showtabline=2", 2, 2, 2),
            ("set showtabline=1", 1, 2, 2),
            ("tabclose", 1, 1, 0),
            ("set showtabline=2", 2, 1, 1),
            ("set showtabline=0", 0, 1, 0),
        ] {
            if !command.is_empty() {
                session.send_user_action(UserAction::KeyInput {
                    keys: format!(":{command}<CR>"),
                });
            }
            assert!(
                session.wait_until(Duration::from_secs(5), |s| {
                    let frame = s.presented_frame();
                    frame.options.get("showtabline") == Some(&OptionValue::Int(option))
                        && frame.tabline.tabs.len() == count
                        && frame.tabline.buffers.len() == 2
                }),
                "initial={initial}, command={command}"
            );
            let frame = session.presented_frame();
            let scene = PresentationScene::build(frame, &mut memory, scene_params());
            let sidebar = &scene.sidebar;
            assert_eq!(sidebar.tabs.len(), cards);
            assert_eq!(sidebar.buffers.len(), 2);
            assert!(sidebar.buffers[0].active);
            let tree = accessibility::tree(frame, &scene, None);
            let tabs = tree.children.iter().find(|node| node.id == Id::Tabs);
            assert_eq!(
                tabs.map(|node| node.children.len()),
                (cards > 0).then_some(cards)
            );
            let list = tree
                .children
                .iter()
                .find(|node| node.id == Id::Buffers)
                .unwrap();
            assert_eq!(list.children.len(), 2);
            assert_eq!(list.children[0].selected, Some(true));
        }
    }
}

#[test]
fn warmed_sidebar_tracks_live_tabline_fill_link() {
    use nina_core::presentation::sidebar::Rgb;

    let dir = fresh_temp_dir("sidebar-palette");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_set_hl(0, 'NinaFillA', { bg = '#112244' })
        vim.api.nvim_set_hl(0, 'NinaFillB', { bg = '#442211' })
        vim.api.nvim_set_hl(0, 'TabLine', { link = 'NinaFillB' })
        vim.api.nvim_set_hl(0, 'TabLineFill', { link = 'NinaFillA' })
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    let fill_received = |s: &LiveSession, expected| {
        let f = s.presented_frame();
        f.hl_groups
            .get("TabLineFill")
            .and_then(|id| f.hl_attrs.get(id))
            .and_then(|attr| attr.background)
            == Some(expected)
    };
    assert!(session.wait_until(timeout, |s| fill_received(s, 0x0011_2244)));
    let mut memory = PresentationMemory::new();
    let first = PresentationScene::build(session.presented_frame(), &mut memory, scene_params());
    assert_eq!(first.sidebar.theme.fill_bg, Rgb(0x0011_2244));
    session.send_user_action(UserAction::KeyInput {
        keys: ":hi! link TabLineFill NinaFillB<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| fill_received(s, 0x0044_2211)));
    let next = PresentationScene::build(session.presented_frame(), &mut memory, scene_params());
    assert_eq!(next.sidebar.theme.fill_bg, Rgb(0x0044_2211));
}

#[test]
fn cursor_style_follows_live_neovim_modes_and_external_grid() {
    use nina_core::protocol::CursorShape;

    let dir = fresh_temp_dir("gui-cursor");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.cmd('highlight NinaCursor guifg=#fedcba guibg=#123456')
        vim.o.guicursor = 'n:block,i:ver25-blinkwait100-blinkoff40-blinkon60-NinaCursor'
            .. ',r:hor50,c-ci:ver75'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    for (keys, mode, shape, percent) in [
        ("i", "insert", CursorShape::Vertical, 25),
        ("<Esc>R", "replace", CursorShape::Horizontal, 50),
        ("<Esc>:", "cmdline", CursorShape::Vertical, 75),
        ("<Esc>:set guicursor=<CR>i", "insert", CursorShape::Block, 0),
    ] {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(
            session.wait_until(timeout, |s| {
                let f = s.presented_frame();
                f.mode.starts_with(mode)
                    && f.cursor_style.cursor_shape == shape
                    && f.cursor_style.cell_percentage == percent
            }),
            "expected {mode} {shape:?} {percent}, got {} {:?}",
            session.presented_frame().mode,
            session.presented_frame().cursor_style
        );
        if percent == 25 {
            let f = session.presented_frame();
            let color = &f.hl_attrs[&f.cursor_style.attr_id];
            assert_eq!(
                (color.foreground, color.background),
                (Some(0x00fe_dcba), Some(0x0012_3456))
            );
            session.frame_tick(100);
            assert!(!session.presented_frame().cursor_visible);
            session.frame_tick(40);
            assert!(session.presented_frame().cursor_visible);
        }
    }
    session.send_user_action(UserAction::KeyInput {
        keys: concat!(
            "<Esc>:set guicursor=a:ver75<CR>",
            ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false,true),true,",
            "{external=true,width=30,height=6})<CR>i"
        )
        .into(),
    });
    assert!(session.wait_until(timeout, |s| {
        let f = s.presented_frame();
        f.mode == "insert"
            && f.active_external_window().is_some()
            && f.cursor_style.cursor_shape == CursorShape::Vertical
            && f.cursor_style.cell_percentage == 75
    }));
}

#[test]
fn language_map_cursor_tracks_nvim_in_live_and_replay() {
    let dir = fresh_temp_dir("language-map");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.cmd('highlight Primary guibg=#123456')
        vim.cmd('highlight Alternate guibg=#abcdef')
        vim.o.guicursor = 'a:block-Primary/Alternate'
        vim.cmd('lnoremap x y')
        vim.cmd('inoremap <F6> <C-^>')
        vim.bo.iminsert = 1
        vim.bo.imsearch = -1
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "language map");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let primary = 0x0012_3456;
    let alternate = 0x00ab_cdef;
    for (step, (keys, mode, color, external)) in [
        ("i", "insert", alternate, false),
        ("x<C-^>", "insert", primary, false),
        ("x<F6>", "insert", alternate, false),
        ("<Esc>", "normal", primary, false),
        ("/", "cmdline", alternate, false),
        ("<C-^>", "cmdline", primary, false),
        ("<Esc>i", "insert", primary, false),
        (
            "<Esc>:setlocal imsearch=1<CR>?",
            "cmdline",
            alternate,
            false,
        ),
        ("<Esc>:", "cmdline", primary, false),
        ("<C-^>", "cmdline", alternate, false),
        ("<C-^>", "cmdline", primary, false),
        (
            concat!(
                "<Esc>:lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false,true),true,",
                "{external=true,width=30,height=6})<CR>:setlocal iminsert=1<CR>i"
            ),
            "insert",
            alternate,
            true,
        ),
        ("<C-^>", "insert", primary, true),
    ]
    .into_iter()
    .enumerate()
    {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
        let matches = |f: &nina_core::state::PresentedFrame| {
            f.mode.starts_with(mode)
                && f.active_external_window().is_some() == external
                && f.hl_attrs
                    .get(&f.cursor_attr_id())
                    .and_then(|hl| hl.background)
                    == Some(color)
        };
        assert!(
            session.wait_until(timeout, |s| matches(s.presented_frame())),
            "step {step}: {} {:?}, language map {}",
            session.presented_frame().mode,
            session.presented_frame().cursor_style,
            session.presented_frame().language_map
        );
        assert!(matches(
            &replay_capture(&session.snapshot_capture().unwrap()).final_frame
        ));
        if step == 2 {
            // Nvim still owns both mappings: first character translated, second literal.
            assert!(session.wait_until(timeout, |s| {
                let frame = s.presented_frame();
                frame.cursor.is_some_and(|cursor| {
                    frame.cell_text(cursor.grid, 0, 0) == Some("y")
                        && frame.cell_text(cursor.grid, 0, 1) == Some("x")
                })
            }));
        }
    }
}

#[test]
fn external_completion_honors_startup_and_live_size_and_blend() {
    let dir = fresh_temp_dir("pumheight");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.pumheight = 3
        vim.o.pumwidth = 32
        vim.o.pumblend = 35
        vim.cmd('highlight PmenuSel blend=0')
        vim.o.completeopt = 'menuone,noselect'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        vim.keymap.set('i', '<F2>', function()
            local items = {}
            for i = 1, 25 do items[i] = string.format('candidate%02d', i) end
            vim.fn.complete(vim.fn.col('.'), items)
        end)
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    let menu = |s: &LiveSession| {
        PresentationScene::build(
            s.presented_frame(),
            &mut PresentationMemory::new(),
            scene_params(),
        )
        .popupmenu
    };
    for (keys, configured, limit, columns, blend, selected_blend, paged_selection) in [
        ("i<F2>", 3, 3, 32.0, 35, 0, 10),
        (
            concat!(
                "<Esc>:set pumheight=6 pummaxwidth=12 pumblend=65<CR>",
                ":hi PmenuSel blend=25<CR>i<F2>"
            ),
            6,
            6,
            12.0,
            65,
            25,
            11,
        ),
        // pumheight sets a maximum, not a minimum. The workspace provides ten slots.
        ("<Esc>:set pumheight=15<CR>i<F2>", 15, 10, 12.0, 65, 25, 15),
        ("<Esc>:set pumheight=0<CR>i<F2>", 0, 10, 12.0, 65, 25, 15),
    ] {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(
            session.wait_until(timeout, |s| {
                menu(s).is_some_and(|m| {
                    s.presented_frame().options.get("pumheight")
                        == Some(&OptionValue::Int(configured))
                        && m.visible_rows == limit
                        && (m.rect.width - columns * m.cell_width_px).abs() < 0.01
                })
            }),
            "expected {limit} visible rows and {columns} columns, got {:?}",
            menu(&session).map(|m| (m.visible_rows, m.rect.width / m.cell_width_px))
        );
        assert_eq!(
            session
                .presented_frame()
                .popupmenu
                .as_ref()
                .unwrap()
                .items
                .len(),
            25
        );
        assert!(menu(&session).unwrap().has_scrollbar);
        session.send_user_action(UserAction::KeyInput {
            keys: "<C-n>".repeat(8),
        });
        assert!(session.wait_until(timeout, |s| {
            s.presented_frame()
                .popupmenu
                .as_ref()
                .is_some_and(|m| m.selected == 7)
        }));
        let shown = menu(&session).unwrap();
        assert_eq!(shown.visible_rows, limit);
        assert_eq!(shown.scroll_top, 8_usize.saturating_sub(limit));
        assert_eq!(
            (shown.background_blend, shown.selected_blend),
            (blend, selected_blend)
        );
        session.report_popupmenu_height(shown.visible_rows);
        // PageDown uses fast nvim_input, which can overtake a non-fast height notification.
        // Check the editor's starting selection after processing the layout, not after a sleep.
        let selected = session
            .rpc_call_sync(
                "nvim_eval",
                vec![Value::Str("complete_info().selected".into())],
                timeout,
            )
            .unwrap();
        assert_eq!(selected.as_i64(), Some(7));
        session.send_user_action(UserAction::KeyInput {
            keys: "<PageDown>".into(),
        });
        // A three-row page advances three entries; the larger pages keep two rows of context.
        assert!(session.wait_until(timeout, |s| {
            s.presented_frame()
                .popupmenu
                .as_ref()
                .is_some_and(|m| m.selected == paged_selection)
        }));
    }
}

#[test]
fn ordinary_float_blend_tracks_overlaps_and_theme_changes_in_live_and_replay() {
    use nina_core::presentation::sidebar::Rgb;

    let dir = fresh_temp_dir("float-blend");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        local api = vim.api
        api.nvim_create_autocmd('UIEnter', {once=true, callback=function()
            require('vim._core.ui2').enable({})
            api.nvim_buf_set_lines(0, 0, -1, false, {'', '', '', '', string.rep('x', 40), ''})
            vim.cmd('hi Normal guibg=#204060 guifg=#f0f0f0')
            vim.cmd('hi Lower guibg=#20c060 guifg=#f0f0f0')
            vim.cmd('hi Peer guibg=#e02020')
            vim.cmd('hi Upper guibg=#2040e0 guifg=#303030')
            vim.cmd('hi Solid guibg=#e0e020 blend=0')
            vim.cmd('hi ClearCell guibg=#e0e020 blend=100')
            vim.cmd('hi Tint guibg=#e0e020 blend=75')
            local function float(group, col, width, z, blend)
                local buf = api.nvim_create_buf(false, true)
                local lines = group == 'Lower' and {'MMMMMMMMMMMMMMMMMM', '      界'}
                    or {'MMMM    ABC', '           '}
                api.nvim_buf_set_lines(buf, 0, -1, false, lines)
                local win = api.nvim_open_win(buf, false, {relative='editor', row=4,
                    col=col, width=width, height=2, zindex=z, style='minimal', border='none'})
                vim.wo[win].winhighlight = 'Normal:'..group
                vim.wo[win].winblend = blend
                return win, buf
            end
            float('Lower', 2, 22, 40, 50)
            local win, buf = float('Upper', 8, 24, 50, 50)
            float('Peer', 5, 11, 50, 0)
            local ns = api.nvim_create_namespace('samples')
            vim.cmd('hi BasePatch guibg=#a04060')
            api.nvim_buf_set_extmark(0, ns, 4, 10, {end_col=12, hl_group='BasePatch'})
            api.nvim_buf_set_extmark(buf, ns, 0, 4, {end_col=6, hl_group='Solid'})
            api.nvim_buf_set_extmark(buf, ns, 0, 6, {end_col=8, hl_group='ClearCell'})
            api.nvim_buf_set_extmark(buf, ns, 0, 8, {end_col=10, hl_group='Tint'})
            vim.keymap.set('n', '<F3>', function()
                vim.cmd('hi Upper guibg=#e04020 guifg=#303030')
                vim.wo[win].winblend = 25
                vim.cmd('hi Normal guifg=#c0c0c0')
            end)
        end})
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "ordinary floats");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    for (ink, overlap, patch, outside, foreground) in [
        (0xf0_f0_f0, 0x20_60_a0, 0x40_60_a0, 0x20_40_a0, 0x60_60_60),
        (0xc0_c0_c0, 0xb0_50_30, 0xc0_50_30, 0xb0_40_30, 0x45_45_45),
    ] {
        if ink == 0xc0_c0_c0 {
            session.send_user_action(UserAction::KeyInput {
                keys: "<F3>".into(),
            });
        }
        assert!(session.wait_until(timeout, |s| {
            let f = s.presented_frame();
            f.default_colors.is_some_and(|c| c.0 == ink)
                && f.placements.values().filter(|p| p.floating).count() == 3
        }));
        session.frame_tick(500);
        let replay = nina_core::replay::verify_determinism_and_rebatch_invariance(
            &session.snapshot_capture().unwrap(),
        )
        .unwrap();
        for frame in [session.presented_frame(), &replay.final_frame] {
            let scene =
                PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params());
            let upper = scene.floats.last().unwrap();
            assert_eq!(frame.placements[&upper.grid].screen_col, 8);
            let sample = |col: f32| {
                scene
                    .float_cell(
                        frame,
                        upper,
                        upper.rect.x + (col + 0.5) * scene.metrics.cell_width,
                        upper.rect.y + 0.5 * scene.metrics.line_height,
                    )
                    .unwrap()
            };
            // Lower green over editor blue = #208060. Red peer must not contribute.
            assert_eq!(sample(0.0).background, Rgb(overlap));
            assert_eq!(sample(0.0).foreground, Rgb(foreground));
            assert_eq!(sample(2.0).background, Rgb(patch));
            assert_eq!(sample(4.0).background, Rgb(0xe0_e0_20));
            assert_eq!(sample(6.0).background, Rgb(0x20_80_60));
            assert_eq!(sample(6.0).cell.text, "M");
            assert_eq!(sample(8.0).background, Rgb(0x50_98_50));
            assert_eq!(sample(18.0).background, Rgb(outside));
            let wide = scene
                .float_cell(
                    frame,
                    upper,
                    upper.rect.x + scene.metrics.cell_width * 0.5,
                    upper.rect.y + 1.5 * scene.metrics.line_height,
                )
                .unwrap();
            assert!(wide.wide && wide.cell.text == "界");
        }
    }
}

#[test]
fn external_completion_border_surrounds_only_visible_choices_in_live_and_replay() {
    use nina_core::presentation::scene::{PopupBorderStyle, SceneHit};
    use nina_core::presentation::sidebar::Rgb;

    let dir = fresh_temp_dir("pumborder");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.pumheight = 2
        vim.o.pumwidth = 28
        vim.o.pummaxwidth = 12
        vim.o.pumblend = 35
        vim.o.completeopt = 'menuone,noselect'
        vim.cmd('hi PmenuBorder guifg=#abc123 guibg=#304050 blend=0')
        vim.cmd('hi PmenuShadow guibg=#403020 blend=20')
        vim.cmd('hi PmenuShadowThrough guibg=#201010 blend=75')
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        vim.keymap.set('i', '<F2>', function()
            vim.fn.complete(1, {'alpha', 'beta', 'gamma', 'delta'})
        end)
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "popup borders");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    for (style, horizontal, vertical, left, top) in [
        ("rounded", 2.0, 2.0, 1.0, 1.0),
        ("shadow", 1.0, 1.0, 0.0, 0.0),
        (",,,|,,,,|", 2.0, 0.0, 1.0, 0.0),
        ("none", 0.0, 0.0, 0.0, 0.0),
    ] {
        session.send_user_action(UserAction::KeyInput {
            keys: format!("<Esc>:lua vim.o.pumborder='{style}'<CR>i<F2><Down><Down><Down>"),
        });
        assert!(
            session.wait_until(timeout, |s| {
                let frame = s.presented_frame();
                frame.options.get("pumborder").and_then(|v| v.as_str()) == Some(style)
                    && (style != "shadow" || frame.popup_shadows[1].blend == Some(75))
                    && frame.popupmenu.as_ref().is_some_and(|p| p.selected == 2)
            }),
            "{style}"
        );
        session.frame_tick(500);
        let replay = replay_capture(&session.snapshot_capture().unwrap());
        for frame in [session.presented_frame(), &replay.final_frame] {
            let menu =
                PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params())
                    .popupmenu
                    .unwrap();
            let (w, h) = (menu.cell_width_px, menu.row_height_px);
            let rect = menu.rect;
            assert_eq!(
                (menu.visible_rows, menu.scroll_top, menu.background_blend),
                (2, 1, 35)
            );
            assert!((rect.width - (12.0 + horizontal) * w).abs() < 0.01);
            let padding = if style == "none" { 8.0 } else { 0.0 };
            assert!((rect.height - (2.0 + vertical) * h - padding).abs() < 0.01);
            let y = rect.y + (top + 1.5) * h + padding * 0.5;
            assert_eq!(
                menu.hit_test_px(frame, rect.x + (left + 1.0) * w, y),
                Some(SceneHit::Completion { item: Some(2) })
            );
            if style == "none" {
                assert!(menu.border.is_none());
            } else {
                assert_eq!(
                    menu.hit_test_px(frame, rect.x + rect.width - w * 0.5, y),
                    Some(SceneHit::Completion { item: None })
                );
            }
            if style == "shadow" {
                let border = menu.border.as_ref().unwrap();
                assert_eq!((border.background, border.blend), (Rgb(0x40_30_20), 20));
                assert_eq!(border.through, (Rgb(0x20_10_10), 75));
            }
            if style == "rounded" {
                let border = menu.border.as_ref().unwrap();
                assert_eq!(border.style, PopupBorderStyle::Rounded);
                assert_eq!(
                    (border.foreground, border.background, border.blend),
                    (Rgb(0xab_c1_23), Rgb(0x30_40_50), 0)
                );
                assert_eq!(
                    menu.hit_test_px(frame, rect.x + 3.0 * w, rect.y + h * 0.5),
                    Some(SceneHit::Completion { item: None })
                );
            }
        }
        if style == "shadow" {
            let opening = session
                .presented_frame()
                .popupmenu
                .as_ref()
                .unwrap()
                .generation;
            for (color, blend) in [("abcdef", 46), ("403020", 20)] {
                let command = format!("hi PmenuShadow guibg=#{color} blend={blend}");
                session
                    .rpc_call_sync("nvim_command", vec![Value::Str(command)], timeout)
                    .unwrap();
                assert!(
                    session.wait_until(timeout, |s| s.presented_frame().popup_shadows[0].blend
                        == Some(blend)),
                    "shadow blend {blend}"
                );
                let run = replay_capture(&session.snapshot_capture().unwrap());
                for frame in [session.presented_frame(), &run.final_frame] {
                    assert_eq!(frame.popupmenu.as_ref().unwrap().generation, opening);
                    let menu = PresentationScene::build(
                        frame,
                        &mut PresentationMemory::new(),
                        scene_params(),
                    )
                    .popupmenu
                    .unwrap();
                    assert_eq!(menu.border.unwrap().blend, blend);
                }
            }
        }
    }
}

#[test]
fn rightleft_completion_mirrors_the_gutter_without_reversing_candidate_identity() {
    let dir = fresh_temp_dir("pum-rightleft");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.wo.rightleft = true
        vim.o.pumheight = 2
        vim.o.fillchars = 'trunc:?,truncrl:!'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        vim.keymap.set('i', '<F2>', function()
            vim.fn.complete(1, {'alpha', 'beta', 'gamma'})
        end)
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "ui2", "mirrored menu");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "i<F2>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.options.get("rightleft") == Some(&OptionValue::Bool(true))
            && frame.options.get("fillchars").and_then(OptionValue::as_str)
                == Some("trunc:?,truncrl:!")
            && frame.popupmenu.is_some()
    }));
    session.frame_tick(500);
    let replay = replay_capture(&session.snapshot_capture().unwrap());
    for frame in [session.presented_frame(), &replay.final_frame] {
        let menu = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params())
            .popupmenu
            .unwrap();
        let bar = menu.scrollbar().unwrap();
        assert_eq!(bar.x, menu.rect.x);
        let y = menu.first_row_y() + menu.row_height_px * 0.5;
        assert_eq!(
            menu.hit_test_px(frame, bar.x + 1.0, y),
            Some(SceneHit::Completion { item: None })
        );
        assert_eq!(
            menu.hit_test_px(frame, menu.panel().x + menu.panel().width - 1.0, y),
            Some(SceneHit::Completion { item: Some(0) })
        );
        assert_eq!(frame.popupmenu.as_ref().unwrap().items[0].word, "alpha");
    }
}

#[test]
fn filtering_retains_completion_width_only_until_the_menu_closes() {
    let dir = fresh_temp_dir("pum-filter");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.completeopt = 'menuone,noselect'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        vim.keymap.set('i', '<F2>', function()
            vim.fn.complete(1, {'a_very_long_completion_candidate', 'beta'})
        end)
        vim.keymap.set('i', '<F3>', function() vim.fn.complete(1, {'beta'}) end)
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let mut memory = PresentationMemory::new();
    let mut step = |keys: &str, count| {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame()
                .popupmenu
                .as_ref()
                .map_or(0, |p| p.items.len())
                == count
        }));
        PresentationScene::build(session.presented_frame(), &mut memory, scene_params())
            .popupmenu
            .map(|menu| menu.panel().width)
    };
    let wide = step("i<F2>", 2).unwrap();
    let filtered = step("b", 1).unwrap();
    assert!((filtered - wide).abs() < 0.01);
    assert_eq!(step("<C-e><BS>", 0), None);
    assert!(step("<F3>", 1).unwrap() < filtered);
}

#[test]
fn changing_completion_options_keeps_the_same_menu_and_selected_target() {
    use nina_core::presentation::scene::{PopupBorderStyle, SceneHit};

    let dir = fresh_temp_dir("pum-live-options");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.pumheight = 4
        vim.o.pumborder = 'none'
        vim.o.completeopt = 'menuone,noselect'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        vim.keymap.set('i', '<F2>', function()
            vim.fn.complete(1, {'alpha', 'beta', 'gamma', 'delta'})
        end)
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(
        config.launch_mode(),
        80,
        24,
        "clean+ui2",
        "live popup options",
    );
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "i<F2><Down><Down><Down>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.options.get("pumborder").and_then(|v| v.as_str()) == Some("none")
            && frame.popupmenu.as_ref().is_some_and(|p| p.selected == 2)
    }));
    let generation = session
        .presented_frame()
        .popupmenu
        .as_ref()
        .unwrap()
        .generation;
    let resize = "assert(vim.fn.pumvisible() == 1)
                  vim.o.pumheight = 2
                  vim.o.pumwidth = 28
                  vim.o.pummaxwidth = 12
                  vim.o.pumborder = 'double'";
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(resize.into()), Value::Array(vec![])],
            timeout,
        )
        .unwrap();
    assert!(session.wait_until(timeout, |s| {
        s.presented_frame()
            .options
            .get("pumborder")
            .and_then(|v| v.as_str())
            == Some("double")
    }));
    session.frame_tick(500);
    let replay = replay_capture(&session.snapshot_capture().unwrap());
    for frame in [session.presented_frame(), &replay.final_frame] {
        assert_eq!(frame.popupmenu.as_ref().unwrap().generation, generation);
        let menu = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params())
            .popupmenu
            .unwrap();
        assert_eq!(
            menu.border.as_ref().unwrap().style,
            PopupBorderStyle::Double
        );
        assert_eq!((menu.visible_rows, menu.scroll_top), (2, 1));
        assert!((menu.panel().width - 12.0 * menu.cell_width_px).abs() < 0.01);
        assert_eq!(
            menu.hit_test_px(
                frame,
                menu.panel().x + 1.0,
                menu.panel().y + 1.5 * menu.row_height_px
            ),
            Some(SceneHit::Completion { item: Some(2) })
        );
    }
}

#[test]
fn sidebar_returns_to_recent_views_without_replacing_other_splits() {
    let dir = fresh_temp_dir("sidebar-views");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let lua = |s: &mut LiveSession, code: &str| {
        s.rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            Duration::from_secs(5),
        )
        .unwrap()
    };
    let buffer = lua(
        &mut session,
        "local api = vim.api
         current = api.nvim_get_current_win
         focus = api.nvim_set_current_win
         target = api.nvim_get_current_buf()
         api.nvim_buf_set_name(target, 'target.txt')
         first = current()
         vim.cmd('vsplit')
         second = current()
         vim.cmd('new')
         spare = current()
         spare_buf = api.nvim_get_current_buf()
         vim.cmd('tab split')
         other = current()
         api.nvim_set_current_buf(target)
         vim.cmd('tabnew')
         empty = current()
         return target",
    )
    .as_i64()
    .unwrap();
    // Each synchronous query follows the sidebar notification on the same RPC stream.
    let mut check = |setup: &str, expected: &str| {
        lua(&mut session, setup);
        session.send_user_action(UserAction::SelectBuffer { buffer });
        let result = lua(
            &mut session,
            &format!(
                "return current() == {expected} and vim.api.nvim_get_current_buf() == target
                 and vim.api.nvim_win_get_buf(spare) == spare_buf"
            ),
        );
        assert_eq!(result, Value::Bool(true), "{setup} → {expected}");
    };
    check("focus(empty)", "other");
    check("focus(first); focus(spare)", "first");
    check("focus(second); focus(spare)", "second");
    check("focus(other); focus(spare)", "second");
    // The last matching window visited was in another tab, but the last matching
    // *tab* visited was the one containing the spare split.
    check("focus(other); focus(spare); focus(empty)", "second");
    check("focus(first)", "first");
    check(
        "vim.api.nvim_win_close(first, true); focus(spare)",
        "second",
    );
    check("vim.api.nvim_open_term(target, {}); focus(spare)", "second");
    // Neither a stale view nor an ineligible float may take the next edit.
    check(
        "focus(empty)
         local api = vim.api
         api.nvim_win_set_buf(second, spare_buf)
         api.nvim_win_set_buf(other, spare_buf)
         for _, hidden in ipairs({true, false}) do
           api.nvim_open_win(target, false, {
             relative='editor', row=1, col=1, width=12, height=2,
             hide=hidden, focusable=hidden,
           })
         end",
        "empty",
    );
}

#[test]
fn stale_sidebar_actions_cannot_switch_away_from_a_live_dirty_editor() {
    let dir = fresh_temp_dir("stale-activation");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        "
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
            vim.cmd('tabnew')
            vim.api.nvim_set_current_line('unsaved')
            vim.cmd('redrawtabline')
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    assert!(session.wait_until(timeout, |s| {
        let line = &s.presented_frame().tabline;
        line.buffers.len() == 2 && line.tabs.len() == 2 && line.current_tab == line.tabs[1].tab
    }));
    let line = &session.presented_frame().tabline;
    let buffer = line.buffers[0].buffer;
    let tab = line.tabs[0].tab;
    let lua = |s: &LiveSession, code: &str| {
        s.rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            timeout,
        )
        .unwrap()
    };
    // Invalidate both handles on the server, without pumping the redraw into Nina yet.
    lua(
        &session,
        &format!(
            "editor = vim.api.nvim_get_current_win()
        vim.bo[{buffer}].buflisted = false
        vim.o.showtabline = 0
        assert(vim.api.nvim_buf_is_valid({buffer}) and vim.api.nvim_tabpage_is_valid({tab}))"
        ),
    );
    for action in [
        UserAction::SelectBuffer { buffer },
        UserAction::SelectTab { tab },
    ] {
        assert_eq!(session.send_user_action(action).len(), 1);
        assert_eq!(
            lua(
                &session,
                "return vim.api.nvim_get_current_win() == editor
            and vim.bo.modified and vim.api.nvim_get_current_line() == 'unsaved'"
            ),
            Value::Bool(true)
        );
    }
    assert_eq!(
        lua(
            &session,
            "local history = vim.api.nvim_exec2('messages', { output=true }).output
            return history:find('Buffer no longer listed.', 1, true) ~= nil
               and history:find('Tab hidden.', 1, true) ~= nil"
        ),
        Value::Bool(true)
    );
}

#[test]
fn sidebar_switch_cannot_redirect_a_pending_operator() {
    for by_tab in [true, false] {
        let dir = fresh_temp_dir("operator-target");
        let (mut session, a, b) = delete_session(&dir.0);
        let timeout = Duration::from_secs(5);
        assert!(session.wait_until(timeout, |s| s.presented_frame().tabline.buffers.len() == 2));
        let other = session.presented_frame().tabline.buffers[1].buffer;
        let action = if by_tab {
            session.send_user_action(UserAction::KeyInput {
                keys: ":set showtabline=2 | tabedit b.txt | tabfirst<CR>".into(),
            });
            assert!(session.wait_until(timeout, |s| {
                let line = &s.presented_frame().tabline;
                line.tabs.len() == 2 && line.current_tab == line.tabs[0].tab
            }));
            UserAction::SelectTab {
                tab: session.presented_frame().tabline.tabs[1].tab,
            }
        } else {
            UserAction::SelectBuffer { buffer: other }
        };
        let lua = |s: &LiveSession, code: &str| {
            s.rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(code.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap()
        };
        let original = lua(&session, "return vim.api.nvim_get_current_buf()");
        session.send_user_action(UserAction::KeyInput { keys: "d".into() });
        // Leave the redraw queued. The live guard must work before Nina sees the operator.
        let deadline = std::time::Instant::now() + timeout;
        while lua(&session, "return vim.api.nvim_get_mode().mode").as_str() != Some("no") {
            assert!(std::time::Instant::now() < deadline);
        }
        let effects = session.send_user_action(action.clone());
        assert!(matches!(
            effects.as_slice(),
            [CoreEffect::SetCurrentTabpage { .. } | CoreEffect::SetCurrentBuf { .. }]
        ));
        // Barrier: the fast nvim_input notification must not overtake activation.
        assert_eq!(
            lua(&session, "return vim.api.nvim_get_current_buf()"),
            original
        );
        assert!(session.wait_until(timeout, |s| s.presented_frame().mode == "operator"));
        assert_eq!(
            session.send_user_action(action.clone()),
            [CoreEffect::ReportPendingOperator]
        );
        assert_eq!(
            lua(&session, "return vim.api.nvim_get_mode().mode").as_str(),
            Some("no")
        );
        session.send_user_action(UserAction::KeyInput {
            keys: "d:wa<CR>".into(),
        });
        assert!(
            session.wait_until(timeout, |_| std::fs::read(&a).unwrap_or_default()
                == b"keeper\n")
        );
        assert_eq!(
            std::fs::read_to_string(&b).unwrap(),
            "other\nkeeper\n",
            "by_tab={by_tab}"
        );
        assert!(session.wait_until(timeout, |s| s.presented_frame().mode == "normal"));
        assert_eq!(
            lua(
                &session,
                "return vim.api.nvim_exec2('messages', { output=true }).output
            :find('pending operator', 1, true) ~= nil"
            ),
            Value::Bool(true)
        );
        session.send_user_action(action);
        assert!(
            session.wait_until(timeout, |s| s.presented_frame().tabline.current_buffer
                == other)
        );
    }
}

fn delete_session(root: &Path) -> (LiveSession, PathBuf, PathBuf) {
    let init = root.join("init.lua");
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    std::fs::write(&a, "first\nkeeper\n").unwrap();
    std::fs::write(&b, "other\nkeeper\n").unwrap();
    std::fs::write(
        &init,
        r"
        local root = vim.env.HOME
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
            vim.cmd.cd(vim.fn.fnameescape(root))
            vim.cmd('edit a.txt | badd b.txt')
        end })
    ",
    )
    .unwrap();
    (start_presentation_session(root, &init), a, b)
}

#[test]
fn pending_delete_stays_on_the_visible_buffer_across_sidebar_activation() {
    let dir = fresh_temp_dir("command-target");
    let (mut session, a, b) = delete_session(&dir.0);
    let timeout = Duration::from_secs(5);
    assert!(session.wait_until(timeout, |s| s.presented_frame().tabline.buffers.len() == 2));
    let other = session.presented_frame().tabline.buffers[1].buffer;
    session.send_user_action(UserAction::KeyInput {
        keys: ":delete".into(),
    });
    assert!(session.wait_until(timeout, |s| s.presented_frame().mode.starts_with("cmdline")));
    for action in [
        UserAction::SidebarFocusToggle,
        UserAction::SidebarJump { to_first: false },
        UserAction::SidebarActivate,
        UserAction::SidebarFocusToggle,
        UserAction::SelectBuffer { buffer: other },
        UserAction::KeyInput {
            keys: "<CR>:wa<CR>".into(),
        },
    ] {
        session.send_user_action(action);
    }
    assert!(
        session.wait_until(timeout, |_| std::fs::read(&a).unwrap_or_default()
            == b"keeper\n")
    );
    assert_eq!(std::fs::read(b).unwrap(), b"other\nkeeper\n");
    // The write can reach disk before the redraw that dismisses the command line.
    assert!(session.wait_until(timeout, |s| s.presented_frame().mode == "normal"));
    session.send_user_action(UserAction::SelectBuffer { buffer: other });
    assert!(
        session.wait_until(timeout, |s| s.presented_frame().tabline.current_buffer
            == other)
    );
}

#[test]
fn live_nvim_tabs_buffers_theme_contrast_cmdheight_and_wide_split_hit_test() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("live-pres");
    let init = dir.0.join("init-pres.lua");
    std::fs::write(
        &init,
        "vim.o.showtabline = 2\n\
         vim.o.cmdheight = 0\n\
         vim.api.nvim_create_autocmd('UIEnter', {\n\
           once = true,\n\
           callback = function()\n\
             require('vim._core.ui2').enable({})\n\
             for i = 1, 13 do\n\
               vim.cmd('tabnew a/dir' .. i .. '/init.lua')\n\
             end\n\
             for i = 1, 50 do\n\
               local b = vim.api.nvim_create_buf(true, false)\n\
               vim.api.nvim_buf_set_name(b, 'pkg' .. i .. '/mod.rs')\n\
             end\n\
             vim.cmd('tabfirst')\n\
           end,\n\
         })\n",
    )
    .unwrap();

    let mut session = start_presentation_session(&dir.0, &init);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let f = s.presented_frame();
        f.inherited_guifont
            && f.tabline.tabs.len() >= 14
            && f.tabline.buffers.len() >= 60
            && matches!(f.options.get("cmdheight"), Some(OptionValue::Int(0)))
    }));

    let mut memory = PresentationMemory::new();
    let frame1 = session.presented_frame().clone();
    let scene1 = PresentationScene::build(&frame1, &mut memory, scene_params());

    // Fixed card heights, scrollable sidebar, WCAG contrast floors met.
    assert!(scene1.sidebar.tabs.len() >= 14);
    assert!(scene1.sidebar.buffers.len() >= 60);
    assert!(scene1.sidebar.overflows());
    assert!(
        scene1
            .sidebar
            .tabs
            .iter()
            .all(|t| (t.height - TAB_CARD_HEIGHT_PX).abs() < f32::EPSILON)
    );
    let pal = scene1.sidebar.theme.inactive;
    assert!(pal.base.contrast_ratio(pal.background) >= MIN_CONTRAST_BASE);
    assert!(pal.distinguishing.contrast_ratio(pal.background) >= MIN_CONTRAST_DISTINGUISHING);
    assert!(pal.remaining.contrast_ratio(pal.background) >= MIN_CONTRAST_REMAINING);

    // cmdheight = 0 reserves zero bottom rows.
    assert_eq!(scene1.command_area.cmdheight, 0);
    assert!(scene1.command_area.reserved_bottom_px.abs() < f32::EPSILON);

    // Clicking the second tab card in the sidebar switches to tab 2 by handle.
    let second_tab = scene1.sidebar.tabs[1].tab;
    let tab_hit = scene1.hit_test_px(&frame1, 40.0, scene1.sidebar.tabs[1].y + 10.0);
    assert_eq!(
        tab_hit,
        Some(SceneHit::Sidebar(SidebarTarget::Tab(second_tab)))
    );
    session.send_user_action(UserAction::SelectTab { tab: second_tab });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().tabline.current_tab == second_tab
    }));

    // Switch colorscheme + set cmdheight = 2 + edit `nina界Z` in split -> check contrast,
    // reserved bottom bar, and pixel-space wide-glyph hit target!
    session.send_user_action(UserAction::KeyInput {
        keys: ":colorscheme habamax<CR>:set cmdheight=2<CR>inina界Z<Esc>:vsplit<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let f = s.presented_frame();
        let tiled: Vec<_> = f.placements.values().filter(|p| !p.floating).collect();
        tiled.len() >= 2
            && tiled.iter().all(|p| f.cell_text(p.grid, 0, 6) == Some("Z"))
            && matches!(f.options.get("cmdheight"), Some(OptionValue::Int(2)))
    }));

    let frame2 = session.presented_frame().clone();
    let scene2 = PresentationScene::build(&frame2, &mut memory, scene_params());
    assert_eq!(scene2.command_area.cmdheight, 2);
    assert!(
        (scene2.command_area.reserved_bottom_px - 2.0 * scene_params().metrics.line_height).abs()
            < f32::EPSILON
    );

    // Explicitly choosing the stock list is different from inheriting it.
    let stock = session.presented_frame().options["guifont"].clone();
    session.send_user_action(UserAction::KeyInput {
        keys: ":lua vim.o.guifont = vim.api.nvim_get_option_info2('guifont', {}).default<CR>"
            .into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let f = s.presented_frame();
        !f.inherited_guifont && f.options.get("guifont") == Some(&stock)
    }));

    // Neovim reports 'guifont' and 'linespace' through option_set; Nina must resolve them into
    // the effective cell font (the accessibility zoom path) without any Nina-owned setting.
    session.send_user_action(UserAction::KeyInput {
        keys: ":set guifont=Monospace:h20:b linespace=3<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let f = s.presented_frame();
        f.options.get("guifont").and_then(OptionValue::as_str) == Some("Monospace:h20:b")
            && f.options.get("linespace").and_then(OptionValue::as_int) == Some(3)
    }));
    let f = session.presented_frame();
    let font = nina_core::font::resolve_effective_font(
        f.options.get("guifont").and_then(OptionValue::as_str),
        f.options.get("linespace").and_then(OptionValue::as_int),
        1000,
    );
    assert_eq!(font.family, "Monospace");
    assert!(font.bold);
    assert!(!font.from_defaults);
    assert!(
        (font.size_px - 20.0 * 4.0 / 3.0).abs() < 1e-3,
        "{}",
        font.size_px
    );
    assert_eq!(font.linespace_px, 3.0);
    // A larger font yields a larger line height, so the grid shrinks in rows: zoom works.
    assert!(font.size_px > nina_core::font::DEFAULT_FONT_SIZE_PX);
    let pal2 = scene2.sidebar.theme.active;
    assert!(pal2.base.contrast_ratio(pal2.background) >= MIN_CONTRAST_BASE);

    let right_win = scene2
        .windows
        .iter()
        .max_by(|a, b| a.rect.x.total_cmp(&b.rect.x))
        .unwrap();
    let click_x = right_win.rect.x + 6.5 * scene2.metrics.cell_width;
    let click_y = right_win.rect.y + 0.5 * scene2.metrics.line_height;
    match scene2.hit_test_px(&frame2, click_x, click_y) {
        Some(SceneHit::EditorCell(hit)) => {
            assert_eq!(hit.grid, right_win.grid);
            assert_eq!(hit.row, 0);
            assert_eq!(hit.col, 6);
            assert_eq!(hit.cell_text, "Z");
            assert!(!hit.is_wide_continuation);
        }
        other => panic!("expected EditorCell('Z') at col 6, got {other:?}"),
    }
}

#[test]
fn window_labels_follow_nvim_metadata_in_live_inspection_accessibility_and_replay() {
    use nina_core::{accessibility, inspection::Inspection};
    let dir = fresh_temp_dir("window-kinds");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "window roles");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    assert_eq!(
        session.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    let setup = r"
        local api = vim.api
        local source = api.nvim_get_current_win()
        vim.cmd('help help')
        vim.cmd('new')
        api.nvim_open_term(0, {})
        vim.cmd('copen 2')
        api.nvim_set_current_win(source)
        vim.lsp.util.open_floating_preview({'example'}, 'text', {
          focus_id = 'textDocument/hover',
        })
    ";
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(setup.into()), Value::Array(vec![])],
            timeout,
        )
        .unwrap();
    let labels = ["Help", "Terminal", "Quickfix", "LSP hover"];
    assert!(
        session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            labels.iter().all(|label| {
                frame
                    .placements
                    .values()
                    .any(|p| frame.window_label(p.win) == Some(*label))
            })
        }),
        "missing window metadata: {:?}",
        session
            .presented_frame()
            .split_buffers
            .values()
            .map(|b| b.kind)
            .collect::<Vec<_>>()
    );

    let replay = replay_capture(&session.snapshot_capture().unwrap());
    for frame in [session.presented_frame(), &replay.final_frame] {
        let scene = PresentationScene::build(
            frame,
            &mut PresentationMemory::new(),
            SceneParams::baseline(1000.0, 500.0, CellMetrics::default()),
        );
        let tree = accessibility::tree(frame, &scene, None);
        let inspection = Inspection::build(frame, &scene);
        for label in labels {
            assert!(
                tree.children
                    .iter()
                    .any(|node| node.name.starts_with(label)),
                "{label}"
            );
            assert!(
                inspection
                    .objects
                    .iter()
                    .any(|obj| obj.role.starts_with(label)),
                "{label}"
            );
        }
    }
}

#[test]
fn ui2_ownership_beats_colliding_filetype_and_zindex_and_follows_live_options() {
    let dir = fresh_temp_dir("ui2-identity");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({ msg = { targets = 'msg' } })
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    assert!(session.wait_until(timeout, |s| {
        s.presented_frame().options.contains_key("messagesopt")
    }));
    let plugin = session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![
                Value::Str(
                    r"
        local api = vim.api
        local buf = api.nvim_create_buf(false, true)
        local win = api.nvim_open_win(buf, false, {
          relative = 'editor', row = 3, col = 4, width = 12, height = 2, zindex = 199
        })
        vim.bo[buf].filetype = 'dialog'
        vim.o.cmdheight = 2
        vim.cmd('set messagesopt+=maxheight:35,pager:<CR>,timeout:4000')
        vim.cmd('echom 12345')
        api.nvim_win_set_config(require('vim._core.ui2').wins.cmd, { zindex = 42 })
        return win
    "
                    .into(),
                ),
                Value::Array(vec![]),
            ],
            timeout,
        )
        .unwrap()
        .as_i64()
        .unwrap();
    assert!(
        session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(1000.0, 500.0, CellMetrics::default()),
            );
            scene.command_area.cmdheight == 2
                && frame
                    .options
                    .get("messagesopt")
                    .and_then(OptionValue::as_str)
                    .is_some_and(|s| s.contains("maxheight:35"))
                && scene
                    .floats
                    .iter()
                    .any(|f| f.win == plugin && f.role == FloatRole::PluginFloat)
                && scene
                    .floats
                    .iter()
                    .any(|f| f.zindex == 42 && f.role == FloatRole::Command)
                && scene.floats.iter().any(|f| f.role == FloatRole::Message)
                && !scene.floats.iter().any(|f| f.role == FloatRole::Dialog)
        }),
        "registry: {:?}, placements: {:?}",
        session.presented_frame().ui2_windows,
        session.presented_frame().placements
    );
}

#[test]
fn command_reopens_after_dismissing_expanded_output() {
    let dir = fresh_temp_dir("command-reopen");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.cmdheight = 0
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
            vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.fn['repeat']({''}, 20))
            vim.api.nvim_win_set_cursor(0, {12, 0})
            vim.cmd('badd second.txt')
            vim.cmd('badd third.txt')
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let mut memory = PresentationMemory::new();
    for (keys, expected) in [
        (":echo 42<CR>", "42"),
        ("0:ls<CR>", "third.txt"),
        (":", ":"),
    ] {
        session.send_user_action(UserAction::KeyInput { keys: keys.into() });
        assert!(
            session.wait_until(Duration::from_secs(5), |s| {
                let frame = s.presented_frame();
                let metrics = CellMetrics::default();
                // Big enough for Nvim's 80x24 screen, so nothing is cropped.
                let params = SceneParams::baseline(1200.0, 24.0 * metrics.line_height, metrics);
                let scene = PresentationScene::build(frame, &mut memory, params);
                let Some(cmd) = scene.command_area.active_rect else {
                    return false;
                };
                let tree = nina_core::accessibility::tree(frame, &scene, None);
                if !tree
                    .children
                    .iter()
                    .any(|node| node.name == "Command" && node.value.contains(expected))
                {
                    return false;
                }
                // The command keeps Nvim's reported cells (frozen spec L33-L37), not the
                // editor cursor row.
                let Some((p, grid)) = frame
                    .placements
                    .values()
                    .find(|p| frame.ui2_windows.command == Some(p.win))
                    .and_then(|p| Some((p, frame.grids.get(&p.grid)?)))
                else {
                    return false;
                };
                let cells = |n: u32| f32::from(u16::try_from(n).unwrap());
                let reported = nina_core::presentation::scene::Rect::new(
                    scene.editor_rect.x + cells(p.screen_col) * metrics.cell_width,
                    cells(p.screen_row) * metrics.line_height,
                    cells(grid.width) * metrics.cell_width,
                    cells(grid.height) * metrics.line_height,
                );
                if cmd != reported {
                    return false;
                }
                // The final colon moves the previous output to ui2's dialog, which Nvim
                // places clear of the command line.
                if keys == ":" {
                    let Some(dialog) = scene.floats.iter().find(|f| f.role == FloatRole::Dialog)
                    else {
                        return false;
                    };
                    if !(dialog.rect.y + dialog.rect.height <= cmd.y
                        || cmd.y + cmd.height <= dialog.rect.y)
                    {
                        return false;
                    }
                }
                true
            }),
            "missing or misplaced command: {expected}"
        );
    }
}

#[test]
fn paged_dialog_keeps_all_published_choices_readable() {
    let dir = fresh_temp_dir("paged-dialog");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.o.cmdheight = 0
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
        function select_variant()
            local choices = {}
            for i = 1, 30 do
                choices[i] = ('Editorial correction: extraordinarily similar long alternative '
                    .. 'for the closing sentence, variant %02d'):format(i)
            end
            vim.ui.select(choices, { prompt = 'Choose an alternative:' }, function(item, index)
                local result = { tostring(index), tostring(item) }
                vim.fn.writefile(result, vim.fn.expand('~/selected.txt'))
            end)
        end
        ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    // Cell measurements and the editor grid from the h22, 1140×704 reproduction.
    let metrics = CellMetrics {
        cell_width: 17.66,
        line_height: 43.0,
    };
    let params = SceneParams::baseline(1140.0, 704.0, metrics).with_font_size(22.0 * 4.0 / 3.0);
    session.send_user_action(UserAction::Resize {
        columns: 35,
        lines: 16,
    });
    session.send_user_action(UserAction::KeyInput {
        keys: ":lua select_variant()<CR>".into(),
    });
    let mut memory = PresentationMemory::new();
    let mut previous_top = None;
    let mut seen = [false; 30];
    for _ in 0..30 {
        let mut page = None;
        assert!(
            session.wait_until(Duration::from_secs(5), |s| {
                let frame = s.presented_frame();
                let scene = PresentationScene::build(frame, &mut memory, params);
                let Some(dialog) = scene.floats.iter().find(|f| f.role == FloatRole::Dialog) else {
                    return false;
                };
                let Some(viewport) = frame.viewports.get(&dialog.grid) else {
                    return false;
                };
                if viewport.line_count != Some(31)
                    || previous_top.is_some_and(|top| viewport.topline <= top)
                {
                    return false;
                }
                let Some(prompt) = scene.command_area.active_rect else {
                    return false;
                };
                let tree = nina_core::accessibility::tree(frame, &scene, None);
                let body = tree
                    .children
                    .iter()
                    .find(|node| node.name == "Dialog")
                    .unwrap();
                assert_eq!(
                    body.omitted_cells, 0,
                    "page at {} clips cells",
                    viewport.topline
                );
                assert!(dialog.rect.y + dialog.rect.height <= prompt.y);
                // Nvim wraps the prompt at the 35-column editor width.
                assert!(tree.children.iter().any(|node| {
                    node.name == "Command"
                        && node.value.replace('\n', "").contains("or empty cancels):")
                }));
                page = Some((viewport.topline, body.value.clone()));
                true
            }),
            "no new dialog page after {previous_top:?}"
        );
        let (top, body) = page.unwrap();
        for (index, found) in seen.iter_mut().enumerate() {
            *found |= body.contains(&format!("variant {:02}", index + 1));
        }
        if seen[29] {
            break;
        }
        previous_top = Some(top);
        session.send_user_action(UserAction::KeyInput {
            keys: "<PageDown>".into(),
        });
    }
    let missing: Vec<_> = (1..=30)
        .zip(seen)
        .filter_map(|(i, found)| (!found).then_some(i))
        .collect();
    assert!(missing.is_empty(), "unreadable variants: {missing:?}");

    session.send_user_action(UserAction::KeyInput {
        keys: "30<CR>".into(),
    });
    let result = dir.0.join("selected.txt");
    let expected = "30\nEditorial correction: extraordinarily similar long alternative \
                    for the closing sentence, variant 30\n";
    assert!(session.wait_until(Duration::from_secs(5), |_| {
        std::fs::read_to_string(&result).is_ok_and(|text| text == expected)
    }));
}

/// ui2 windows reported by Nvim that are not the size-to-text msg window.
fn full_width_ui2_grids(capture: &nina_core::replay::Capture) -> BTreeMap<u64, FloatRole> {
    use nina_core::protocol::RedrawEvent;
    use nina_core::state::{AsyncCompletion, CoreInput};
    let mut roles = BTreeMap::new();
    let mut grids = BTreeMap::new();
    for input in &capture.inputs {
        match input {
            CoreInput::AsyncCompletion {
                completion: AsyncCompletion::Ui2Windows { windows },
            } => {
                for (win, role) in [
                    (windows.command, FloatRole::Command),
                    (windows.dialog, FloatRole::Dialog),
                    (windows.pager, FloatRole::Pager),
                ] {
                    if let Some(win) = win {
                        roles.insert(win, role);
                    }
                }
            }
            CoreInput::RedrawBatch { events } => {
                for event in events {
                    if let RedrawEvent::WinFloatPos { grid, win, .. } = event {
                        grids.insert(*grid, *win);
                    }
                }
            }
            _ => {}
        }
    }
    grids
        .into_iter()
        .filter_map(|(grid, win)| roles.get(&win).map(|&role| (grid, role)))
        .collect()
}

/// Nina narrows ui2's windows only because Nvim skips its float clamp for multigrid UIs.
/// Attach a bare multigrid UI to stock Nvim, without Nina's observer, and check that
/// this is still true. Fails as soon as stock Nvim reports a screen-wide window.
#[test]
fn stock_nvim_still_reports_ui2_wider_than_a_multigrid_screen() {
    use nina::rpc::{RpcClient, RpcEvent};
    use nina_core::protocol::RedrawEvent;
    use std::process::{Command, Stdio};

    let dir = fresh_temp_dir("ui2-upstream-width");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        "vim.o.cmdheight = 1\n\
         vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()\n\
           require('vim._core.ui2').enable({})\n\
         end })",
    )
    .unwrap();
    let env = isolated_spawn_env(&dir.0, None);
    let mut child = Command::new(test_nvim::resolve_real_nvim_path())
        .args(["--embed", "--clean", "-u"])
        .arg(&init)
        .env_clear()
        .envs(&env.vars)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let rpc = RpcClient::start(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let timeout = Duration::from_secs(5);
    let option = |name: &str| (Value::Str(name.into()), Value::Bool(true));
    rpc.call_sync(
        "nvim_ui_attach",
        vec![
            Value::Uint(60),
            Value::Uint(20),
            Value::Map(vec![
                option("rgb"),
                option("ext_linegrid"),
                option("ext_multigrid"),
            ]),
        ],
        timeout,
    )
    .unwrap();
    let lua = |code: &str| {
        rpc.call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            timeout,
        )
    };
    // ui2 creates its windows on the first cmdline or message event.
    rpc.call_sync("nvim_input", vec![Value::Str(":".into())], timeout)
        .unwrap();
    let deadline = std::time::Instant::now() + timeout;
    let command = loop {
        let win = lua("local ui = package.loaded['vim._core.ui2'] return ui and ui.wins.cmd or -1")
            .unwrap()
            .as_i64()
            .unwrap();
        if win > 0 {
            break win;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ui2 did not open its windows"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let columns = lua("return vim.o.columns").unwrap().as_u64().unwrap();
    assert_eq!(columns, 60);
    let (mut grid, mut width, mut sizes) = (None, None, BTreeMap::new());
    while width.is_none() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let Some(event) = rpc.recv_event_timeout(remaining) else {
            panic!("no grid reported for ui2's command window {command}");
        };
        let RpcEvent::Redraw(events) = event else {
            continue;
        };
        for event in events {
            match event {
                RedrawEvent::GridResize { grid, width, .. } => {
                    sizes.insert(grid, width);
                }
                RedrawEvent::WinFloatPos { grid: g, win, .. } if win == command => {
                    grid = Some(g);
                }
                _ => {}
            }
        }
        width = grid.and_then(|g| sizes.get(&g).copied());
    }
    let width = u64::from(width.unwrap());
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        width > columns,
        "upstream behavior changed (neovim#33909): stock Nvim now reports ui2's command \
         window {width} columns wide on a {columns}-column multigrid screen. Remove or \
         revisit the ui2 width clamp in crates/nina/src/observe_ui2.lua (fit_width)."
    );
}

#[test]
fn ui2_lays_out_its_full_width_windows_at_the_editor_width() {
    use nina_core::protocol::RedrawEvent;
    use nina_core::state::{CoreInput, PresentedFrame};
    type Settled = Box<dyn Fn(&PresentedFrame) -> bool>;

    for cmdheight in [0, 1] {
        let dir = fresh_temp_dir("ui2-width");
        let init = dir.0.join("init.lua");
        std::fs::write(
            &init,
            format!(
                "vim.o.cmdheight = {cmdheight}\n\
                 vim.api.nvim_create_autocmd('UIEnter', {{ once = true, callback = function()\n\
                   require('vim._core.ui2').enable({{}})\n\
                 end }})"
            ),
        )
        .unwrap();
        let config = presentation_config(&init);
        let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "ui2 width");
        let mut session =
            LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(5)),
            SessionLifecycle::Active
        );
        session.send_user_action(UserAction::Resize {
            columns: 60,
            lines: 20,
        });
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame()
                .grids
                .get(&1)
                .is_some_and(|g| (g.width, g.height) == (60, 20))
        }));
        let rows = |f: &PresentedFrame, role: FloatRole| -> Option<(u32, Vec<String>)> {
            let p = f
                .placements
                .values()
                .find(|p| f.ui2_windows.role(p.win) == Some(role))?;
            let grid = f.grids.get(&p.grid)?;
            let text = (0..grid.height)
                .map(|row| {
                    (0..grid.width)
                        .filter_map(|col| grid.cell(row, col).map(|c| c.text.as_str()))
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect();
            Some((grid.width, text))
        };
        // Nvim wraps 100 cells at the 60-column editor, as it does in a terminal.
        let wrapped = |fill: &str| vec![fill.repeat(60), fill.repeat(40)];
        let steps: [(String, Settled); 6] = [
            (
                ":echo repeat('e', 100)<CR>".into(),
                Box::new(move |f| {
                    rows(f, FloatRole::Command)
                        .is_some_and(|(w, r)| w == 60 && r.ends_with(&wrapped("e")))
                }),
            ),
            (
                format!("<Esc>:{}", "x".repeat(99)),
                Box::new(move |f| {
                    f.cursor.is_some_and(|c| (c.row, c.col) == (1, 40))
                        && rows(f, FloatRole::Command).is_some_and(|(w, r)| {
                            w == 60 && r == [format!(":{}", "x".repeat(59)), "x".repeat(40)]
                        })
                }),
            ),
            (
                format!(
                    "<Esc>:call confirm('{}', \"&Yes\\n&No\")<CR>",
                    "p".repeat(100)
                ),
                Box::new(move |f| {
                    rows(f, FloatRole::Dialog)
                        .is_some_and(|(w, r)| w == 60 && r.ends_with(&wrapped("p")))
                        && rows(f, FloatRole::Command)
                            .is_some_and(|(_, r)| r.first().is_some_and(|l| l.starts_with("[Y]es")))
                        && f.cursor.is_some_and(|c| (c.row, c.col) == (0, 13))
                }),
            ),
            (
                "n".into(),
                Box::new(move |f| f.mode == "normal" && rows(f, FloatRole::Dialog).is_none()),
            ),
            (
                ":echomsg repeat('h', 100)<CR>g<lt>".into(),
                Box::new(move |f| {
                    // ui2 schedules enter_pager after displaying the text. Until
                    // the cursor moves there, q would start recording a macro.
                    f.cursor.is_some_and(|c| {
                        f.placements
                            .get(&c.grid)
                            .is_some_and(|p| Some(p.win) == f.ui2_windows.pager)
                    }) && rows(f, FloatRole::Pager)
                        .is_some_and(|(w, r)| w == 60 && r.ends_with(&wrapped("h")))
                }),
            ),
            // The pager itself can be in normal mode. Until it disappears, ui2
            // routes the next typed command's output there instead of to cmd.
            (
                "q".into(),
                Box::new(move |f| f.mode == "normal" && rows(f, FloatRole::Pager).is_none()),
            ),
        ];
        let mut from = session.snapshot_capture().unwrap().inputs.len();
        for (keys, settled) in steps {
            session.send_user_action(UserAction::KeyInput { keys: keys.clone() });
            assert!(
                session.wait_until(Duration::from_secs(5), |s| settled(s.presented_frame())),
                "{keys} at cmdheight={cmdheight}: {:?}",
                [FloatRole::Command, FloatRole::Dialog, FloatRole::Pager]
                    .map(|role| rows(session.presented_frame(), role))
            );
            // Nina draws each ui2 window at its reported cells, unpanned: Nvim does the
            // wrapping and input scrolling, so the caret stays inside the window.
            let frame = session.presented_frame();
            let metrics = CellMetrics::default();
            let sized = |width| SceneParams::baseline(width, 20.0 * metrics.line_height, metrics);
            let editor_x =
                PresentationScene::build(frame, &mut PresentationMemory::new(), sized(2000.0))
                    .editor_rect
                    .x;
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                sized(editor_x + 60.0 * metrics.cell_width),
            );
            let cells = |n: u32| f32::from(u16::try_from(n).unwrap());
            for float in scene
                .floats
                .iter()
                .filter(|f| f.role != FloatRole::PluginFloat)
            {
                let p = &frame.placements[&float.grid];
                let grid = &frame.grids[&float.grid];
                assert_eq!(
                    float.rect,
                    nina_core::presentation::scene::Rect::new(
                        editor_x + cells(p.screen_col) * metrics.cell_width,
                        cells(p.screen_row) * metrics.line_height,
                        cells(grid.width) * metrics.cell_width,
                        cells(grid.height) * metrics.line_height,
                    ),
                    "{:?} after {keys}",
                    float.role
                );
                assert_eq!(
                    (float.scroll_row_start, float.scroll_col_start),
                    (0, 0),
                    "{:?} after {keys}: {:?} {:?}",
                    float.role,
                    frame.cursor,
                    float.rect
                );
            }
            if let Some(cursor) = scene.cursor_rect
                && let Some(float) = scene
                    .floats
                    .iter()
                    .find(|f| frame.cursor.is_some_and(|c| c.grid == f.grid))
            {
                assert!(
                    float.rect.contains(cursor.x, cursor.y)
                        && cursor.x + cursor.width <= float.rect.x + float.rect.width,
                    "caret {cursor:?} outside {:?} after {keys}",
                    float.role
                );
            }
            // Count each ui2 grid's placement and size updates for this input.
            let capture = session.snapshot_capture().unwrap();
            let roles = full_width_ui2_grids(&capture);
            let mut updates = BTreeMap::<u64, (u32, u32)>::new();
            for input in &capture.inputs[from..] {
                let CoreInput::RedrawBatch { events } = input else {
                    continue;
                };
                for event in events {
                    match *event {
                        RedrawEvent::WinFloatPos { grid, .. } if roles.contains_key(&grid) => {
                            updates.entry(grid).or_default().0 += 1;
                        }
                        RedrawEvent::GridResize { grid, width, .. }
                            if roles.contains_key(&grid) =>
                        {
                            assert!(
                                width <= 60,
                                "{:?} grid {grid} reported {width} columns after {keys}",
                                roles[&grid]
                            );
                            updates.entry(grid).or_default().1 += 1;
                        }
                        _ => {}
                    }
                }
            }
            // Widths never exceed the editor, so no clamp is being undone. Guard against a
            // runaway loop too: typing a wrapped command line legitimately moves the
            // window once per added row (≤ 6 observed, ≤ 4 without the clamp).
            assert!(
                updates.values().all(|&(pos, size)| pos <= 8 && size <= 8),
                "{keys} at cmdheight={cmdheight}: {updates:?}"
            );
            from = capture.inputs.len();
        }
        // A wider screen widens the windows again, up to the width ui2 asked for.
        session.send_user_action(UserAction::Resize {
            columns: 70,
            lines: 20,
        });
        assert!(session.wait_until(Duration::from_secs(5), |s| {
            s.presented_frame()
                .grids
                .get(&1)
                .is_some_and(|g| g.width == 70)
        }));
        session.send_user_action(UserAction::KeyInput {
            keys: ":echo repeat('w', 100)<CR>".into(),
        });
        // A late width clamp must remeasure already expanded output.
        for columns in [70, 40, 70] {
            if session.presented_frame().grids[&1].width != u32::from(columns) {
                session.send_user_action(UserAction::Resize { columns, lines: 20 });
            }
            let width = usize::from(columns);
            let expected: Vec<_> = (0..100)
                .step_by(width)
                .map(|start| "w".repeat(width.min(100 - start)))
                .collect();
            assert!(
                session.wait_until(Duration::from_secs(5), |s| {
                    rows(s.presented_frame(), FloatRole::Command)
                        .is_some_and(|(w, r)| w == u32::from(columns) && r.ends_with(&expected))
                }),
                "expanded output at {columns} columns, cmdheight={cmdheight}: {:?}",
                rows(session.presented_frame(), FloatRole::Command)
            );
        }
        // Unlike the command area, ui2 sizes the transient message to its text on every write.
        session.send_user_action(UserAction::KeyInput {
            keys: "<Esc>:lua require('vim._core.ui2').cfg.msg.targets.default='msg'<CR>\
                   :echomsg repeat('m', 100)<CR>"
                .into(),
        });
        for columns in [70, 60, 110] {
            session.send_user_action(UserAction::Resize { columns, lines: 20 });
            let width = usize::from(columns.min(100));
            let expected: Vec<_> = (0..100)
                .step_by(width)
                .map(|start| "m".repeat(width.min(100 - start)))
                .collect();
            assert!(
                session.wait_until(Duration::from_secs(2), |s| {
                    rows(s.presented_frame(), FloatRole::Message)
                        .is_some_and(|(w, r)| usize::try_from(w) == Ok(width) && r == expected)
                }),
                "msg at {columns} columns: {:?}",
                rows(session.presented_frame(), FloatRole::Message)
            );
        }
        nina_core::replay::verify_determinism_and_rebatch_invariance(
            &session.finish_capture().unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn live_nvim_shows_write_and_source_errors_at_default_and_zero_cmdheight() {
    let _ = nina::test_logging::init_test_logging();
    for (setup, cmdheight) in [("", 1), ("vim.o.cmdheight = 0", 0)] {
        for (keys, code, reason, columns) in [
            (
                "A changed<Esc>:w ~/blocker/out<CR>",
                "E212",
                "not a directory",
                80,
            ),
            (":source ~/broken.lua<CR>", "E5112", "unexpected", 80),
            // At 86 columns the reason wraps inside "unexpected" on Linux.
            (":source ~/broken.lua<CR>", "E5112", "unexpected", 86),
        ] {
            // The previous editor can still hold its swap file after the write
            // reaches disk. Never route the next command to a swap prompt.
            let dir = fresh_temp_dir("command-errors");
            let root = &dir.0;
            let original = root.join("original.txt");
            let init = root.join("init.lua");
            std::fs::write(root.join("blocker"), "not a directory\n").unwrap();
            std::fs::write(root.join("broken.lua"), "vim.o.number =\n").unwrap();
            std::fs::write(
                &init,
                format!(
                    "{setup}\n\
                     vim.api.nvim_create_autocmd('UIEnter', {{ once = true, callback = function()\n\
                       require('vim._core.ui2').enable({{}})\n\
                       vim.cmd.edit(vim.fn.expand('~/original.txt'))\n\
                     end }})"
                ),
            )
            .unwrap();
            // A second command typed while ui2's zero-height output is expanded
            // is intentionally routed to its pager. Exercise each initial frame.
            std::fs::write(&original, "Original\n").unwrap();
            let mut session = start_presentation_session(root, &init);
            if columns != 80 {
                session.send_user_action(UserAction::Resize { columns, lines: 24 });
            }
            assert!(session.wait_until(Duration::from_secs(5), |s| {
                let frame = s.presented_frame();
                frame
                    .grids
                    .get(&1)
                    .is_some_and(|g| g.width == u32::from(columns))
                    && frame
                        .tabline
                        .buffers
                        .iter()
                        .any(|b| b.name.ends_with("original.txt"))
            }));
            let mut memory = PresentationMemory::new();
            session.send_user_action(UserAction::KeyInput { keys: keys.into() });
            let node_text = |s: &LiveSession, memory: &mut PresentationMemory, name: &str| {
                let frame = s.presented_frame();
                let scene = PresentationScene::build(frame, memory, scene_params());
                if scene.command_area.cmdheight != cmdheight {
                    return None;
                }
                nina_core::accessibility::tree(frame, &scene, None)
                    .children
                    .into_iter()
                    .find(|node| node.name == name)
                    .map(|node| node.value)
            };
            let wait_for_error =
                |session: &mut LiveSession, memory: &mut PresentationMemory, name: &str| {
                    let mut status = None;
                    let found = session.wait_until(Duration::from_secs(5), |s| {
                        status = node_text(s, memory, name).map(|text| {
                            // Accessibility separates physical grid rows, including soft wraps.
                            // Keep every visible cell and require both fragments in one node.
                            let visible = text.replace('\n', "");
                            (
                                text.lines().count(),
                                visible.contains(code),
                                visible.contains(reason),
                            )
                        });
                        matches!(status, Some((_, true, true)))
                    });
                    assert!(
                        found,
                        "{code} at {columns}x24, cmdheight={cmdheight}: \
                    {name} (rows, code, reason) = {status:?}"
                    );
                };
            if cmdheight == 0 {
                // ui2 expands output that exceeds a zero-height command area itself.
                wait_for_error(&mut session, &mut memory, "Command");
            } else {
                // At positive height ui2 keeps errors collapsed behind its spill
                // indicator (runtime/lua/vim/_core/ui2/messages.lua:378-382).
                // Nina follows that height; the whole error stays in ui2's pager.
                let command_rows = |s: &LiveSession| {
                    let frame = s.presented_frame();
                    frame
                        .placements
                        .values()
                        .find(|p| frame.ui2_windows.command == Some(p.win))
                        .and_then(|p| frame.grids.get(&p.grid))
                        .map(|grid| grid.height)
                };
                assert!(
                    session.wait_until(Duration::from_secs(5), |s| {
                        // Either the whole error fits, or ui2 shows its first line
                        // followed by the spill indicator.
                        node_text(s, &mut memory, "Command")
                            .is_some_and(|text| text.contains(code) || text.contains("[+"))
                    }),
                    "missing {code} output at cmdheight={cmdheight}"
                );
                // Give a forced expansion time to arrive before checking it did not.
                session.wait_until(Duration::from_millis(300), |_| false);
                assert_eq!(command_rows(&session), Some(cmdheight));
                session.send_user_action(UserAction::KeyInput {
                    keys: "g<lt>".into(),
                });
                wait_for_error(&mut session, &mut memory, "Pager");
                session.send_user_action(UserAction::KeyInput { keys: "q".into() });
            }
            assert_eq!(std::fs::read(&original).unwrap(), b"Original\n");
            if code == "E212" {
                session.send_user_action(UserAction::KeyInput {
                    keys: ":w<CR>".into(),
                });
                assert!(session.wait_until(Duration::from_secs(5), |_| {
                    std::fs::read(&original).is_ok_and(|bytes| bytes == b"Original changed\n")
                }));
            }
        }
    }
}

#[test]
fn live_nvim_sidebar_switches_duplicate_unicode_and_uri_buffers_and_remembers_tabs() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("sidebar");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
vim.o.showtabline = 2
vim.o.cmdheight = 0
vim.api.nvim_create_autocmd('UIEnter', {
  once = true,
  callback = function() require('vim._core.ui2').enable({}) end,
})

function PopulateSidebar()
  local api = vim.api
  for _ = 1, 13 do vim.cmd.tabnew() end
  api.nvim_set_current_line('KEEP')
  vim.bo.modified = false
  vim.cmd.tabfirst()
  for i = 1, 47 do
    api.nvim_buf_set_name(api.nvim_create_buf(true, false), 'pkg' .. i .. '/mod.rs')
  end
  for _, item in ipairs({
    {'long-workspace-directory/東/shared/同名.rs', 'A'},
    {'long-workspace-directory/西/shared/同名.rs', 'BB'},
    {'oil://host/界//', 'URI'},
  }) do
    local buf = api.nvim_create_buf(true, false)
    api.nvim_buf_set_name(buf, item[1])
    api.nvim_buf_set_lines(buf, 0, -1, false, {item[2]})
    vim.bo[buf].modified = false
  end
end
",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    let mut memory = PresentationMemory::new();
    let mut params = scene_params();
    assert!(session.wait_until(timeout, |s| s.presented_frame().tabline.tabs.len() == 1));
    let small = PresentationScene::build(session.presented_frame(), &mut memory, params);
    assert!(!small.sidebar.overflows());

    session.send_user_action(UserAction::KeyInput {
        keys: ":lua PopulateSidebar()<CR>".into(),
    });
    assert!(
        session.wait_until(timeout, |s| {
            let tabline = &s.presented_frame().tabline;
            tabline.tabs.len() == 14 && tabline.buffers.len() >= 60
        }),
        "fixture did not publish 14 tabs and at least 60 listed buffers"
    );

    let crowded = PresentationScene::build(session.presented_frame(), &mut memory, params);
    let sidebar = &crowded.sidebar;
    assert!(sidebar.overflows());
    assert_eq!(sidebar.width_px, SIDEBAR_WIDTH_PX);
    assert_eq!(sidebar.width_px, small.sidebar.width_px);
    assert_eq!(crowded.editor_rect.x, sidebar.width_px);
    assert_eq!(sidebar.title_band_height_px(), TITLE_BAND_HEIGHT_PX);
    assert_eq!(
        sidebar.title_band_height_px(),
        small.sidebar.title_band_height_px()
    );
    assert_eq!(sidebar.tabs[0].y, small.sidebar.tabs[0].y);
    assert!(
        sidebar
            .tabs
            .iter()
            .all(|card| card.height == TAB_CARD_HEIGHT_PX)
    );
    assert!(
        sidebar
            .buffers
            .iter()
            .all(|row| row.height == BUFFER_ROW_HEIGHT_PX)
    );
    let first = &sidebar.tabs[0];
    let last = &sidebar.tabs[13];
    assert_eq!(first.index_label, " 1");
    assert_eq!(last.index_label, "14");
    assert_eq!(first.label.full_name, last.label.full_name);
    assert_eq!(
        sidebar.buffers.last().unwrap().label.full_name,
        "oil://host/界//"
    );
    assert!(first.active && first.snapshot.is_some());
    assert!(
        sidebar.tabs[1..]
            .iter()
            .all(|card| !card.active && card.snapshot.is_none())
    );

    let last_tab_target = SidebarTarget::Tab(last.tab);
    let y = click_sidebar(&mut session, &mut memory, &mut params, last_tab_target);
    let tab_scroll = params.sidebar_scroll_px;
    assert!(tab_scroll > 0.0);
    assert!(
        session.wait_until(timeout, |s| s.presented_frame().tabline.current_tab
            == last.tab)
    );
    let frame = session.presented_frame();
    let selected = PresentationScene::build(frame, &mut memory, params);
    assert_eq!(selected.sidebar.scroll_offset_px, tab_scroll);
    assert_eq!(
        selected.hit_test_px(frame, 40.0, y),
        Some(SceneHit::Sidebar(last_tab_target))
    );
    session.send_user_action(UserAction::KeyInput {
        keys: ":vsplit<CR>".into(),
    });
    assert!(
        session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame
                .placements
                .values()
                .filter(|p| !p.floating && frame.cell_text(p.grid, 0, 0) == Some("K"))
                .count()
                == 2
        }),
        "the last tab must present both splits before switching buffers"
    );
    let active_grid = session.presented_frame().cursor.unwrap().grid;
    let sibling_grid = session
        .presented_frame()
        .placements
        .values()
        .find(|p| !p.floating && p.grid != active_grid)
        .unwrap()
        .grid;

    for (path, ink, already_visible) in [
        ("東/shared/同名.rs", "A", false),
        ("西/shared/同名.rs", "B", false),
        ("oil://host/界//", "U", false),
        ("東/shared/同名.rs", "A", true),
        ("oil://host/界//", "U", true),
    ] {
        let row = sidebar
            .buffers
            .iter()
            .find(|row| row.label.full_name.ends_with(path))
            .unwrap();
        assert_eq!(row.index_label, format!("{:>4}", row.buffer));
        if ink == "U" {
            assert!(row.label.is_uri);
            assert_eq!(row.label.basename, "host/界//");
            assert_eq!(row.label.segments.len(), 1);
            assert_eq!(row.label.segments[0].text, "oil:");
        } else {
            let distinguishing = path.split_once('/').unwrap().0;
            assert_eq!(row.label.basename, "同名.rs");
            assert!(
                row.label
                    .segments
                    .iter()
                    .any(|p| p.distinguishing && p.text == format!("{distinguishing}/"))
            );
        }
        let scroll_before = params.sidebar_scroll_px;
        let target = SidebarTarget::Buffer(row.buffer);
        let y = click_sidebar(&mut session, &mut memory, &mut params, target);
        if already_visible {
            assert_eq!(params.sidebar_scroll_px, scroll_before);
        }
        assert!(
            session.wait_until(timeout, |s| {
                let f = s.presented_frame();
                f.tabline.current_buffer == row.buffer
                    && f.cell_text(active_grid, 0, 0) == Some(ink)
            }),
            "buffer selection did not update the current split: {path}"
        );
        let frame = session.presented_frame();
        assert_eq!(frame.tabline.current_tab, last.tab);
        assert_eq!(frame.cursor.unwrap().grid, active_grid);
        assert_eq!(frame.cell_text(sibling_grid, 0, 0), Some("K"));
        let scene = PresentationScene::build(frame, &mut memory, params);
        assert_eq!(scene.sidebar.scroll_offset_px, params.sidebar_scroll_px);
        assert_eq!(
            scene.hit_test_px(frame, 40.0, y),
            Some(SceneHit::Sidebar(target))
        );
        let selected = scene.sidebar.buffers.iter().find(|row| row.active).unwrap();
        assert_eq!(selected.buffer, row.buffer);
        assert_eq!(selected.label, row.label);
        assert_eq!((selected.y, selected.height), (row.y, row.height));
    }

    let visited = PresentationScene::build(session.presented_frame(), &mut memory, params);
    let uri_buffer = visited
        .sidebar
        .buffers
        .iter()
        .find(|row| row.active)
        .unwrap()
        .buffer;
    let snapshot = visited.sidebar.tabs[13].snapshot.as_ref().unwrap();
    assert!(visited.sidebar.tabs[13].active);
    assert_eq!(snapshot.windows.len(), 2);
    for (grid, len) in [(active_grid, 3), (sibling_grid, 4)] {
        let window = snapshot.windows.iter().find(|w| w.grid == grid).unwrap();
        assert!(
            window
                .spans
                .iter()
                .any(|s| s.row == 0 && s.col == 0 && s.len == len)
        );
    }

    let buffer_scroll = visited.sidebar.scroll_offset_px;
    assert!(buffer_scroll > tab_scroll);
    let first_tab_target = SidebarTarget::Tab(first.tab);
    let y = click_sidebar(&mut session, &mut memory, &mut params, first_tab_target);
    assert!(params.sidebar_scroll_px < tab_scroll);
    assert!(
        session.wait_until(timeout, |s| s.presented_frame().tabline.current_tab
            == first.tab)
    );
    // Change the visible tab's canvas without revisiting the hidden split.
    let new_bg = if snapshot.bg_rgb == 0x0011_2233 {
        0x0033_2211
    } else {
        0x0011_2233
    };
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":highlight Normal guibg=#{new_bg:06x}<CR>"),
    });
    assert!(
        session.wait_until(timeout, |s| {
            s.presented_frame()
                .default_colors
                .is_some_and(|(_, bg, _)| bg == new_bg)
        }),
        "fixture did not publish the changed canvas color"
    );
    let frame = session.presented_frame();
    let returned = PresentationScene::build(frame, &mut memory, params);
    assert_eq!(returned.sidebar.scroll_offset_px, params.sidebar_scroll_px);
    assert_eq!(
        returned.hit_test_px(frame, 40.0, y),
        Some(SceneHit::Sidebar(first_tab_target))
    );
    let remembered = &returned.sidebar.tabs[13];
    assert!(!remembered.active);
    let historical = remembered.snapshot.as_ref().unwrap();
    assert_eq!(historical.bg_rgb, snapshot.bg_rgb);
    assert_eq!(historical.windows, snapshot.windows);
    assert_eq!(remembered.y, last.y);
    assert_eq!(remembered.height, last.height);
    assert!(
        returned.sidebar.tabs[1..13]
            .iter()
            .all(|card| card.snapshot.is_none())
    );

    click_sidebar(&mut session, &mut memory, &mut params, last_tab_target);
    assert!(
        session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame.tabline.current_tab == last.tab
                && frame.tabline.current_buffer == uri_buffer
                && frame.cell_text(active_grid, 0, 0) == Some("U")
        }),
        "revisiting the remembered tab did not restore its selected URI buffer"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn restarted_sidebar_explains_missing_preview_until_tab_is_drawn() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("restart-tab-preview");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('UIEnter', {
           once = true,
           callback = function() require('vim._core.ui2').enable({}) end,
         })\n",
    )
    .unwrap();
    for (name, text) in [("alpha.txt", "alpha\n"), ("beta.txt", "beta\n")] {
        std::fs::write(dir.0.join(name), text).unwrap();
    }
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    let mut memory = PresentationMemory::default();
    let mut params = SceneParams::baseline(1140.0, 720.0, CellMetrics::default());
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":edit {}<CR>:vsplit<CR>", dir.0.join("alpha.txt").display()),
    });
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame
            .tab_snapshots
            .get(&frame.tabline.current_tab)
            .is_some_and(|p| p.windows.len() == 2)
    }));
    session.send_user_action(UserAction::KeyInput {
        keys: format!(":tabedit {}<CR>", dir.0.join("beta.txt").display()),
    });
    let ready = |s: &LiveSession, alpha: Option<usize>, beta: usize, active: usize| {
        let frame = s.presented_frame();
        let [first, second] = frame.tabline.tabs.as_slice() else {
            return false;
        };
        first.name.ends_with("alpha.txt")
            && second.name.ends_with("beta.txt")
            && frame.tabline.current_tab == [first.tab, second.tab][active]
            && frame.tab_snapshots.get(&first.tab).map(|p| p.windows.len()) == alpha
            && frame
                .tab_snapshots
                .get(&second.tab)
                .map(|p| p.windows.len())
                == Some(beta)
    };
    assert!(session.wait_until(timeout, |s| ready(s, Some(2), 1, 1)));
    session.send_user_action(UserAction::KeyInput {
        keys: ":restart<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        s.restart_count() == 1 && s.lifecycle() == &SessionLifecycle::Active && ready(s, None, 1, 1)
    }));
    let frame = session.presented_frame();
    let restored = PresentationScene::build(frame, &mut memory, params);
    let alpha = restored.sidebar.tabs[0].tab;
    let beta = restored.sidebar.tabs[1].tab;
    let tree = nina_core::accessibility::tree(frame, &restored, None);
    let tabs = &tree.children[0].children;
    // A temporary path may be elided on the card; its full name then precedes the status.
    let status = |tab: &nina_core::accessibility::Node| {
        tab.description
            .as_deref()
            .is_some_and(|d| d.ends_with("No preview yet"))
    };
    assert!(status(&tabs[0]), "{:?}", tabs[0].description);
    assert_eq!(tabs[0].selected, Some(false));
    assert!(!status(&tabs[1]), "{:?}", tabs[1].description);
    assert_eq!(tabs[1].selected, Some(true));

    for (tab, active) in [(alpha, 0), (beta, 1)] {
        click_sidebar(
            &mut session,
            &mut memory,
            &mut params,
            SidebarTarget::Tab(tab),
        );
        assert!(session.wait_until(timeout, |s| ready(s, Some(2), 1, active)));
        let frame = session.presented_frame();
        let scene = PresentationScene::build(frame, &mut memory, params);
        let tree = nina_core::accessibility::tree(frame, &scene, None);
        assert!(!tree.children[0].children.iter().any(status));
    }
    session.send_user_action(UserAction::KeyInput {
        keys: ":qa<CR>".into(),
    });
    assert!(session.wait_until(timeout, |s| s.lifecycle()
        == &SessionLifecycle::ExitedCleanly));
}

fn click_sidebar(
    session: &mut LiveSession,
    memory: &mut PresentationMemory,
    params: &mut SceneParams,
    target: SidebarTarget,
) -> f32 {
    let frame = session.presented_frame();
    let scene = PresentationScene::build(frame, memory, *params);
    let index = scene.sidebar.index_of(&target).unwrap();
    params.sidebar_scroll_px = scene.sidebar.scroll_to_reveal(index);
    let scrolled = PresentationScene::build(frame, memory, *params);
    let (_, y, height) = scrolled.sidebar.items().nth(index).unwrap();
    let y = y - scrolled.sidebar.scroll_offset_px;
    assert!(y >= 0.0 && y + height <= params.viewport_height_px);
    let center = y + height / 2.0;
    let hit = scrolled.hit_test_px(frame, 40.0, center);
    assert_eq!(hit, Some(SceneHit::Sidebar(target)));
    session.send_user_action(match hit.unwrap() {
        SceneHit::Sidebar(SidebarTarget::Tab(tab)) => UserAction::SelectTab { tab },
        SceneHit::Sidebar(SidebarTarget::Buffer(buffer)) => UserAction::SelectBuffer { buffer },
        _ => unreachable!(),
    });
    center
}

#[test]
fn desktop_appearance_reloads_the_owned_theme_until_background_is_pinned() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("appearance");
    let init = dir.0.join("init.lua");
    let colors = dir.0.join("colors");
    std::fs::create_dir(&colors).unwrap();
    std::fs::write(
        colors.join("two-variants.lua"),
        r"
        vim.g.colors_name = 'two-variants'
        local light = vim.o.background == 'light'
        vim.api.nvim_set_hl(0, 'Normal', {
            fg = light and '#201f1e' or '#ebeae9',
            bg = light and '#f3f2f1' or '#141312',
        })
        vim.api.nvim_set_hl(0, 'TabLine', { bg = light and '#e1e2e3' or '#232221' })
    ",
    )
    .unwrap();
    std::fs::write(
        &init,
        r"
        vim.opt.runtimepath:prepend(vim.env.HOME)
        vim.cmd.colorscheme('two-variants')
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "two variants", "test");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    let editor_state = |session: &LiveSession, lua: &str| {
        session
            .rpc_call_sync(
                "nvim_exec_lua",
                vec![Value::Str(lua.into()), Value::Array(vec![])],
                timeout,
            )
            .unwrap()
    };
    for (appearance, background, normal_bg, tab_bg) in [
        (SystemBackground::Light, "light", 0x00f3_f2f1, 0x00e1_e2e3),
        (SystemBackground::Dark, "dark", 0x0014_1312, 0x0023_2221),
    ] {
        session.set_system_background(Some(appearance));
        assert!(
            session.wait_until(timeout, |s| {
                let frame = s.presented_frame();
                frame
                    .default_colors
                    .is_some_and(|(_, bg, _)| bg == normal_bg)
                    && frame
                        .hl_groups
                        .get("TabLine")
                        .and_then(|id| frame.hl_attrs.get(id))
                        .and_then(|attr| attr.background)
                        == Some(tab_bg)
            }),
            "expected redraw colors for {background}"
        );
        assert_eq!(
            editor_state(&session, "return {vim.o.background, vim.g.colors_name}"),
            Value::Array(vec![
                Value::Str(background.into()),
                Value::Str("two-variants".into())
            ]),
        );
    }

    session.set_system_background(None);
    assert_eq!(
        editor_state(&session, "return vim.o.background").as_str(),
        Some("dark")
    );
    // Pin the already active value. A value-only guard would miss this explicit choice.
    editor_state(&session, "vim.o.background = 'dark'");
    session.set_system_background(Some(SystemBackground::Light));
    assert_eq!(
        editor_state(&session, "return vim.o.background").as_str(),
        Some("dark")
    );

    session.poll();
    let capture = session.snapshot_capture().unwrap();
    let replay = replay_capture(&capture);
    let requested = replay
        .all_effects
        .iter()
        .filter_map(|effect| match effect {
            CoreEffect::SyncBackground { background } => Some(*background),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        requested,
        [
            SystemBackground::Light,
            SystemBackground::Dark,
            SystemBackground::Light
        ]
    );
    assert_eq!(
        replay.final_frame.default_colors,
        session.presented_frame().default_colors
    );
}

#[cfg(unix)]
#[test]
fn desktop_appearance_leaves_a_multi_ui_owned_editor_unchanged() {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    use nina::rpc::RpcClient;

    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("shared-appearance");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    let ui_count = |session: &LiveSession| {
        session
            .rpc_call_sync("nvim_list_uis", vec![], timeout)
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    };
    let effective = |session: &LiveSession| {
        session
            .rpc_call_sync(
                "nvim_get_option_value",
                vec![Value::Str("background".into()), Value::Map(vec![])],
                timeout,
            )
            .unwrap()
    };
    session.set_system_background(Some(SystemBackground::Light));
    assert_eq!(effective(&session).as_str(), Some("light"));
    assert_eq!(ui_count(&session), 1);

    let address = session
        .rpc_call_sync(
            "nvim_get_vvar",
            vec![Value::Str("servername".into())],
            timeout,
        )
        .unwrap();
    let socket = UnixStream::connect(address.as_str().unwrap()).unwrap();
    let other = RpcClient::start(socket.try_clone().unwrap(), socket.try_clone().unwrap());
    other
        .call_sync(
            "nvim_ui_attach",
            vec![
                Value::Uint(80),
                Value::Uint(24),
                Value::Map(vec![(
                    Value::Str("ext_multigrid".into()),
                    Value::Bool(true),
                )]),
            ],
            timeout,
        )
        .unwrap();
    assert_eq!(ui_count(&session), 2);
    session.set_system_background(Some(SystemBackground::Dark));
    let while_shared = effective(&session);

    other.call_sync("nvim_ui_detach", vec![], timeout).unwrap();
    socket.shutdown(Shutdown::Both).unwrap();
    assert_eq!(while_shared.as_str(), Some("light"));
    assert_eq!(ui_count(&session), 1);

    session.set_system_background(None);
    session.set_system_background(Some(SystemBackground::Dark));
    assert_eq!(effective(&session).as_str(), Some("dark"));
    session.poll();
}

#[test]
fn mousefocus_rechecks_visual_selection_and_tab_in_nvim_after_paint() {
    let dir = fresh_temp_dir("mousefocus");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
          require('vim._core.ui2').enable({})
          vim.cmd('set mouse= nomousemoveevent mousefocus')
          vim.cmd('vnew')
          vim.fn.setline(1, 'abcdef')
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.follows_pointer() && frame.placements.values().filter(|p| !p.floating).count() == 2
    }));
    session.mark_frame_painted(&[]);
    let frame = session.presented_frame();
    let (&grid, target) = frame
        .placements
        .iter()
        .find(|(grid, p)| !p.floating && **grid != frame.cursor.unwrap().grid)
        .unwrap();
    let win = target.win;
    let hover = |s: &mut LiveSession| {
        assert_eq!(
            s.send_user_action(UserAction::HoverSplit { grid, win }),
            [CoreEffect::FocusHoveredSplit { win }]
        );
    };
    let lua = |s: &LiveSession, code: &str| {
        s.rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(code.into()), Value::Array(vec![])],
            timeout,
        )
        .unwrap()
    };

    // Intentionally don't pump redraws: every request uses the old Normal-mode paint.
    lua(&session, "vim.cmd('normal! vll')");
    hover(&mut session);
    assert_eq!(
        lua(
            &session,
            "return vim.fn.mode() == 'v' and vim.fn.col('v') == 1 and vim.fn.col('.') == 3"
        ),
        Value::Bool(true)
    );
    lua(&session, "vim.cmd('normal! v'); vim.cmd('tabnew')");
    hover(&mut session);
    assert_eq!(
        lua(&session, "return vim.fn.tabpagenr() == 2"),
        Value::Bool(true)
    );
    lua(&session, "vim.cmd('tabprevious'); vim.o.mousefocus = false");
    hover(&mut session);
    assert_eq!(
        lua(&session, "return vim.fn.winnr() == 1"),
        Value::Bool(true)
    );
    lua(&session, "vim.o.mousefocus = true");
    hover(&mut session);
    assert_eq!(
        lua(&session, "return vim.fn.winnr() == 2"),
        Value::Bool(true)
    );
}

#[cfg(unix)]
#[test]
fn non_multigrid_peer_keeps_the_editor_visible_and_clickable() {
    check_single_grid_peer(true, false);
}

#[cfg(unix)]
#[test]
fn non_multigrid_peer_while_a_float_has_focus() {
    check_single_grid_peer(true, true);
}

#[cfg(unix)]
#[test]
fn legacy_grid_peer_does_not_withdraw_ninas_linegrid() {
    check_single_grid_peer(false, false);
}

#[cfg(unix)]
fn check_single_grid_peer(linegrid: bool, focus_float: bool) {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    use nina::rpc::RpcClient;
    use nina_core::accessibility::{DEFAULT_GRID_KEY, Id, TextCells, tree_with_cells};

    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("mixed-grids");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.opt.mouse = 'a'
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
            vim.fn.setline(1, 'left buffer')
            vim.cmd('rightbelow vnew')
            vim.fn.setline(1, 'right buffer')
            vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), false,
                { relative = 'editor', row = 2, col = 3, width = 10, height = 2 })
        end })
    ",
    )
    .unwrap();
    let config = presentation_config(&init);
    let recorder = Recorder::new(config.launch_mode(), 80, 24, "clean+ui2", "mixed grids");
    let mut session = LiveSession::start(config, isolated_spawn_env(&dir.0, None), Some(recorder));
    let timeout = Duration::from_secs(5);
    let tiled_count = |s: &LiveSession| {
        s.presented_frame()
            .placements
            .values()
            .filter(|p| !p.floating)
            .count()
    };
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        tiled_count(s) == 2 && frame.mouse_enabled && frame.placements.values().any(|p| p.floating)
    }));
    let frame = session.presented_frame();
    let old_grid = frame.cursor.unwrap().grid;
    let old_float = frame.placements.values().find(|p| p.floating).unwrap().grid;
    let left = frame
        .placements
        .values()
        .find(|p| !p.floating && p.grid != old_grid)
        .unwrap();
    let (row, col, left_win, left_grid) = (left.screen_row, left.screen_col, left.win, left.grid);
    if focus_float {
        let win = frame.placements[&old_float].win;
        session
            .rpc_call_sync("nvim_set_current_win", vec![Value::Int(win)], timeout)
            .unwrap();
        assert!(session.wait_until(timeout, |s| {
            s.presented_frame()
                .cursor
                .is_some_and(|c| c.grid == old_float)
        }));
    }
    session.mark_frame_painted(&[]);

    let address = session
        .rpc_call_sync(
            "nvim_get_vvar",
            vec![Value::Str("servername".into())],
            timeout,
        )
        .unwrap();
    let address = address.as_str().unwrap();
    let socket = UnixStream::connect(address).unwrap();
    let other = RpcClient::start(socket.try_clone().unwrap(), socket.try_clone().unwrap());
    other
        .call_sync(
            "nvim_ui_attach",
            vec![
                Value::Uint(80),
                Value::Uint(24),
                Value::Map(vec![(
                    Value::Str("ext_linegrid".into()),
                    Value::Bool(linegrid),
                )]),
            ],
            timeout,
        )
        .unwrap();
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.cell_text(1, row, col) == Some("l")
    }));
    assert_eq!(tiled_count(&session), 0);
    if focus_float {
        session.send_user_action(UserAction::KeyInput {
            keys: "iX<Esc>".into(),
        });
        assert!(
            session.wait_until(timeout, |s| s.presented_frame().cell_text(old_float, 0, 0)
                == Some("X"))
        );
        let frame = session.presented_frame();
        let scene = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params());
        assert!(scene.floats.iter().any(|float| float.grid == old_float));
        assert!(
            tree_with_cells(frame, &scene, None, None)
                .children
                .iter()
                .any(|node| node.value.starts_with('X'))
        );
        session.send_user_action(UserAction::KeyInput {
            keys: ":wincmd p<CR>A?<Esc>".into(),
        });
        assert!(session.wait_until(timeout, |s| {
            let frame = s.presented_frame();
            frame
                .cursor
                .is_some_and(|c| c.grid == 1 && frame.cell_text(1, c.row, c.col) == Some("?"))
        }));
    }
    assert_eq!(session.presented_frame().cursor.unwrap().grid, 1);
    let frame = session.presented_frame();
    assert_eq!(
        frame.options.get("ext_multigrid"),
        Some(&OptionValue::Bool(true))
    );
    assert_eq!(
        frame.options.get("ext_linegrid"),
        Some(&OptionValue::Bool(true))
    );
    let scene = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params());
    let cell_center = |index| f32::from(u16::try_from(index).unwrap()) + 0.5;
    let hit = scene.hit_test_px(
        frame,
        scene.editor_rect.x + cell_center(col) * scene.metrics.cell_width,
        scene.editor_rect.y + cell_center(row) * scene.metrics.line_height,
    );
    let pointer = |grid, action: &str| UserAction::PointerCellClick {
        button: "left".into(),
        action: action.into(),
        modifier: String::new(),
        grid,
        row,
        col,
    };
    assert!(scene.windows.is_empty() && scene.floats.is_empty());
    let mut geometry = TextCells::new();
    let root = tree_with_cells(frame, &scene, None, Some(&mut geometry));
    let editor = root
        .children
        .iter()
        .find(|node| node.id == Id::DefaultGrid)
        .unwrap();
    assert_eq!(editor.active, Some(Id::DefaultCursor));
    assert!(editor.value.contains("left buffer") && editor.value.contains("right buffer"));
    let first = &geometry[&DEFAULT_GRID_KEY][0];
    assert_eq!(first.bounds.x, scene.editor_rect.x);
    assert_eq!(first.bounds.y, scene.editor_rect.y);
    for grid in [old_grid, old_float] {
        assert!(
            session.send_user_action(pointer(grid, "press")).is_empty(),
            "retired painted grid {grid} remained addressable"
        );
    }
    let target = hit.and_then(|hit| match hit {
        SceneHit::EditorCell(cell) => Some((cell.grid, cell.win, cell.row, cell.col)),
        _ => None,
    });
    assert_eq!(target, Some((1, None, row, col)));
    session.mark_frame_painted(&[]);
    let effect = session.send_user_action(pointer(1, "press"));
    assert_eq!(
        effect,
        [CoreEffect::SendMouse {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            grid: 1,
            row,
            col,
        }]
    );
    assert!(session.wait_until(timeout, |s| {
        s.rpc_call_sync("nvim_eval", vec![Value::Str("win_getid()".into())], timeout)
            .is_ok_and(|win| win.as_i64() == Some(left_win))
    }));
    let release = session.send_user_action(pointer(1, "release"));
    assert_eq!(
        release,
        [CoreEffect::SendMouse {
            button: "left".into(),
            action: "release".into(),
            modifier: String::new(),
            grid: 1,
            row,
            col,
        }]
    );
    session.send_user_action(UserAction::KeyInput {
        keys: "A!<Esc>".into(),
    });
    assert!(session.wait_until(timeout, |s| {
        s.presented_frame().cell_text(1, row, col + 11) == Some("!")
    }));
    session.mark_frame_painted(&[]);

    // A cold Nina attachment has never received any win_pos for these splits.
    let attach = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            server: Some(address.into()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut attached = LiveSession::start(attach, isolated_spawn_env(&dir.0, None), None);
    assert_eq!(
        attached.wait_for_eligibility(timeout),
        SessionLifecycle::Active
    );
    assert!(attached.wait_until(timeout, |s| {
        s.presented_frame().cell_text(1, row, col + 11) == Some("!")
            && s.presented_frame()
                .hit_test(col, row)
                .is_some_and(|hit| hit.grid == 1)
    }));
    assert_eq!(
        attached.send_user_action(UserAction::RequestClose),
        [CoreEffect::DetachUi]
    );
    drop(attached);
    assert_eq!(
        other
            .call_sync("nvim_get_current_line", vec![], timeout)
            .unwrap()
            .as_str(),
        Some("left buffer!")
    );

    other.call_sync("nvim_ui_detach", vec![], timeout).unwrap();
    socket.shutdown(Shutdown::Both).unwrap();
    assert!(session.wait_until(timeout, |s| tiled_count(s) == 2));
    assert!(
        session.send_user_action(pointer(1, "press")).is_empty(),
        "mixed paint outlived its layout"
    );
    session.mark_frame_painted(&[]);
    let mut expected_mouse = [effect, release].concat();
    for action in ["press", "release"] {
        let restored = session.send_user_action(pointer(left_grid, action));
        assert_eq!(
            restored,
            [CoreEffect::SendMouse {
                button: "left".into(),
                action: action.into(),
                modifier: String::new(),
                grid: left_grid,
                row,
                col,
            }]
        );
        expected_mouse.extend(restored);
    }
    assert!(session.wait_until(timeout, |s| {
        s.presented_frame()
            .cursor
            .is_some_and(|c| c.grid == left_grid && c.col == 0)
    }));
    let capture = session.snapshot_capture().unwrap();
    let split = nina_core::replay::rebatch_redraws_single_event(&capture);
    for input in [&capture, &split] {
        let replay = replay_capture(input);
        let replayed_mouse: Vec<_> = replay
            .all_effects
            .into_iter()
            .filter(|effect| matches!(effect, CoreEffect::SendMouse { .. }))
            .collect();
        assert_eq!(replayed_mouse, expected_mouse);
        assert_eq!(
            replay.final_frame.placements,
            session.presented_frame().placements
        );
    }
}

#[cfg(unix)]
#[test]
fn negotiated_off_tabline_and_popupmenu_yield_to_nvims_own_surfaces() {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    use nina::rpc::RpcClient;
    use nina_core::accessibility::{self, Id};

    let dir = fresh_temp_dir("negotiated-off");
    let init = dir.0.join("init.lua");
    std::fs::write(
        &init,
        r"
        vim.api.nvim_create_autocmd('UIEnter', { once = true, callback = function()
            require('vim._core.ui2').enable({})
            vim.cmd('badd beta.txt')
            vim.cmd('tab split')
        end })
    ",
    )
    .unwrap();
    let mut session = start_presentation_session(&dir.0, &init);
    let timeout = Duration::from_secs(5);
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.tabline.tabs.len() == 2
            && frame.tabline.buffers.len() == 2
            && frame.options.get("ext_tabline") == Some(&OptionValue::Bool(true))
    }));
    session.send_user_action(UserAction::KeyInput {
        keys: r"ggicalpha alphabeta alphagamma\<Esc>oalph\<C-N>".into(),
    });
    assert!(session.wait_until(timeout, |s| s.presented_frame().popupmenu.is_some()));
    let current_tab = session.presented_frame().tabline.current_tab;
    session.send_user_action(UserAction::SidebarFocusToggle);
    assert!(session.wait_until(timeout, |s| {
        s.presented_frame().sidebar_focus.focused == Some(SidebarTarget::Tab(current_tab))
    }));

    // Nvim intersects UI capabilities across every attached UI and announces the result.
    let address = session
        .rpc_call_sync(
            "nvim_get_vvar",
            vec![Value::Str("servername".into())],
            timeout,
        )
        .unwrap();
    let socket = UnixStream::connect(address.as_str().unwrap()).unwrap();
    let other = RpcClient::start(socket.try_clone().unwrap(), socket.try_clone().unwrap());
    other
        .call_sync(
            "nvim_ui_attach",
            vec![
                Value::Uint(80),
                Value::Uint(24),
                Value::Map(vec![(
                    Value::Str("ext_multigrid".into()),
                    Value::Bool(true),
                )]),
            ],
            timeout,
        )
        .unwrap();
    let yielded = |s: &LiveSession| {
        let frame = s.presented_frame();
        frame.options.get("ext_tabline") == Some(&OptionValue::Bool(false))
            && frame.options.get("ext_popupmenu") == Some(&OptionValue::Bool(false))
            && frame.popupmenu.is_none()
            && frame.sidebar_focus.focused.is_none()
    };
    assert!(session.wait_until(timeout, yielded));
    // A vanished card ends navigation without activating another item.
    assert_eq!(
        session
            .presented_frame()
            .last_sidebar_cancellation
            .map(|(_, target)| target),
        Some(SidebarTarget::Tab(current_tab))
    );
    assert_eq!(session.presented_frame().tabline.current_tab, current_tab);
    let check_yielded = |s: &LiveSession, label: &str| {
        let frame = s.presented_frame();
        let scene = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params());
        let tree = accessibility::tree(frame, &scene, None);
        assert!(frame.tabline.tabs.is_empty(), "{label}: tabs");
        assert!(frame.tabline.buffers.is_empty(), "{label}: buffers");
        assert!(scene.sidebar.tabs.is_empty(), "{label}: cards");
        assert!(scene.sidebar.buffers.is_empty(), "{label}: rows");
        assert!(
            tree.children.iter().all(|node| node.id != Id::Tabs),
            "{label}: tab cards remain accessible"
        );
        let list = tree
            .children
            .iter()
            .find(|node| node.id == Id::Buffers)
            .unwrap();
        assert!(
            list.children.is_empty(),
            "{label}: buffer rows remain accessible"
        );
    };
    check_yielded(&session, "after the other UI attached");

    session.send_user_action(UserAction::KeyInput {
        keys: r"\<Esc>:tabnew<CR>:badd gamma.txt<CR>".into(),
    });
    // Nvim's own state is the independent expectation; it draws both surfaces itself.
    let nvim_state = |s: &LiveSession, expression: &str| {
        s.rpc_call_sync("nvim_eval", vec![Value::Str(expression.into())], timeout)
            .ok()
            .and_then(|v| v.as_i64())
    };
    assert!(session.wait_until(timeout, |s| {
        nvim_state(s, "tabpagenr('$')") == Some(3)
            && nvim_state(s, "len(filter(getbufinfo(), 'v:val.listed'))") == Some(4)
    }));
    let _ = session.wait_event(Duration::from_millis(300));
    session.poll();
    check_yielded(&session, "after Nvim changed tabs and buffers");

    other.call_sync("nvim_ui_detach", vec![], timeout).unwrap();
    socket.shutdown(Shutdown::Both).unwrap();
    assert!(session.wait_until(timeout, |s| {
        let frame = s.presented_frame();
        frame.options.get("ext_tabline") == Some(&OptionValue::Bool(true))
            && frame.tabline.tabs.len() == 3
            && frame.tabline.buffers.len() == 4
    }));
    let frame = session.presented_frame();
    let scene = PresentationScene::build(frame, &mut PresentationMemory::new(), scene_params());
    assert_eq!(scene.sidebar.tabs.len(), 3);
    assert_eq!(scene.sidebar.buffers.len(), 4);
}

fn start_presentation_session(root: &Path, init: &Path) -> LiveSession {
    let mut session = LiveSession::start(
        presentation_config(init),
        isolated_spawn_env(root, None),
        None,
    );
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );
    session
}

fn presentation_config(init: &Path) -> nina_core::config::ResolvedConfig {
    resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap()
}
