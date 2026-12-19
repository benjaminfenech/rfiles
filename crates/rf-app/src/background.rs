//! Running in the background (tray icon after the last window closes) and notifications for
//! long operations — Files' "leave app running in the background" and its toasts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::*;

use crate::status_center::{OpPhase, Ops};
use crate::t;

/// Set while "Quit" from the tray closes the windows (so closing them really exits).
static QUITTING: AtomicBool = AtomicBool::new(false);
static TRAY_ON: AtomicBool = AtomicBool::new(false);

/// Operations shorter than this never notify.
const NOTIFY_AFTER: Duration = Duration::from_secs(10);

pub fn quitting() -> bool {
    QUITTING.load(Ordering::Relaxed)
}

fn labels() -> rf_linux::tray::Labels {
    rf_linux::tray::Labels {
        tooltip: "rfiles".into(),
        open: t!("Open rfiles").into(),
        new_window: t!("New window").into(),
        settings: t!("Settings").into(),
        quit: t!("Exit").into(),
    }
}

/// Bu süreç DirectLook: rfiles'ın bildirim alanı simgesi gösterilmez (DirectLook'un kendisi var).
pub static DIRECTLOOK_PROCESS: AtomicBool = AtomicBool::new(false);

/// Settings changed: the tray icon is there exactly while background mode is on.
pub fn sync_tray(on: bool) {
    if DIRECTLOOK_PROCESS.load(Ordering::Relaxed) {
        return;
    }
    if TRAY_ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    if on {
        rf_linux::tray::show(labels());
    } else {
        rf_linux::tray::hide();
    }
    // One icon in the notification area: while ours is there, DirectLook leaves its own out
    // (it reads this setting when told to reload; see look::app::tray_wanted).
    crate::look::ipc::send(crate::look::ipc::Msg::Reload, false);
}

/// Routes tray clicks to the app (call once at startup).
pub fn init(cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<rf_linux::tray::TrayEvent>();
    rf_linux::tray::set_handler(move |e| {
        let _ = tx.unbounded_send(e);
    });
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(e) = rx.next().await {
            cx.update(|cx| on_tray(e, cx));
        }
    })
    .detach();
}

fn on_tray(e: rf_linux::tray::TrayEvent, cx: &mut App) {
    use rf_linux::tray::TrayEvent;
    match e {
        TrayEvent::Open => {
            // bring an open window forward, or open one (restoring the last session)
            let first = cx.windows().into_iter().next().filter(|_| crate::workspace::any_main_window(cx));
            match first {
                Some(w) => {
                    let _ = w.update(cx, |_, window, _| window.activate_window());
                }
                None => crate::open_main_window(None, None, crate::restored_bounds(cx), cx),
            }
        }
        TrayEvent::NewWindow => crate::open_main_window(Some(rf_core::Location::Home), None, None, cx),
        TrayEvent::Settings => crate::open_main_window(Some(rf_core::Location::Settings), None, None, cx),
        TrayEvent::Quit => {
            QUITTING.store(true, Ordering::Relaxed);
            let windows = cx.windows();
            if !crate::workspace::any_main_window(cx) {
                crate::quit_when_idle(cx);
            }
            for w in windows {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            }
        }
    }
}

/// An operation ended: notify when it was long and rfiles is not in front, and give a sound when it was long, if so set.
pub fn op_finished(ops: &Entity<Ops>, id: u64, cx: &mut App) {
    let (notify, sound) = {
        let s = cx.global::<crate::settings::Settings>();
        (s.notify_long_ops, s.sound_long_ops)
    };
    if !notify && !sound {
        return;
    }
    let Some((title, phase, took)) = ops.read(cx).summary(id) else { return };
    if took < NOTIFY_AFTER {
        return;
    }
    let toast = notify && !app_in_front(cx);
    // a chime as the copy ends, in front or not ("like in TeraCopy"): the desktop's own event sounds. Not with the notification,
    // which sounds itself.
    if sound && !toast {
        match phase {
            OpPhase::Done => rf_linux::sound::notify(),
            OpPhase::Failed(_) => rf_linux::sound::error(),
            OpPhase::Cancelled | OpPhase::Running => {}
        }
    }
    if !toast {
        return;
    }
    let (head, body) = match phase {
        OpPhase::Done => (t!("Operation finished"), title),
        OpPhase::Failed(e) => (t!("Operation failed"), format!("{title}\n{e}")),
        OpPhase::Cancelled | OpPhase::Running => return,
    };
    rf_linux::tray::notify(head, &body);
}

/// Whether one of our windows has the focus. Linux has no foreground-window query that works
/// on Wayland: GPUI knows whether its windows are active.
fn app_in_front(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|w| w.update(cx, |_, window, _| window.is_window_active()).unwrap_or(false))
}
