//! Live Neovim v0.13 workspace presentation acceptance tests (`NINA-SPEC-RUIBTQWT`).

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::presentation::scene::{
    CellMetrics, EffectsConfig, MotionMode, PresentationMemory, PresentationScene, SceneHit,
    SceneParams,
};
use nina_core::presentation::sidebar::{
    MIN_CONTRAST_BASE, MIN_CONTRAST_DISTINGUISHING, MIN_CONTRAST_REMAINING, SidebarTarget,
    TAB_CARD_HEIGHT_PX,
};
use nina_core::protocol::OptionValue;
use nina_core::state::{SessionLifecycle, UserAction};

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nina-pres-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn resolve_real_nvim_path() -> PathBuf {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("nvim");
            if candidate.is_file() {
                if let Ok(canon) = std::fs::canonicalize(&candidate)
                    && canon.file_name().and_then(|n| n.to_str()) == Some("mise")
                {
                    continue;
                }
                return candidate;
            }
        }
    }
    PathBuf::from("/usr/bin/nvim")
}

fn clean_spawn_env(root: &Path) -> SpawnEnv {
    let nvim_dir = resolve_real_nvim_path()
        .parent()
        .expect("nvim parent dir")
        .display()
        .to_string();
    let mut vars = BTreeMap::new();
    vars.insert("HOME".into(), root.display().to_string());
    vars.insert(
        "XDG_CONFIG_HOME".into(),
        root.join("config").display().to_string(),
    );
    vars.insert(
        "XDG_DATA_HOME".into(),
        root.join("data").display().to_string(),
    );
    vars.insert(
        "XDG_STATE_HOME".into(),
        root.join("state").display().to_string(),
    );
    vars.insert(
        "XDG_CACHE_HOME".into(),
        root.join("cache").display().to_string(),
    );
    vars.insert("LC_ALL".into(), "C.UTF-8".into());
    vars.insert("PATH".into(), nvim_dir);
    SpawnEnv {
        clear_inherited: true,
        vars,
        remove: vec![],
    }
}

fn scene_params() -> SceneParams {
    SceneParams {
        viewport_width_px: 1280.0,
        viewport_height_px: 720.0,
        metrics: CellMetrics::default(),
        font_size_px: nina_core::font::DEFAULT_FONT_SIZE_PX,
        sidebar_scroll_px: 0.0,
        motion_mode: MotionMode::Auto,
        os_reduce_motion: false,
        effects: EffectsConfig::default(),
        pending_redraw_backlog: 0,
        font_resizing: false,
    }
}

#[test]
fn live_nvim_tabs_buffers_theme_contrast_cmdheight_and_wide_split_hit_test() {
    let _ = nina::test_logging::init_test_logging();
    let dir = fresh_temp_dir("live-pres");
    let init = dir.join("init-pres.lua");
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

    let cfg = resolve_launch_config_from_parts(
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
    .unwrap();

    let mut session = LiveSession::start(cfg, clean_spawn_env(&dir), None);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let f = s.presented_frame();
        f.tabline.tabs.len() >= 14
            && f.tabline.buffers.len() >= 60
            && matches!(f.options.get("cmdheight"), Some(OptionValue::Int(0)))
    }));

    let mut memory = PresentationMemory::new();
    let frame1 = session.presented_frame().clone();
    let scene1 = PresentationScene::build(&frame1, &mut memory, scene_params());

    // 14+ tabs & 60+ buffers: fixed card heights, scrollable sidebar, WCAG contrast floors met.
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

    let _ = std::fs::remove_dir_all(&dir);
}
