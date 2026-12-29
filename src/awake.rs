/// stops the computer from going to sleep by itself during a conversion, which can take longer than the
/// computer waits before it sleeps. the screen can still turn off.
///
/// on Linux nothing happens here.
///
/// Windows ties this to a thread, so drop it on the same thread that made it.
pub struct Awake {
    #[cfg(target_os = "macos")]
    helper: Option<std::process::Child>,
}

#[cfg(target_os = "macos")]
impl Awake {
    pub fn new() -> Self {
        // a part of macOS. it also stops when this app does, even if the app crashes
        let helper = std::process::Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .spawn();

        Self { helper: helper.ok() }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(helper) = &mut self.helper {
            let _ = helper.kill();
            let _ = helper.wait();
        }
    }
}

#[cfg(windows)]
mod power {
    pub use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
}

#[cfg(windows)]
impl Awake {
    pub fn new() -> Self {
        // SAFETY: this only passes flags
        unsafe { power::SetThreadExecutionState(power::ES_CONTINUOUS | power::ES_SYSTEM_REQUIRED) };

        Self {}
    }
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: this only passes flags
        unsafe { power::SetThreadExecutionState(power::ES_CONTINUOUS) };
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
impl Awake {
    pub fn new() -> Self {
        Self {}
    }
}
