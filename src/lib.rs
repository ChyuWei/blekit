//! Cross-platform BLE GATT client for native applications and Web Bluetooth.
//!
//! Use [`BleDevice::request`] to select a device. Native applications need a
//! Tokio runtime. Browsers require a user gesture to open the device chooser.
//!
//! ```no_run
//! use blekit::{BleDevice, DeviceFilter, uuid16};
//!
//! # async fn example() -> blekit::Result<()> {
//! let filter = DeviceFilter::new().with_service(uuid16(0x180f));
//! let mut device = BleDevice::request(filter).await?;
//! device.connect().await?;
//! for characteristic in device.characteristics().await? {
//!     println!("{characteristic:?}");
//! }
//! device.disconnect().await
//! # }
//! ```

#![warn(missing_debug_implementations)]

mod backend;
mod device;
mod error;
#[cfg(not(target_arch = "wasm32"))]
mod scanner;
mod types;

pub use device::{BleDevice, NotificationStream};
pub use error::{BleError, Result};
#[cfg(not(target_arch = "wasm32"))]
pub use scanner::{AdvertisementStream, BleScanner, ScannedDevice};
pub use types::{CharacteristicInfo, DeviceFilter, Notification, WriteMode, uuid16};
