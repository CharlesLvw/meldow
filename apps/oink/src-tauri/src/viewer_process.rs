//! The process that shows one extended display on a Mac, beside the interface.
//! The Dock and Command+Tab know processes and not windows, so only this gives
//! the screen of the other computer an icon of its own. The backend starts it
//! from a copy of this program, see `oink_agent::backend::viewer_app`.
use std::sync::Arc;

use oink_agent::api::{AgentApi, ApiEvent, UiPreferences};
use oink_foundation::window_share::{WindowSession, WindowState};
use tauri::{AppHandle, Manager};

/// The session to show. The interface is started without one.
pub(crate) fn session() -> Option<String> {
    std::env::args().find_map(|arg| {
        arg.strip_prefix(oink_agent::backend::VIEWER_ARGUMENT)
            .map(str::to_owned)
    })
}

/// An entry that the person kept in the Dock starts the copy without a session.
/// There is no screen to show then, so it opens Meldow.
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
pub(crate) fn setup(app: &AppHandle, id: String) -> tauri::Result<()> {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        // At the next login macOS starts again what was open, but without the
        // session. That would open Meldow's window.
        objc2_app_kit::NSApplication::sharedApplication(mtm).disableRelaunchOnLogin();
    }
    crate::native_menu::install(app, oink_agent::config::UiLanguage::Auto)?;
    app.on_menu_event(|app, event| {
        crate::native_menu::window_command(app, event.id().as_ref());
        match event.id().as_ref() {
            "shell-main" => open_meldow(app),
            "shell-stop-display" => app.exit(0),
            _ => {}
        }
    });
    crate::app_icon::initialize(app);
    let remote = app.state::<crate::app::Backend>().remote.clone();
    let remote = remote.expect("run() connects before the event loop");
    let (events, shown) = (app.clone(), id.clone());
    remote.subscribe(Arc::new(move |event: &ApiEvent| match event {
        ApiEvent::WindowShare { session } if session.id == shown => {
            crate::viewer::update(&events, session);
            if over(session) {
                end_without_window(&events);
            }
        }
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
                if let Some(session) = open_session(&sessions, &id) {
                    crate::viewer::update(&app, session);
                } else {
                    tracing::info!("the extended display is over already");
                    app.exit(0);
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

fn open_session<'a>(sessions: &'a [WindowSession], id: &str) -> Option<&'a WindowSession> {
    sessions.iter().find(|session| session.id == id && !over(session))
}

/// A window stays and says that its display has ended. When there is none in
/// sight, because it was not ready yet or was put away, its icon goes at once.
fn end_without_window(app: &AppHandle) {
    crate::app::on_main(app, |app| {
        let hidden = objc2::MainThreadMarker::new()
            .is_some_and(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).isHidden());
        let mut windows = app.webview_windows().into_values();
        if hidden || !windows.any(|window| window.is_visible().unwrap_or(false)) {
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
    fn a_missing_or_finished_session_leaves_nothing_to_show() {
        let id = "a".repeat(32);
        let mut sessions = [crate::viewer::tests::application(id.clone())];
        assert!(open_session(&sessions, &id).is_some());
        assert!(open_session(&sessions, &"b".repeat(32)).is_none());
        for state in [WindowState::Closed, WindowState::Failed] {
            sessions[0].state = state;
            assert!(open_session(&sessions, &id).is_none());
        }
        assert!(open_session(&[], &id).is_none());
    }
}
