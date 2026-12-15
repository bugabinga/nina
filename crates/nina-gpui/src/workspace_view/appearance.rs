use gpui::{Context, Window};
use nina::session::LiveSession;
use nina_core::state::SystemBackground;

use super::NinaWorkspaceView;

#[cfg(not(target_os = "linux"))]
pub(super) type Observer = gpui::Subscription;
#[cfg(target_os = "linux")]
pub(super) type Observer = gpui::Task<()>;

#[cfg(not(target_os = "linux"))]
pub(super) fn observe(
    session: &mut LiveSession,
    window: &mut Window,
    cx: &Context<'_, NinaWorkspaceView>,
) -> Observer {
    fn update(session: &mut LiveSession, window: &Window) {
        use gpui::WindowAppearance::{Dark, Light, VibrantDark, VibrantLight};

        let appearance = window.appearance();
        tracing::debug!(?appearance, "observed GPUI window appearance");
        session.set_system_background(Some(match appearance {
            Dark | VibrantDark => SystemBackground::Dark,
            Light | VibrantLight => SystemBackground::Light,
        }));
    }

    update(session, window);
    cx.observe_window_appearance(window, |view, window, _| update(&mut view.session, window))
}

// GPUI's Linux backend collapses PreferLight, NoPreference and missing data into Light and
// does not expose contrast. Read the same portal's raw settings instead of treating Light
// as consent to change Nvim, including on headless desktops with no portal.
#[cfg(target_os = "linux")]
pub(super) fn observe(
    _: &mut LiveSession,
    _: &mut Window,
    cx: &Context<'_, NinaWorkspaceView>,
) -> Observer {
    use ashpd::desktop::settings::{
        APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, CONTRAST_KEY, ColorScheme, Contrast, Settings,
    };
    use futures_lite::StreamExt as _;

    cx.spawn(async move |view, cx| {
        let observe = async {
            let settings = Settings::new().await?;
            // Subscribe before taking the initial snapshot so a startup change cannot be lost.
            let mut changes = std::pin::pin!(settings.receive_setting_changed().await?);
            loop {
                let scheme = settings.color_scheme().await.ok();
                let contrast = settings.contrast().await.ok();
                tracing::debug!(?scheme, ?contrast, "observed desktop portal appearance");
                let background = match (scheme, contrast) {
                    (_, Some(Contrast::High)) => None,
                    (Some(ColorScheme::PreferLight), _) => Some(SystemBackground::Light),
                    (Some(ColorScheme::PreferDark), _) => Some(SystemBackground::Dark),
                    _ => None,
                };
                if view
                    .update(cx, |view, _| view.session.set_system_background(background))
                    .is_err()
                {
                    return Ok(());
                }
                loop {
                    match changes.next().await {
                        Some(change)
                            if change.namespace() == APPEARANCE_NAMESPACE
                                && matches!(change.key(), COLOR_SCHEME_KEY | CONTRAST_KEY) =>
                        {
                            break;
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            }
        };
        let result: Result<(), ashpd::Error> = observe.await;
        tracing::debug!(
            subscription_failed = result.is_err(),
            "desktop portal appearance observation ended"
        );
        let _ = view.update(cx, |view, _| view.session.set_system_background(None));
    })
}
