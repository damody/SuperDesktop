//! Linux counterpart of `platform-win::common::native_taskbar`.
//!
//! Desktop environments own their panels, so there is no Explorer taskbar to hide.

pub struct NativeTaskbarLease;

impl NativeTaskbarLease {
    pub fn acquire(_wake: impl Fn() + Send + 'static) -> Result<Self, &'static str> {
        Err("native-taskbar-not-applicable-on-linux")
    }

    pub fn release(&self) {}

    pub fn explorer_generation(&self) -> u32 {
        0
    }
}

pub fn place_compatibility_taskbar(_left: i32, _top: i32, _width: i32, _height: i32) -> bool {
    false
}

pub fn unregister_taskbar_startup() -> Result<(), &'static str> {
    Ok(())
}

pub fn explorer_taskbar_present() -> bool {
    false
}

pub fn allow_foreground_handoff() {}
