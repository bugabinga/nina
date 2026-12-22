//! Exercise the real startup hook in children, never in the test runner process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant, SystemTime};

const SENTINEL: &str = "synthetic-private-nina-panic-payload";
const CODE: &str = "nina::fatal::panic";
const CASE: &str = "NINA_TEST_FATAL_PRIVACY_CASE";
const LOG: &str = "explicit.log";

#[test]
#[ignore = "subprocess fixture for startup_fatal_reporting_is_private"]
fn fatal_child() {
    let Ok(mode) = std::env::var(CASE) else {
        return;
    };
    let result = super::entrypoint(|| {
        let env = std::env::vars().collect();
        let config = nina_core::config::resolve_launch_config(
            &nina_core::config::CliConfigOverrides::default(),
            &env,
            nina_core::config::default_user_config_path(&env).as_deref(),
        )?;
        let _guard = super::init_logging(&config)?;
        if mode == "logged" {
            tracing::error!("synthetic logging control");
            // Keep the configured sink live across the panic. Confirm it worked before
            // relying on its contents, since a fatal exit need not flush pending records.
            let deadline = Instant::now() + Duration::from_secs(3);
            while !fs::read_to_string(LOG)
                .is_ok_and(|log| log.contains("synthetic logging control"))
            {
                assert!(
                    Instant::now() < deadline,
                    "logging control did not reach the file"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if mode == "contained" {
            struct DefectiveReader;
            impl std::io::Read for DefectiveReader {
                fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                    panic!("{SENTINEL}");
                }
            }
            let rpc = nina::rpc::RpcClient::start(DefectiveReader, std::io::sink());
            assert!(matches!(
                rpc.recv_event_timeout(Duration::from_secs(3)),
                Some(nina::rpc::RpcEvent::ReaderFailed(
                    nina_core::protocol::WorkerFailure::Stopped
                ))
            ));
        } else if mode != "clean" {
            panic!("{SENTINEL}");
        }
        Ok(ExitCode::SUCCESS)
    });
    assert_eq!(result, ExitCode::SUCCESS);
}

fn launch(root: &Path, mode: &str, stderr: Stdio) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "fatal_privacy::fatal_child",
            "--nocapture",
        ])
        .current_dir(root)
        .env_clear()
        .env(CASE, mode)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("LOCALAPPDATA", root.join("local"))
        .env("APPDATA", root.join("app"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("RUST_BACKTRACE", "full")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr);
    if mode == "logged" {
        command.env("NINA_LOG_FILE", root.join(LOG));
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("fatal subprocess failed to terminate");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn private(bytes: &[u8]) -> bool {
    !String::from_utf8_lossy(bytes).contains(SENTINEL)
}

#[test]
fn startup_fatal_reporting_is_private() {
    let scope = TempRoot(std::env::temp_dir().join(format!(
        "nina-fatal-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
    )));
    fs::create_dir(&scope.0).unwrap();
    for mode in ["default", "logged"] {
        let root = scope.0.join(mode);
        fs::create_dir(&root).unwrap();
        let failed = launch(&root, mode, Stdio::piped());
        assert_eq!(failed.status.code(), Some(1));
        assert!(private(&failed.stderr) && private(&failed.stdout));
        let diagnostic = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(diagnostic.lines().count(), 1);
        assert!(diagnostic.starts_with(CODE));
        let next = launch(&root, "clean", Stdio::piped());
        assert!(next.status.success());
        assert!(next.stderr.is_empty() && private(&next.stdout));
        if mode == "default" {
            let contained = launch(&root, "contained", Stdio::piped());
            assert!(contained.status.success());
            assert!(contained.stderr.is_empty() && private(&contained.stdout));
        }
        if mode == "logged" {
            let log = fs::read_to_string(root.join(LOG)).unwrap();
            assert!(log.contains("synthetic logging control"));
            assert!(private(log.as_bytes()));
            fs::remove_file(root.join(LOG)).unwrap();
        }
        assert!(fs::read_dir(root).unwrap().next().is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn startup_fatal_reporting_survives_write_failure() {
    let scope = TempRoot(std::env::temp_dir().join(format!(
        "nina-fatal-unwritable-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
    )));
    fs::create_dir(&scope.0).unwrap();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let failed = launch(&scope.0, "default", Stdio::from(full));
    assert_eq!(failed.status.code(), Some(1));
    assert!(private(&failed.stdout));
    assert!(fs::read_dir(&scope.0).unwrap().next().is_none());
}
