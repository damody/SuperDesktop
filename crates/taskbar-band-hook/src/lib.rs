//! Message hook for the Explorer thread that owns the hidden taskbar.
//!
//! An `ITaskbarList` object keeps the task band window it found when it was
//! created. Applications that were already running therefore continue to send
//! progress and overlay icons to Explorer. This hook repeats those few messages
//! to the task band of SuperDesktop. It never changes or delays the original
//! beyond the bounded send, keeps no state and starts no thread.
//!
//! Code in this library runs inside Explorer: it must not panic or allocate.
#![cfg(windows)]

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            CWPSTRUCT, CallNextHookEx, FindWindowW, GA_ROOT, GetAncestor, GetPropW, HC_ACTION,
            SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_USER,
        },
    },
    core::{PCWSTR, w},
};

/// Added to a repeated message, so the receiver does not send it back.
const OBSERVED_OFFSET: u32 = 0x100;
const SEND_LIMIT_MS: u32 = 250;

fn is_button_state(message: u32) -> bool {
    // Progress value, progress state, overlay icon and overlay description.
    message == WM_USER + 64
        || message == WM_USER + 65
        || message == WM_USER + 79
        || message == WM_USER + 85
}

unsafe fn repeat(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) {
    // SAFETY: read-only queries and a bounded send of scalar values.
    unsafe {
        let band = GetPropW(GetAncestor(window, GA_ROOT), w!("TaskbandHWND"));
        if band.0 != window.0 {
            return;
        }
        if let Ok(target) = FindWindowW(w!("SuperDesktop.TaskBand"), PCWSTR::null()) {
            SendMessageTimeoutW(
                target,
                message + OBSERVED_OFFSET,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG,
                SEND_LIMIT_MS,
                None,
            );
        }
    }
}

/// `WH_CALLWNDPROC` procedure.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn superdesktop_band_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: for HC_ACTION, Windows passes a CWPSTRUCT that lives during the call.
    unsafe {
        if code == HC_ACTION as i32 && lparam.0 != 0 {
            let call = &*(lparam.0 as *const CWPSTRUCT);
            if is_button_state(call.message) {
                repeat(call.hwnd, call.message, call.wParam, call.lParam);
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}
