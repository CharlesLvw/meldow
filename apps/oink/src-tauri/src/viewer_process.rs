//! The process that shows what comes from another computer on a Mac, beside the
//! interface: one extended display, or the single windows of one connection.
//! The Dock and Command+Tab know processes and not windows, so only this gives
//! that screen or application an icon of its own. The backend starts it from a
//! copy of this program, see `oink_agent::backend::viewer_app`.
use std::sync::Arc;

use oink_agent::api::{AgentApi, ApiEvent, UiPreferences};
use oink_foundation::window_share::{WindowSession, WindowState};
use tauri::{AppHandle, Manager};

/// The `WindowSession::viewer_key` to show. The interface is started without one.
pub(crate) fn shown() -> Option<String> {
    std::env::args().find_map(|arg| {
        arg.strip_prefix(oink_agent::backend::VIEWER_ARGUMENT)
            .map(str::to_owned)
    })
}

/// An entry that the person kept in the Dock starts the copy without a key.
/// There is nothing to show then, so it opens Meldow.
pub(crate) fn opens_meldow_instead() -> bool {
    if !std::env::current_exe().is_ok_and(|program| oink_agent::backend::viewer_app::is_copy(&program)) {
        return false;
    }
    let id = objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|id| id.to_string())
        .unwrap_or_default();
    // The interface program has the identifier of the app with one more part.
    let app = id.strip_suffix(".ui").unwrap_or(&id);
    let opened = std::process::Command::new("/usr/bin/open").args(["-b", app]).status();
    if !opened.is_ok_and(|status| status.success()) {
        tracing::error!("could not open Meldow from an entry in the Dock");
    }
    true
}

/// Everything else that `app::run` sets up belongs to the interface.
pub(crate) fn setup(app: &AppHandle, key: String) -> tauri::Result<()> {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        // At the next login macOS starts again what was open, but without the
        // key. That would open Meldow's window.
        objc2_app_kit::NSApplication::sharedApplication(mtm).disableRelaunchOnLogin();
    }
    crate::native_menu::install(app, oink_agent::config::UiLanguage::Auto)?;
    app.on_menu_event(|app, event| {
        crate::native_menu::window_command(app, event.id().as_ref());
        match event.id().as_ref() {
            "shell-main" => open_meldow(app),
            "shell-end-viewer" => app.exit(0),
            _ => {}
        }
    });
    crate::app_icon::initialize(app);
    let remote = app.state::<crate::app::Backend>().remote.clone();
    let remote = remote.expect("run() connects before the event loop");
    let (events, shown) = (app.clone(), key.clone());
    remote.subscribe(Arc::new(move |event: &ApiEvent| match event {
        ApiEvent::WindowShare { session } if session.viewer_key() == shown => {
            crate::viewer::update(&events, session);
            if over(session) {
                leave(&events);
            }
        }
        ApiEvent::WindowShare { session } if crate::viewer::replaced_by(&events, session) => events.exit(0),
        ApiEvent::UiPreferences(preferences) => apply(&events, preferences),
        ApiEvent::ExitForUpdate => events.exit(0),
        _ => {}
    }));
    let app = app.clone();
    std::thread::spawn(move || {
        let ended = app.clone();
        crate::service::follow(
            &remote,
            |_| {
                // The icon and the menu are right before the window appears.
                if let Ok(preferences) = remote.ui_preferences() {
                    apply(&app, &preferences);
                }
                let sessions = remote.window_share_sessions().unwrap_or_default();
                let open = open_sessions(&sessions, &key);
                if open.is_empty() {
                    tracing::info!("what this process shows is over already");
                    app.exit(0);
                }
                for session in open {
                    crate::viewer::update(&app, session);
                }
            },
            |end| {
                tracing::info!(?end, "backend subscription ended; exiting");
                ended.exit(0);
            },
        );
    });
    Ok(())
}

fn over(session: &WindowSession) -> bool {
    matches!(session.state, WindowState::Closed | WindowState::Failed)
}

fn open_sessions<'a>(sessions: &'a [WindowSession], key: &str) -> Vec<&'a WindowSession> {
    let open = |session: &&WindowSession| session.viewer_key() == key && !over(session);
    sessions.iter().filter(open).collect()
}

/// Ends the process when nothing goes on here. A window stays and says that its
/// session has ended. When there is none in sight, because it was not ready yet
/// or was put away, the icon goes at once.
pub(crate) fn leave(app: &AppHandle) {
    crate::app::on_main(app, |app| {
        let hidden = objc2::MainThreadMarker::new()
            .is_some_and(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).isHidden());
        let mut windows = app.webview_windows().into_values();
        let in_sight = !hidden && windows.any(|window| window.is_visible().unwrap_or(false));
        if !in_sight && !crate::viewer::busy(app) {
            app.exit(0);
        }
    });
}

fn apply(app: &AppHandle, preferences: &UiPreferences) {
    crate::app_icon::preferences(app, preferences);
    crate::native_menu::shell_set_language(app.clone(), preferences.ui_language);
}

fn open_meldow(app: &AppHandle) {
    let Some(remote) = app.state::<crate::app::Backend>().remote.clone() else {
        return;
    };
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = remote.show_window() {
            tracing::warn!(%error, "could not open Meldow");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_finished_sessions_leave_nothing_to_show() {
        let group = format!("af{}", "1".repeat(22));
        let window = |slot| crate::viewer::tests::application(format!("{group}000001a{slot}"));
        let mut sessions = [window(0), window(1)];
        assert_eq!(open_sessions(&sessions, &group).len(), 2);
        assert!(open_sessions(&sessions, &"b".repeat(32)).is_empty());
        sessions[0].state = WindowState::Closed;
        assert_eq!(open_sessions(&sessions, &group), [&sessions[1]]);
        sessions[1].state = WindowState::Failed;
        assert!(open_sessions(&sessions, &group).is_empty());
    }
}
