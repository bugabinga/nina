//! Profile acceptance and bounded fuzz-config tests against real Neovim v0.13.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test helpers panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nina::msgpack::Value;
use nina::session::{LiveSession, SpawnEnv};
use nina_core::config::{CliConfigOverrides, resolve_launch_config_from_parts};
use nina_core::state::{SessionLifecycle, SessionLifecycleKind, UserAction};

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nina-profile-{label}-{}-{}",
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

#[test]
fn clean_profile_verifies_config_dependent_features_under_effective_settings() {
    let dir = fresh_temp_dir("clean");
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

    // 1. Colorscheme switch updates default_colors_set.
    let initial_colors = session.presented_frame().default_colors;
    session.send_user_action(UserAction::KeyInput {
        keys: ":colorscheme habamax<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame().default_colors.is_some()
            && s.presented_frame().default_colors != initial_colors
    }));

    // 2. Listed buffer edit populates non-blocking buffer metadata (modified=true).
    session.send_user_action(UserAction::KeyInput {
        keys: "ialpha_word alpha_<C-n><Esc>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.presented_frame()
            .buffer_metadata
            .values()
            .any(|m| m.modified)
    }));

    // 3. ui2 message echo completes without crash and keeps ext_messages=true.
    session.send_user_action(UserAction::KeyInput {
        keys: ":echo 'clean_ui2_ok'<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.core().observed_ext_messages() == Some(true) && *s.lifecycle() == SessionLifecycle::Active
    }));

    // Discard scratch edit and exit cleanly.
    session.send_user_action(UserAction::KeyInput {
        keys: ":set nomodified<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(3), |s| {
        s.rpc_call_sync(
            "nvim_get_option_value",
            vec![
                Value::Str("modified".into()),
                Value::Map(vec![(Value::Str("buf".into()), Value::Int(0))]),
            ],
            Duration::from_secs(2),
        )
        .ok()
        .and_then(|v| v.as_bool())
            == Some(false)
    }));
    session.send_user_action(UserAction::RequestClose);
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        s.lifecycle().kind() == SessionLifecycleKind::ExitedCleanly
    }));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bounded_config_fuzz_variations_do_not_crash() {
    let dir = fresh_temp_dir("fuzz");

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

        let mut session = LiveSession::start(cfg, clean_spawn_env(&case_dir), None);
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

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "Opt-in personal bugabinga profile check; run with `-- --ignored`"]
fn bugabinga_profile_opt_in_verifies_real_config_without_mutating_it() {
    let dir = fresh_temp_dir("bugabinga");
    let real_nvim = resolve_real_nvim_path();

    // Keep real HOME/XDG_CONFIG_HOME/XDG_DATA_HOME read-only; isolate state & cache to temp dir
    // so ShaDa/swap/log writes never pollute the user's daily directories.
    let mut vars = BTreeMap::new();
    vars.insert(
        "XDG_STATE_HOME".into(),
        dir.join("state").display().to_string(),
    );
    vars.insert(
        "XDG_CACHE_HOME".into(),
        dir.join("cache").display().to_string(),
    );

    let cfg = resolve_launch_config_from_parts(
        &CliConfigOverrides {
            nvim: Some(real_nvim.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
        None,
    )
    .unwrap();

    let spawn_env = SpawnEnv {
        clear_inherited: false,
        vars,
        remove: vec!["NVIM".into(), "NVIM_LISTEN_ADDRESS".into()],
    };

    let mut session = LiveSession::start(cfg, spawn_env, None);
    let state = session.wait_for_eligibility(Duration::from_secs(15));
    assert_eq!(
        state,
        SessionLifecycle::Active,
        "bugabinga profile must reach Active with ui2 enabled by user config"
    );

    // Independently assert real config loaded (non-empty colors_name & ui2 ext_messages active).
    let colors = session
        .rpc_call_sync(
            "nvim_exec_lua",
            vec![
                Value::Str("return vim.g.colors_name or ''".into()),
                Value::Array(vec![]),
            ],
            Duration::from_secs(5),
        )
        .unwrap();
    let colors_name = colors.as_string_lossy().unwrap_or_default();
    assert!(
        !colors_name.is_empty(),
        "expected bugabinga profile to load its configured colorscheme, got empty colors_name"
    );
    assert_eq!(session.core().observed_ext_messages(), Some(true));
    assert!(session.presented_frame().default_colors.is_some());

    // Exercise split + wide glyph + clean quit without modifying personal config.
    session.send_user_action(UserAction::KeyInput {
        keys: ":enew<CR>inina界Z<Esc>:vsplit<CR>".into(),
    });
    assert!(session.wait_until(Duration::from_secs(5), |s| {
        let frame = s.presented_frame();
        frame.placements.values().filter(|p| !p.floating).count() >= 2
    }));

    session.send_user_action(UserAction::KeyInput {
        keys: ":qa!<CR>".into(),
    });

    let _ = std::fs::remove_dir_all(&dir);
}
