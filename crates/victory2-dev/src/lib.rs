//! The device, and nothing else yet.
//!
//! Stage S1 of `docs/victory2/design.md` starts here rather than with heaps, because two
//! attempts at a bench crate in this repository ran out of budget on the shapes of
//! `windows` 0.62 rather than on their subject. So: one function that makes a device, one
//! test that it can be made, and nothing to get wrong. Heaps, queues and fences come after
//! this compiles.
//!
//! The shapes are taken from code in this repository that already compiles
//! (`crates/victory-gpu/src/host.rs`): `D3D12CreateDevice(None, level, &mut device)`
//! returns a `Result<()>`, the device comes back through the out parameter, and the
//! feature level constant lives in `Win32::Graphics::Direct3D`, not in `Direct3D12`.
//! Edition 2024 makes the never-type fallback an error, so the call is bound before `?`.

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};

/// A device on the first adapter at feature level 12.0.
pub fn device() -> windows::core::Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a
    // live local, and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(windows::core::Error::empty)
}

/// How many nodes the device reports: a cheap fact, and a check that it answers at all.
pub fn nodes(device: &ID3D12Device) -> u32 {
    // SAFETY: a live device.
    unsafe { device.GetNodeCount() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_device_can_be_made_and_answers() {
        let device = match super::device() {
            Ok(device) => device,
            Err(error) => panic!("no device: {error}"),
        };
        assert!(super::nodes(&device) >= 1, "a device has at least one node");
    }
}