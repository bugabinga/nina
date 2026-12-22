use gpui::{Context, Window};
use nina::session::LiveSession;

use super::NinaWorkspaceView;

#[cfg(not(target_os = "linux"))]
pub(super) type Observer = [gpui::Subscription; 2];
#[cfg(target_os = "linux")]
pub(super) type Observer = gpui::Task<()>;

// GPUI's reduced-motion flag is app state that its platforms never set, so Nina reads the
// desktop preference itself. Render forwards `cx.reduce_motion()` to the session.
#[cfg(not(target_os = "linux"))]
pub(super) fn observe(
    session: &mut LiveSession,
    window: &mut Window,
    cx: &mut Context<'_, NinaWorkspaceView>,
) -> Observer {
    fn update(session: &mut LiveSession, window: &Window, cx: &mut gpui::App) {
        use gpui::WindowAppearance::{Dark, Light, VibrantDark, VibrantLight};
        use nina_core::state::SystemBackground;

        let appearance = window.appearance();
        let reduce_motion = reduce_motion();
        tracing::debug!(?appearance, reduce_motion, "observed desktop appearance");
        session.set_system_background(Some(match appearance {
            Dark | VibrantDark => SystemBackground::Dark,
            Light | VibrantLight => SystemBackground::Light,
        }));
        cx.set_reduce_motion(reduce_motion);
    }

    update(session, window, cx);
    // Neither platform reports motion changes through GPUI. Changing the preference means
    // visiting the system settings, so returning to Nina reads it again.
    [
        cx.observe_window_appearance(window, |view, window, cx| {
            update(&mut view.session, window, cx);
        }),
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                update(&mut view.session, window, cx);
            }
        }),
    ]
}

#[cfg(target_os = "macos")]
fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(target_os = "windows")]
fn reduce_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };

    let mut animate = windows::core::BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL through the supplied pointer.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut animate).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && !animate.as_bool()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn reduce_motion() -> bool {
    false
}

// GPUI's Linux backend collapses PreferLight, NoPreference and missing data into Light and
// does not expose contrast. Read the same portal's raw settings instead of treating Light
// as consent to change Nvim, including on headless desktops with no portal.
#[cfg(target_os = "linux")]
pub(super) fn observe(
    _: &mut LiveSession,
    _: &mut Window,
    cx: &mut Context<'_, NinaWorkspaceView>,
) -> Observer {
    cx.spawn(async move |view, cx| {
        let result = async {
            let settings = ashpd::desktop::settings::Settings::new().await?;
            portal::follow(&settings, |desktop| {
                view.update(cx, |view, cx| apply(view, desktop, cx)).is_ok()
            })
            .await
        }
        .await;
        tracing::debug!(
            subscription_failed = result.is_err(),
            "desktop portal appearance observation ended"
        );
        let _ = view.update(cx, |view, cx| apply(view, portal::Desktop::UNKNOWN, cx));
    })
}

/// Hands observed preferences to the session; render forwards `cx.reduce_motion()`.
#[cfg(target_os = "linux")]
pub(super) fn apply(view: &mut NinaWorkspaceView, desktop: portal::Desktop, cx: &mut gpui::App) {
    view.session.set_system_background(desktop.background);
    cx.set_reduce_motion(desktop.reduce_motion);
}

#[cfg(target_os = "linux")]
pub(super) mod portal {
    use ashpd::desktop::settings::{
        APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, CONTRAST_KEY, ColorScheme, Contrast,
        REDUCED_MOTION_KEY, ReducedMotion, Settings,
    };
    use futures_lite::StreamExt as _;
    use nina_core::state::SystemBackground;

    /// GNOME's switch, exposed by its portal backends before `reduced-motion` existed.
    const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
    const ENABLE_ANIMATIONS_KEY: &str = "enable-animations";

    /// Desktop preferences Nina follows, with missing settings resolved to their defaults.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::workspace_view) struct Desktop {
        pub(in crate::workspace_view) background: Option<SystemBackground>,
        pub(in crate::workspace_view) reduce_motion: bool,
    }

    impl Desktop {
        /// No portal answer: leave Nvim's background alone and keep motion.
        pub(super) const UNKNOWN: Self = Self {
            background: None,
            reduce_motion: false,
        };
    }

    /// Publishes the portal's current preferences, then again after each relevant change,
    /// until `publish` returns `false` or the portal's signal stream ends.
    pub(super) async fn follow(
        settings: &Settings,
        mut publish: impl FnMut(Desktop) -> bool,
    ) -> ashpd::Result<()> {
        // Subscribe before taking the initial snapshot so a startup change cannot be lost.
        let mut changes = std::pin::pin!(settings.receive_setting_changed().await?);
        loop {
            if !publish(read(settings).await) {
                return Ok(());
            }
            loop {
                let Some(change) = changes.next().await else {
                    return Ok(());
                };
                if matches!(
                    (change.namespace(), change.key()),
                    (
                        APPEARANCE_NAMESPACE,
                        COLOR_SCHEME_KEY | CONTRAST_KEY | REDUCED_MOTION_KEY
                    ) | (GNOME_INTERFACE, ENABLE_ANIMATIONS_KEY)
                ) {
                    break;
                }
            }
        }
    }

    async fn read(settings: &Settings) -> Desktop {
        let scheme = settings.color_scheme().await.ok();
        let contrast = settings.contrast().await.ok();
        let reduced = settings.reduced_motion().await.ok();
        let animations = settings
            .read::<bool>(GNOME_INTERFACE, ENABLE_ANIMATIONS_KEY)
            .await
            .ok();
        tracing::debug!(
            ?scheme,
            ?contrast,
            ?reduced,
            ?animations,
            "observed desktop portal appearance"
        );
        Desktop {
            background: match (scheme, contrast) {
                (_, Some(Contrast::High)) => None,
                (Some(ColorScheme::PreferLight), _) => Some(SystemBackground::Light),
                (Some(ColorScheme::PreferDark), _) => Some(SystemBackground::Dark),
                _ => None,
            },
            // Either switch asks for less motion; a backend may expose only one of them.
            reduce_motion: reduced == Some(ReducedMotion::ReducedMotion)
                || animations == Some(false),
        }
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use ashpd::desktop::settings::Settings;
    use ashpd::zbus::{
        self, Connection,
        object_server::SignalEmitter,
        zvariant::{OwnedValue, Value},
    };
    use futures_lite::future::block_on;
    use nina_core::state::SystemBackground;

    use super::portal::{Desktop, follow};

    type Values = Arc<Mutex<HashMap<(String, String), OwnedValue>>>;

    /// Stand-in for `org.freedesktop.portal.Settings`, which answers only keys it holds.
    struct Portal(Values);

    #[zbus::interface(name = "org.freedesktop.portal.Settings", crate = "ashpd::zbus")]
    impl Portal {
        fn read(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
            let values = self.0.lock().unwrap();
            let value = values.get(&(namespace.to_owned(), key.to_owned()));
            value
                .map(|value| value.try_clone().unwrap())
                .ok_or_else(|| zbus::fdo::Error::UnknownProperty(format!("{namespace} {key}")))
        }

        #[zbus(property, name = "version")]
        #[expect(
            clippy::unused_self,
            reason = "D-Bus properties are read through the object"
        )]
        fn version(&self) -> u32 {
            2
        }

        #[zbus(signal)]
        async fn setting_changed(
            emitter: &SignalEmitter<'_>,
            namespace: &str,
            key: &str,
            value: Value<'_>,
        ) -> zbus::Result<()>;
    }

    /// A private bus, so the test never reads or changes the user's desktop.
    struct Bus {
        daemon: Child,
        _dir: tempfile::TempDir,
    }

    impl Bus {
        fn start() -> (Self, String) {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("bus.conf");
            std::fs::write(
                &config,
                format!(
                    r#"<busconfig><type>session</type><listen>unix:dir={}</listen>
                    <policy context="default"><allow send_destination="*" eavesdrop="true"/>
                    <allow eavesdrop="true"/><allow own="*"/>
                    </policy></busconfig>"#,
                    dir.path().display()
                ),
            )
            .unwrap();
            let mut daemon = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("dbus-daemon is required for portal tests");
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            (Self { daemon, _dir: dir }, address.trim().to_owned())
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    async fn connect(address: &str) -> Connection {
        zbus::connection::Builder::address(address)
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    #[test]
    fn portal_motion_preference_follows_either_desktop_switch_live() {
        const APPEARANCE: &str = "org.freedesktop.appearance";
        const GNOME: &str = "org.gnome.desktop.interface";
        let (_bus, address) = Bus::start();
        let values = Values::default();
        let set = |namespace: &str, key: &str, value: Value<'_>| {
            values.lock().unwrap().insert(
                (namespace.to_owned(), key.to_owned()),
                value.try_to_owned().unwrap(),
            );
        };
        // Dark scheme; neither motion key exists yet, like a portal predating both.
        set(APPEARANCE, "color-scheme", Value::U32(1));
        let server = block_on(async {
            let server = connect(&address).await;
            server
                .object_server()
                .at("/org/freedesktop/portal/desktop", Portal(values.clone()))
                .await
                .unwrap();
            server
                .request_name("org.freedesktop.portal.Desktop")
                .await
                .unwrap();
            server
        });

        let (sender, observed) = mpsc::channel();
        let (finish, finished) = mpsc::channel();
        std::thread::spawn({
            let address = address.clone();
            move || {
                let result = block_on(async {
                    let settings = Settings::with_connection(connect(&address).await)
                        .await
                        .unwrap();
                    follow(&settings, |desktop| sender.send(desktop).is_ok()).await
                });
                finish.send(result).unwrap();
            }
        });
        let next = || observed.recv_timeout(Duration::from_secs(10)).unwrap();
        let emit = |namespace: &str, key: &str, value: Value<'_>| {
            set(namespace, key, value.try_clone().unwrap());
            block_on(async {
                let emitter =
                    SignalEmitter::new(&server, "/org/freedesktop/portal/desktop").unwrap();
                Portal::setting_changed(&emitter, namespace, key, value)
                    .await
                    .unwrap();
            });
        };
        let dark = |reduce_motion| Desktop {
            background: Some(SystemBackground::Dark),
            reduce_motion,
        };

        assert_eq!(next(), dark(false), "missing keys must not reduce motion");
        emit(APPEARANCE, "reduced-motion", Value::U32(1));
        assert_eq!(next(), dark(true));
        emit(APPEARANCE, "reduced-motion", Value::U32(0));
        assert_eq!(next(), dark(false));
        // An unrelated key republishes nothing, so the next value comes from GNOME's switch.
        emit(GNOME, "font-name", Value::from("Sans 11"));
        emit(GNOME, "enable-animations", Value::Bool(false));
        assert_eq!(
            next(),
            dark(true),
            "GNOME's animation switch also reduces motion"
        );
        emit(GNOME, "enable-animations", Value::Bool(true));
        assert_eq!(next(), dark(false));

        drop(observed);
        emit(GNOME, "enable-animations", Value::Bool(false));
        let result = finished.recv_timeout(Duration::from_secs(10));
        assert!(
            matches!(result, Ok(Ok(()))),
            "observation must end once nobody listens"
        );
    }
}
