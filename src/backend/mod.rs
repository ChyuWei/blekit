#[cfg(not(target_arch = "wasm32"))]
mod feed;

#[cfg(not(target_arch = "wasm32"))]
mod known;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native;

#[cfg(target_arch = "wasm32")]
pub(crate) mod web;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use feed::PlatformNotificationStream;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::PlatformDevice;

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{PlatformDevice, PlatformNotificationStream};
