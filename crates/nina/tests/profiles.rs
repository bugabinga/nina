//! Profile acceptance and bounded fuzz-config tests against real Neovim v0.13.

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
use nina_core::protocol::OptionValue;
use nina_core::state::{PresentedFrame, SessionLifecycle, SessionLifecycleKind, UserAction};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh_temp_dir(label: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "nina-profile-{label}-{}-{}",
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

const WAIT: Duration = Duration::from_secs(5);

fn keys(session: &mut LiveSession, keys: &str) {
    session.send_user_action(UserAction::KeyInput { keys: keys.into() });
}

// Query Nvim independently of the state presented by Nina.
fn observe(session: &LiveSession, lua: &str) -> Value {
    session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![Value::Str(lua.into()), Value::Array(vec![])],
            WAIT,
        )
        .unwrap()
}

fn frame_after(session: &mut LiveSession, step: &str, check: impl Fn(&PresentedFrame) -> bool) {
    assert!(
        session.wait_until(WAIT, |s| {
            *s.lifecycle() == SessionLifecycle::Active && check(s.presented_frame())
        }),
        "{step}: expected Nina frame did not arrive ({:?})",
        session.lifecycle()
    );
}

fn quit_cleanly(session: &mut LiveSession) {
    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(WAIT, |s| {
        s.lifecycle().kind() == SessionLifecycleKind::ExitedCleanly
    }));
}

fn seed_workspace(dir: &Path) {
    std::fs::write(dir.join("main.txt"), b"nina_gate_alpha\nnina_gate_alpine\n").unwrap();
    std::fs::write(dir.join("side.txt"), b"split sentinel\n").unwrap();
    std::fs::write(dir.join("other.txt"), b"other tab\n").unwrap();
}

// A disposable nonrecursive binding exercises Nina's input path without
// depending on the user's mappings for editing, completion or Ex commands.
fn journey_keys(session: &mut LiveSession, mode: &str, input: &str, personal: bool) {
    if personal {
        session
            .rpc_call_sync(
                "nvim_buf_set_keymap",
                vec![
                    Value::Int(0),
                    Value::Str(mode.into()),
                    Value::Str("<F12>".into()),
                    Value::Str(input.into()),
                    Value::Map(vec![(Value::Str("noremap".into()), Value::Bool(true))]),
                ],
                WAIT,
            )
            .unwrap();
        keys(session, "<F12>");
    } else {
        keys(session, input);
    }
}

fn workspace_journey(session: &mut LiveSession, dir: &Path, personal: bool) {
    let original_tab = observe(session, "return vim.api.nvim_get_current_tabpage()")
        .as_i64()
        .unwrap();
    let original_win = observe(session, "return vim.api.nvim_get_current_win()")
        .as_i64()
        .unwrap();
    let main_buf = observe(session, "return vim.api.nvim_get_current_buf()")
        .as_i64()
        .unwrap();

    journey_keys(session, "n", "Gonina界Z nina_gate_al", personal);
    frame_after(session, "edit and dirty metadata", |f| {
        f.buffer_metadata.get(&main_buf).is_some_and(|m| m.modified)
            && f.cursor.is_some_and(|c| {
                f.grids.get(&c.grid).is_some_and(|g| {
                    (0..g.width.saturating_sub(2)).any(|col| {
                        f.cell_text(c.grid, c.row, col) == Some("界")
                            && f.cell_text(c.grid, c.row, col + 1) == Some("")
                            && f.cell_text(c.grid, c.row, col + 2) == Some("Z")
                    })
                })
            })
    });
    assert_eq!(
        observe(session, "return vim.api.nvim_get_current_line()").as_str(),
        Some("nina界Z nina_gate_al")
    );

    // Built-in current-buffer word completion, not a Lua-injected menu.
    journey_keys(session, "i", "<C-x><C-n>", personal);
    assert!(session.wait_until(WAIT, |s| {
        observe(s, "return #vim.fn.complete_info().items").as_i64() == Some(2)
    }));
    let selected = observe(session, "return vim.fn.complete_info().selected")
        .as_i64()
        .unwrap();
    let visible = observe(session, "return vim.fn.pumvisible()").as_i64() == Some(1);
    if visible {
        frame_after(session, "two completion choices", |f| {
            f.popupmenu.as_ref().is_some_and(|p| {
                p.items.len() == 2
                    && p.items.iter().any(|i| i.word == "nina_gate_alpha")
                    && p.items.iter().any(|i| i.word == "nina_gate_alpine")
                    && p.selected == selected
            })
        });
        let popup = session.presented_frame().popupmenu.as_ref().unwrap();
        if !personal {
            assert_eq!(popup.selected, 0);
            assert_eq!(popup.items[0].word, "nina_gate_alpha");
            assert_eq!(
                observe(session, "return vim.api.nvim_get_current_line()").as_str(),
                Some("nina界Z nina_gate_alpha")
            );
        }
        let item = popup
            .items
            .iter()
            .position(|i| i.word == "nina_gate_alpine")
            .unwrap();
        let generation = popup.generation;
        session.send_user_action(UserAction::AccessibleCompletion {
            item,
            generation,
            external_grid: None,
            accept: false,
        });
        frame_after(session, "select completion", |f| {
            f.popupmenu.as_ref().is_some_and(|p| {
                p.generation == generation && usize::try_from(p.selected) == Ok(item)
            })
        });
        session.send_user_action(UserAction::AccessibleCompletion {
            item,
            generation,
            external_grid: None,
            accept: true,
        });
    } else {
        assert!(personal, "controlled clean fixture must present the popup");
        assert!(session.presented_frame().popupmenu.is_none());
        let target = observe(
            session,
            "return vim.fn.complete_info().items[1].word == 'nina_gate_alpine' and 0 or 1",
        )
        .as_i64()
        .unwrap();
        let movement = if selected < target {
            "<C-n>".repeat((target - selected).try_into().unwrap())
        } else {
            "<C-p>".repeat((selected - target).try_into().unwrap())
        };
        journey_keys(session, "i", &format!("{movement}<C-y>"), personal);
    }
    frame_after(session, "accept completion", |f| f.popupmenu.is_none());
    assert!(session.wait_until(WAIT, |s| {
        observe(s, "return vim.fn.complete_info().mode").as_str() == Some("")
    }));
    assert_eq!(
        observe(session, "return vim.api.nvim_get_current_line()").as_str(),
        Some("nina界Z nina_gate_alpine"),
        "accept must commit the requested completion"
    );
    journey_keys(session, "i", "<Esc>:vsplit %:h/side.txt<CR>", personal);
    frame_after(session, "vertical split", |f| {
        f.placements.values().filter(|p| !p.floating).count() == 2
    });
    let side_win = observe(session, "return vim.api.nvim_get_current_win()")
        .as_i64()
        .unwrap();
    assert_ne!(side_win, original_win);
    assert_eq!(
        observe(session, "return vim.fn.expand('%:t')").as_str(),
        Some("side.txt")
    );
    let column = |win| {
        session
            .presented_frame()
            .placements
            .values()
            .find(|p| !p.floating && p.win == win)
            .unwrap()
            .screen_col
    };
    let splitright = observe(session, "return vim.o.splitright")
        .as_bool()
        .unwrap();
    assert_eq!(column(side_win) > column(original_win), splitright);
    assert_ne!(column(side_win), column(original_win));

    journey_keys(session, "n", ":tabedit %:h/other.txt<CR>", personal);
    frame_after(session, "open second tab", |f| {
        f.tabline.tabs.len() == 2
            && f.tabline.current_tab != original_tab
            && f.placements.values().filter(|p| !p.floating).count() == 1
    });
    let other_tab = observe(session, "return vim.api.nvim_get_current_tabpage()")
        .as_i64()
        .unwrap();
    assert_ne!(other_tab, original_tab);
    assert_eq!(session.presented_frame().tabline.current_tab, other_tab);
    assert_eq!(
        observe(session, "return vim.fn.expand('%:t')").as_str(),
        Some("other.txt")
    );
    let other_buf = observe(session, "return vim.api.nvim_get_current_buf()")
        .as_i64()
        .unwrap();
    journey_keys(session, "n", "A edited<Esc>", personal);
    frame_after(session, "second tab modified", |f| {
        f.mode == "normal"
            && f.buffer_metadata
                .get(&other_buf)
                .is_some_and(|m| m.modified)
    });
    journey_keys(session, "n", ":write<CR>", personal);
    assert!(
        session.wait_until(WAIT, |_| std::fs::read(dir.join("other.txt"))
            .is_ok_and(|bytes| bytes == b"other tab edited\n")),
        "second tab must save exactly its own edit"
    );

    // Bytes can reach disk before Nina receives the end of :write. A tab
    // action during the command prompt is correctly refused, not queued.
    frame_after(session, "second write returned to normal mode", |f| {
        f.mode == "normal"
            && f.tabline.current_buffer == other_buf
            && f.buffer_metadata
                .get(&other_buf)
                .is_some_and(|m| !m.modified)
    });
    let hidden = observe(session, "return vim.o.showtabline").as_i64() == Some(0);
    assert_eq!(session.presented_frame().sidebar_tabs().is_empty(), hidden);
    if hidden {
        journey_keys(session, "n", ":tabprevious<CR>", personal);
    } else {
        session.send_user_action(UserAction::SelectTab { tab: original_tab });
    }
    frame_after(session, "return to original split tab", |f| {
        f.tabline.current_tab == original_tab
            && [original_win, side_win]
                .iter()
                .all(|win| f.placements.values().any(|p| !p.floating && p.win == *win))
    });
    assert_eq!(
        observe(session, "return vim.api.nvim_get_current_tabpage()").as_i64(),
        Some(original_tab)
    );
    assert_eq!(
        observe(session, "return vim.api.nvim_get_current_win()").as_i64(),
        Some(side_win)
    );
    assert_eq!(
        std::fs::read(dir.join("main.txt")).unwrap(),
        b"nina_gate_alpha\nnina_gate_alpine\n",
        "main edit must still be unsaved"
    );
    journey_keys(session, "n", "<C-w>p:write<CR>", personal);
    frame_after(
        session,
        "save original buffer and clear dirty metadata",
        |f| {
            f.tabline.current_buffer == main_buf
                && f.buffer_metadata
                    .get(&main_buf)
                    .is_some_and(|m| !m.modified)
        },
    );
    assert_eq!(
        std::fs::read(dir.join("main.txt")).unwrap(),
        "nina_gate_alpha\nnina_gate_alpine\nnina界Z nina_gate_alpine\n".as_bytes()
    );
    assert_eq!(
        std::fs::read(dir.join("side.txt")).unwrap(),
        b"split sentinel\n"
    );
    assert_eq!(
        std::fs::read(dir.join("other.txt")).unwrap(),
        b"other tab edited\n"
    );
}

fn assert_ui2(session: &LiveSession) {
    assert_eq!(session.core().observed_ext_messages(), Some(true));
    let ui2 = observe(
        session,
        "local ui = package.loaded['vim._core.ui2']
         return not not (ui and ui.cmd and ui.msg and ui.cfg.enable ~= false)",
    );
    assert_eq!(ui2.as_bool(), Some(true), "ui2 must be enabled in Nvim");
}

#[test]
fn clean_profile_verifies_config_dependent_features_under_effective_settings() {
    let TempDir(ref dir) = fresh_temp_dir("clean");
    seed_workspace(dir);
    let init = dir.join("init-clean-ui2.lua");
    std::fs::write(
        &init,
        "vim.o.showtabline = 2\n\
         vim.api.nvim_create_autocmd('UIEnter', {\n\
           once = true,\n\
           callback = function() require('vim._core.ui2').enable({}) end,\n\
         })\n",
    )
    .unwrap();

    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim_args: Some(vec![
                "--clean".into(),
                "-u".into(),
                init.display().to_string(),
                dir.join("main.txt").display().to_string(),
            ]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();

    let mut session = LiveSession::start(cfg, isolated_spawn_env(dir, None), None);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(5)),
        SessionLifecycle::Active
    );

    assert_ui2(&session);
    assert_eq!(
        observe(&session, "return vim.tbl_contains(vim.v.argv, '--clean')").as_bool(),
        Some(true)
    );
    assert_clean_options(&mut session, "menu,popup", false, 1, 2, 2);

    // Colorscheme switch updates default_colors_set.
    let initial_colors = session.presented_frame().default_colors;
    session.send_user_action(UserAction::KeyInput {
        keys: ":colorscheme habamax<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().default_colors.is_some()
            && s.presented_frame().default_colors != initial_colors
    }));

    workspace_journey(&mut session, dir, false);
    keys(&mut session, ":echomsg 'clean_ui2_ok'<CR>");
    assert!(session.wait_until(WAIT, |s| {
        observe(
            s,
            "local history = vim.api.nvim_exec2('messages', { output = true }).output
             return history:find('clean_ui2_ok', 1, true) ~= nil",
        )
        .as_bool()
            == Some(true)
    }));
    assert_ui2(&session);
    quit_cleanly(&mut session);
}

#[test]
fn bounded_config_fuzz_variations_do_not_crash() {
    let TempDir(ref dir) = fresh_temp_dir("fuzz");

    // Deterministic matrix of trusted Neovim option combinations + rapid split/tab/resize actions.
    let configs = [
        (0u8, 0u8, 0u8, false),
        (1, 2, 2, true),
        (2, 3, 1, false),
        (0, 3, 2, true),
    ];

    for (idx, (cmdheight, laststatus, showtabline, wrap)) in configs.iter().enumerate() {
        let case_dir = dir.join(format!("case-{idx}"));
        std::fs::create_dir_all(&case_dir).unwrap();
        let init = case_dir.join("init.lua");
        std::fs::write(
            &init,
            format!(
                "vim.o.cmdheight = {cmdheight}\n\
                 vim.o.laststatus = {laststatus}\n\
                 vim.o.showtabline = {showtabline}\n\
                 vim.o.wrap = {wrap}\n\
                 vim.api.nvim_create_autocmd('UIEnter', {{\n\
                   once = true,\n\
                   callback = function() require('vim._core.ui2').enable({{}}) end,\n\
                 }})\n"
            ),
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

        let mut session = LiveSession::start(cfg, isolated_spawn_env(&case_dir, None), None);
        assert_eq!(
            session.wait_for_eligibility(Duration::from_secs(5)),
            SessionLifecycle::Active,
            "fuzz case {idx} failed eligibility"
        );

        session.send_user_action(UserAction::KeyInput {
            keys: ":vsplit<CR>:split<CR>:tabnew<CR>:tabclose<CR>".into(),
        });
        session.send_user_action(UserAction::Resize {
            columns: 60,
            lines: 18,
        });
        session.send_user_action(UserAction::Resize {
            columns: 92,
            lines: 28,
        });
        session.send_user_action(UserAction::KeyInput {
            keys: ":echo 'fuzz'<CR>:only<CR>".into(),
        });

        let healthy = session.wait_until(Duration::from_secs(5), |s| {
            *s.lifecycle() == SessionLifecycle::Active
                && s.presented_frame()
                    .grids
                    .get(&1)
                    .is_some_and(|g| g.width == 92 && g.height == 28)
        });
        assert!(
            healthy,
            "fuzz case {idx} crashed or failed to settle after resize (state: {:?})",
            session.lifecycle()
        );

        session.send_user_action(UserAction::RequestClose);
        assert!(
            session.wait_until(Duration::from_secs(5), |s| {
                s.lifecycle().kind() == SessionLifecycleKind::ExitedCleanly
            }),
            "fuzz case {idx} did not exit cleanly"
        );
    }
}

// Statusline ownership is derived from layout rules; check it against Nvim's own
// per-window status_height (getwininfo) and the current window, not Nina's model.
#[test]
fn status_lines_reach_only_the_split_nvim_drew_them_for() {
    use nina_core::accessibility::{Id, tree};
    use nina_core::presentation::scene::{
        CellMetrics, PresentationMemory, PresentationScene, SceneParams,
    };
    let TempDir(ref dir) = fresh_temp_dir("status-lines");
    let init = dir.join("init.lua");
    std::fs::write(
        &init,
        "vim.o.statusline = 'MARK%{win_getid()}MARK'\n\
         vim.api.nvim_create_autocmd('UIEnter', {\n\
           once = true,\n\
           callback = function() require('vim._core.ui2').enable({}) end,\n\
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
    let mut session = LiveSession::start(cfg, isolated_spawn_env(dir, None), None);
    assert_eq!(session.wait_for_eligibility(WAIT), SessionLifecycle::Active);
    keys(&mut session, ":vsplit<CR>:split<CR>");

    // Each tiled window: (handle, whether Nvim draws its own status line).
    let expected = |session: &LiveSession| -> Vec<(i64, bool)> {
        let value = observe(
            session,
            "local tab, cur, out = vim.fn.tabpagenr(), vim.api.nvim_get_current_win(), {}
             for _, info in ipairs(vim.fn.getwininfo()) do
               if info.tabnr == tab and vim.api.nvim_win_get_config(info.winid).relative == '' then
                 local own = vim.o.laststatus == 3 and info.winid == cur or info.status_height == 1
                 out[#out + 1] = { info.winid, own }
               end
             end
             return out",
        );
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                let pair = pair.as_array().unwrap();
                (pair[0].as_i64().unwrap(), pair[1].as_bool().unwrap())
            })
            .collect()
    };
    // Each split must contain exactly its own marker, as one extra final row, or nothing.
    let check = |session: &mut LiveSession, step: &str| {
        let windows = expected(session);
        assert_eq!(windows.len(), 3, "{step}");
        let mut last = String::new();
        let settled = session.wait_until(WAIT, |s| {
            let frame = s.presented_frame();
            let scene = PresentationScene::build(
                frame,
                &mut PresentationMemory::new(),
                SceneParams::baseline(2400.0, 1400.0, CellMetrics::default()),
            );
            let root = tree(frame, &scene, None);
            let actual: Vec<_> = windows
                .iter()
                .map(|&(win, _)| {
                    let node = root.children.iter().find(|n| n.id == Id::Window(win));
                    let height = frame
                        .placements
                        .values()
                        .find(|p| p.win == win)
                        .map(|p| p.height as usize);
                    node.zip(height).map(|(node, height)| {
                        let marks: Vec<_> = node.value.matches("MARK").collect();
                        let own = node.value.lines().last().unwrap_or_default().trim()
                            == format!("MARK{win}MARK");
                        (
                            marks.len() / 2,
                            own,
                            node.value.split('\n').count() - height,
                        )
                    })
                })
                .collect();
            let wanted: Vec<_> = windows
                .iter()
                .map(|&(_, own)| Some((usize::from(own), own, usize::from(own))))
                .collect();
            last = format!("{actual:?} != {wanted:?}");
            actual == wanted
        });
        assert!(settled, "{step}: (marks, own last row, extra rows) {last}");
    };
    for (laststatus, cmdheight) in [(0, 1), (1, 1), (2, 1), (3, 1), (3, 0), (2, 0), (0, 0)] {
        keys(
            &mut session,
            &format!(":set laststatus={laststatus} cmdheight={cmdheight}<CR>"),
        );
        check(
            &mut session,
            &format!("laststatus={laststatus} cmdheight={cmdheight}"),
        );
    }
    // 'cmdheight' is tabpage-local: returning to a taller command area must not
    // attach its rows to the bottom windows as status text.
    keys(&mut session, ":set laststatus=0 cmdheight=3<CR>");
    check(&mut session, "laststatus=0 cmdheight=3");
    keys(
        &mut session,
        ":tabnew<CR>:set cmdheight=1<CR>:tabprevious<CR>",
    );
    assert!(session.wait_until(WAIT, |s| {
        s.presented_frame().tabline.tabs.len() == 2
            && observe(s, "return vim.fn.tabpagenr()").as_i64() == Some(1)
    }));
    assert_eq!(
        observe(&session, "return vim.o.cmdheight").as_i64(),
        Some(3)
    );
    check(&mut session, "back in a cmdheight=3 tab");
    quit_cleanly(&mut session);
}

fn assert_clean_options(
    session: &mut LiveSession,
    completeopt: &str,
    splitright: bool,
    cmdheight: i64,
    laststatus: i64,
    showtabline: i64,
) {
    let settings = observe(
        session,
        "return {vim.o.completeopt, vim.o.splitright, vim.o.cmdheight,
                 vim.o.laststatus, vim.o.showtabline}",
    );
    let settings = settings.as_array().unwrap();
    assert_eq!(settings[0].as_str(), Some(completeopt), "completeopt");
    assert_eq!(settings[1].as_bool(), Some(splitright), "splitright");
    assert_eq!(settings[2].as_i64(), Some(cmdheight), "cmdheight");
    assert_eq!(settings[3].as_i64(), Some(laststatus), "laststatus");
    assert_eq!(settings[4].as_i64(), Some(showtabline), "showtabline");
    frame_after(
        session,
        "effective tabline setting and default colors",
        |f| {
            f.options.get("showtabline") == Some(&OptionValue::Int(showtabline))
                && f.default_colors.is_some()
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "Opt-in personal bugabinga profile check; run with --ignored on Linux"]
fn bugabinga_profile_opt_in_verifies_real_config_without_mutating_it() {
    use std::os::unix::fs::PermissionsExt;

    let TempDir(ref dir) = fresh_temp_dir("bugabinga");
    seed_workspace(dir);
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let config = home.join(".config/nvim");
    let site = home.join(".local/share/nvim/site");
    assert!(config.is_dir(), "missing Nvim config directory");
    let site = if site.is_dir() {
        site.canonicalize().unwrap()
    } else {
        site
    };

    // Same Linux boundary as qa:explore: recreate the paths for absolute package/query
    // symlinks, mount only config and site read-only, and never expose host home/sockets.
    // Nina inserts --embed first; the wrapper forwards it to Nvim, not bubblewrap.
    let wrapper = dir.join("nvim-profile");
    std::fs::write(
        &wrapper,
        r#"#!/bin/sh
exec /usr/bin/bwrap --unshare-all --unshare-user --disable-userns \
    --die-with-parent --new-session --clearenv \
    --setenv HOME "$PROFILE_HOME" --setenv PATH /usr/bin:/bin --setenv LANG C.UTF-8 \
    --setenv XDG_STATE_HOME /tmp/state --setenv XDG_CACHE_HOME /tmp/cache \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --proc /proc --dev /dev --tmpfs /tmp \
    --ro-bind "$PROFILE_CONFIG" "$PROFILE_HOME/.config/nvim" \
    --ro-bind-try "$PROFILE_SITE" "$PROFILE_HOME/.local/share/nvim/site" \
    --ro-bind "$PROFILE_NVIM" /opt/bin/nvim \
    --ro-bind "$PROFILE_RUNTIME" /opt/share/nvim/runtime \
    --ro-bind-try "$PROFILE_PARSERS" /opt/lib/nvim/parser \
    --bind "$PROFILE_WORK" /work --chdir /work /opt/bin/nvim "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut env = isolated_spawn_env(dir, None);
    let nvim = test_nvim::resolve_real_nvim_path().canonicalize().unwrap();
    let prefix = nvim.parent().unwrap().parent().unwrap();
    let runtime = prefix.join("share/nvim/runtime");
    let parsers = prefix.join("lib/nvim/parser");
    for (name, path) in [
        ("PROFILE_NVIM", nvim),
        ("PROFILE_RUNTIME", runtime.canonicalize().unwrap()),
        ("PROFILE_PARSERS", parsers),
        ("PROFILE_HOME", home),
        ("PROFILE_CONFIG", config.canonicalize().unwrap()),
        ("PROFILE_SITE", site),
        ("PROFILE_WORK", dir.clone()),
    ] {
        env.vars
            .insert(name.into(), path.into_os_string().into_string().unwrap());
    }

    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(wrapper.display().to_string()),
            nvim_args: Some(vec!["/work/main.txt".into()]),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    let mut session = LiveSession::start(cfg, env, None);
    assert_eq!(
        session.wait_for_eligibility(Duration::from_secs(15)),
        SessionLifecycle::Active,
        "bugabinga profile must reach Active under bubblewrap with its own ui2"
    );

    assert_ui2(&session);
    // ui2 can activate without the parser and then fail on the first Ex command.
    let grammar = observe(
        &session,
        "return vim.treesitter.get_string_parser('set number', 'vim'):parse()[1] ~= nil",
    );
    assert_eq!(grammar.as_bool(), Some(true), "ui2 needs the Vim parser");
    let isolated = observe(
        &session,
        "local config, site = vim.fn.stdpath('config'), vim.fn.stdpath('data') .. '/site'
         local function readonly(path)
           return vim.uv.fs_access(path, 'R') and not vim.uv.fs_access(path, 'W')
         end
         return vim.env.MYVIMRC and vim.fs.dirname(vim.env.MYVIMRC) == config
           and readonly(config) and (not vim.uv.fs_stat(site) or readonly(site))
           and vim.fn.stdpath('state') == '/tmp/state/nvim'
           and vim.fn.stdpath('cache') == '/tmp/cache/nvim'",
    );
    assert_eq!(
        isolated.as_bool(),
        Some(true),
        "expected the actual init with read-only config/packages and disposable state/cache"
    );
    let tabs = observe(&session, "return vim.o.showtabline")
        .as_i64()
        .unwrap();
    frame_after(&mut session, "effective tabline and colors", |f| {
        f.options.get("showtabline") == Some(&OptionValue::Int(tabs)) && f.default_colors.is_some()
    });
    workspace_journey(&mut session, dir, true);
    quit_cleanly(&mut session);
}
