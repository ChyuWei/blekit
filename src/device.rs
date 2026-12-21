use uuid::Uuid;

use crate::backend::{PlatformDevice, PlatformNotificationStream};
use crate::error::Result;
use crate::types::{DeviceFilter, Notification, WriteMode};

/// Independent stream of GATT notifications decoupled from [`BleDevice`].
///
/// Allows awaiting incoming notifications concurrently while issuing serialized
/// GATT operations (e.g., `write`, `read`, `subscribe`) on [`BleDevice`].
pub struct NotificationStream {
    inner: PlatformNotificationStream,
}

impl NotificationStream {
    /// Wait for the next notification payload, or return `None` once the device
    /// disconnects and all buffered notifications have been drained.
    pub async fn next(&mut self) -> Option<Notification> {
        self.inner.next().await
    }
}

/// Cross-platform BLE GATT device handle.
///
/// Wraps the compile-time-selected platform backend (`btleplug` on native targets,
/// Web Bluetooth on `wasm32`) behind a single unified API.
pub struct BleDevice {
    inner: PlatformDevice,
}

impl BleDevice {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn from_platform(inner: PlatformDevice) -> Self {
        Self { inner }
    }

    /// Acquire a single BLE device matching `filter`.
    ///
    /// Device selection policy is platform-defined:
    /// - **Native**: automatically selects the first matching device found within the default timeout (15s).
    /// - **Web (WASM)**: invokes `navigator.bluetooth.requestDevice` so the user selects a device (must be called from a user gesture).
    pub async fn request(filter: DeviceFilter) -> Result<Self> {
        let inner = PlatformDevice::request(filter).await?;
        Ok(Self { inner })
    }

    /// Acquire a single BLE device matching `filter` with a custom scan timeout (native only).
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn request_with_timeout(
        filter: DeviceFilter,
        timeout: std::time::Duration,
    ) -> Result<Self> {
        let inner = PlatformDevice::request_with_timeout(filter, timeout).await?;
        Ok(Self { inner })
    }

    /// Return the platform-specific device identifier.
    pub fn id(&self) -> String {
        self.inner.id()
    }

    /// Return the advertised or cached device name, if available.
    pub fn name(&self) -> Option<String> {
        self.inner.name()
    }

    /// Connect to the device's GATT server and prepare characteristics for I/O.
    ///
    /// Calling `connect()` while already connected is an idempotent no-op.
    /// Reconnecting after a disconnect does not automatically restore previous subscriptions.
    pub async fn connect(&mut self) -> Result<()> {
        self.inner.connect().await
    }

    /// Take the independent [`NotificationStream`] for the active connection.
    ///
    /// Can be called once per connection after [`connect`](Self::connect).
    pub fn take_notifications(&mut self) -> Result<NotificationStream> {
        let inner = self.inner.take_notifications()?;
        Ok(NotificationStream { inner })
    }

    /// Disconnect from the device, invalidate cached handles, and release active subscriptions.
    pub async fn disconnect(&mut self) -> Result<()> {
        self.inner.disconnect().await
    }

    /// Enable notifications on the given `(service, characteristic)` UUID pair.
    ///
    /// Idempotent when already subscribed.
    pub async fn subscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.inner.subscribe(service, characteristic).await
    }

    /// Disable notifications on the given `(service, characteristic)` UUID pair.
    /// While connected, an inactive or unknown UUID pair is a successful no-op.
    pub async fn unsubscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.inner.unsubscribe(service, characteristic).await
    }

    /// Write raw bytes to the given `(service, characteristic)` UUID pair.
    pub async fn write(
        &mut self,
        service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        mode: WriteMode,
    ) -> Result<()> {
        self.inner.write(service, characteristic, data, mode).await
    }

    /// Read raw bytes from the given `(service, characteristic)` UUID pair.
    pub async fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>> {
        self.inner.read(service, characteristic).await
    }
}
