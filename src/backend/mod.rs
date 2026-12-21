#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native;

#[cfg(target_arch = "wasm32")]
pub(crate) mod web;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{PlatformDevice, PlatformNotificationStream};

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{PlatformDevice, PlatformNotificationStream};
