//! Installs the message hook of `taskbar-band-hook` on Explorer's taskbar thread.

use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, WPARAM},
        System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            LoadLibraryExW,
        },
        UI::WindowsAndMessaging::{
            GetWindowThreadProcessId, HHOOK, HOOKPROC, PostMessageW, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_CALLWNDPROC, WM_NULL,
        },
    },
    core::{HSTRING, s},
};

/// Added by the hook to every message it repeats.
pub const OBSERVED_OFFSET: u32 = 0x100;
pub const LIBRARY: &str = "taskbar_band_hook.dll";

#[derive(Default)]
pub struct ExplorerHook {
    library: Option<HMODULE>,
    installed: Option<(HHOOK, u32, HWND)>,
}

impl ExplorerHook {
    /// Follows Explorer, whose taskbar thread changes when it restarts.
    pub fn follow(&mut self, band: Option<HWND>) {
        let thread = band.map_or(0, |band| {
            // SAFETY: read-only query of a window handle.
            unsafe { GetWindowThreadProcessId(band, None) }
        });
        if self.installed.map_or(0, |(_, installed, _)| installed) == thread {
            return;
        }
        self.remove();
        let Some(band) = band.filter(|_| thread != 0) else {
            return;
        };
        let Some(library) = self.library() else {
            return;
        };
        // SAFETY: the exported procedure has the hook signature, and the library
        // stays loaded while the hook exists.
        unsafe {
            let Some(procedure) = GetProcAddress(library, s!("superdesktop_band_hook")) else {
                return;
            };
            let procedure: HOOKPROC = Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(i32, WPARAM, LPARAM) -> _,
            >(procedure));
            self.installed = SetWindowsHookExW(
                WH_CALLWNDPROC,
                procedure,
                Some(library.into()),
                thread,
            )
            .ok()
            .map(|hook| (hook, thread, band));
        }
    }

    fn library(&mut self) -> Option<HMODULE> {
        if self.library.is_none() {
            let path = std::env::current_exe().ok()?.parent()?.join(LIBRARY);
            // SAFETY: absolute path next to this executable.
            self.library = unsafe {
                LoadLibraryExW(
                    &HSTRING::from(path.as_os_str()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .ok();
        }
        self.library
    }

    fn remove(&mut self) {
        if let Some((hook, _, band)) = self.installed.take() {
            // SAFETY: this value owns the hook. The empty message lets the
            // thread release the library.
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
                let _ = PostMessageW(Some(band), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for ExplorerHook {
    fn drop(&mut self) {
        self.remove();
        if let Some(library) = self.library.take() {
            // SAFETY: balances LoadLibraryExW after the hook was removed.
            let _ = unsafe { FreeLibrary(library) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows::{
        Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, GetMessageW, MSG, WINDOW_EX_STYLE, WM_QUIT,
            WS_POPUP,
        },
        core::w,
    };

    /// A window on its own thread, like the taskbar of one Explorer process.
    fn band_thread() -> (HWND, std::thread::JoinHandle<()>) {
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: the window and its messages belong to this thread.
            unsafe {
                let window = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                sender.send(window.0 as isize).unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    DispatchMessageW(&message);
                }
            }
        });
        (HWND(receiver.recv().unwrap() as *mut _), thread)
    }

    #[test]
    fn hook_moves_to_the_taskbar_thread_of_a_restarted_explorer() {
        // Tests run in `target/<profile>/deps`; the library is one level higher.
        let library = std::env::current_exe()
            .unwrap()
            .parent()
            .and_then(|path| path.parent())
            .unwrap()
            .join(LIBRARY);
        if !library.is_file() {
            eprintln!("skipped: {} is not built", library.display());
            return;
        }
        let mut hook = ExplorerHook {
            // SAFETY: the library of this workspace; released by the hook.
            library: Some(unsafe {
                LoadLibraryExW(
                    &HSTRING::from(library.as_os_str()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
                .unwrap()
            }),
            installed: None,
        };
        let installed = |hook: &ExplorerHook| hook.installed.map(|(_, _, band)| band);
        let (first, first_thread) = band_thread();
        let (second, second_thread) = band_thread();
        hook.follow(Some(first));
        let original = hook.installed;
        assert_eq!(installed(&hook), Some(first));
        hook.follow(Some(first));
        assert_eq!(hook.installed, original);
        hook.follow(None);
        assert_eq!(hook.installed, None);
        hook.follow(Some(second));
        assert_eq!(installed(&hook), Some(second));
        drop(hook);
        for (window, thread) in [(first, first_thread), (second, second_thread)] {
            // SAFETY: ends the message loop of a test window.
            unsafe { PostMessageW(Some(window), WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
            thread.join().unwrap();
        }
    }
}
