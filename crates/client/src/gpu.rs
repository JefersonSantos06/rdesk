//! What the graphics card does to a window, in the log.

use egui_wgpu::wgpu;

/// Logs it when `window`'s GPU device is lost (a driver reset, the card gone, an error
/// wgpu takes as fatal for the device). Without this the window only logged "Dropped
/// frame with error: Validation" over and over, and nothing said why.
pub fn log_device_loss(device: &wgpu::Device, window: &'static str) {
    device.set_device_lost_callback(move |reason, message| match reason {
        wgpu::DeviceLostReason::Destroyed => tracing::debug!("{window} window: GPU device closed"),
        _ => tracing::error!("{window} window: GPU device lost ({reason:?}): {message}"),
    });
}
