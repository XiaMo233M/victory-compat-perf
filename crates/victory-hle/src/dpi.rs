//! The process's DPI awareness, declared before any window exists.
//!
//! Windows virtualises window metrics to 96 dpi for a process that does not say
//! otherwise. On a 4K screen at 150% the work area then reads 2560x1392, so a
//! console title that sizes its window to its 3840x2160 render target is shrunk
//! to fit (`victory_hle::modules::lifecycle::fit`) and the swap chain stretches
//! into it; the host scales that back up to the physical screen. Two
//! resamplings: the picture is soft and the resolution is not the one the title
//! asked for.
//!
//! Declared per monitor v2, the metrics are physical, the fitted window is the
//! render target's size, and the screen shows it one to one.

/// Ask for physical pixels, once, before the first window is created.
///
/// Safe to call more than once and harmless on a host that already made the
/// choice: the second call fails and is ignored.
pub fn physical_pixels() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        // SAFETY: no window exists yet on this thread's process; the call only
        // sets process state, and its `BOOL` result is advisory.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }
}

#[cfg(test)]
mod tests {
    /// A second call must not panic, and the first must leave the process
    /// usable: this is the whole contract the entry point relies on.
    #[test]
    fn declaring_it_twice_is_harmless() {
        super::physical_pixels();
        super::physical_pixels();
    }
}
