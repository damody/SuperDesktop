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
