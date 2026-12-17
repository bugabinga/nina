//! Disposable Nvim environment shared by the clean-profile and GPUI tests.

use std::path::{Path, PathBuf};

use nina::session::SpawnEnv;

pub(crate) fn resolve_real_nvim_path() -> PathBuf {
    // Mise shims need the developer's HOME and XDG_DATA_HOME to locate their tools.
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| {
            dir.join("nvim")
                .with_extension(std::env::consts::EXE_EXTENSION)
        })
        .find(|path| {
            path.is_file()
                && !path
                    .canonicalize()
                    .is_ok_and(|p| p.file_name().is_some_and(|name| name == "mise"))
        })
        .unwrap_or_else(|| PathBuf::from("/usr/bin/nvim"))
}

pub(crate) fn isolated_spawn_env(root: &Path, path_override: Option<&str>) -> SpawnEnv {
    let path = path_override.map_or_else(
        || {
            let mut dir = resolve_real_nvim_path();
            dir.pop();
            dir.display().to_string()
        },
        str::to_owned,
    );
    // HOME alone doesn't redirect Nvim's swap directory when XDG_STATE_HOME is set.
    let mut env = SpawnEnv {
        clear_inherited: true,
        vars: [
            ("HOME".into(), root.display().to_string()),
            (
                "XDG_CONFIG_HOME".into(),
                root.join("config").display().to_string(),
            ),
            (
                "XDG_DATA_HOME".into(),
                root.join("data").display().to_string(),
            ),
            (
                "XDG_STATE_HOME".into(),
                root.join("state").display().to_string(),
            ),
            (
                "XDG_CACHE_HOME".into(),
                root.join("cache").display().to_string(),
            ),
            ("LC_ALL".into(), "C.UTF-8".into()),
            ("PATH".into(), path),
        ]
        .into(),
        remove: vec![],
    };
    if cfg!(windows) {
        for name in ["SystemRoot", "ComSpec"] {
            if let Ok(value) = std::env::var(name) {
                env.vars.insert(name.into(), value);
            }
        }
        for name in ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"] {
            env.vars.insert(name.into(), root.display().to_string());
        }
    }
    env
}
