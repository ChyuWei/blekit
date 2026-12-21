use std::fmt;
use uuid::Uuid;

use crate::backend::{PlatformDevice, PlatformNotificationStream};
use crate::error::Result;
use crate::types::{CharacteristicInfo, DeviceFilter, Notification, WriteMode};

/// Independent stream of GATT notifications decoupled from [`BleDevice`].
///
/// Allows awaiting incoming notifications concurrently while issuing serialized
/// GATT operations such as [`BleDevice::write`] and [`BleDevice::read`].
pub struct NotificationStream {
    inner: PlatformNotificationStream,
}

impl fmt::Debug for NotificationStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotificationStream").finish_non_exhaustive()
    }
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

impl fmt::Debug for BleDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BleDevice")
            .field("id", &self.id())
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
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

    /// Retrieve a device using a previous [`Self::id`] on this platform,
    /// without scanning or connecting. A known device may be out of range.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn from_id(id: &str) -> Result<Self> {
        PlatformDevice::from_id(id).await.map(Self::from_platform)
    }

    /// Retrieve and connect without scanning. The deadline covers lookup,
    /// connection and GATT discovery. Requires a Tokio runtime with time enabled.
    /// An expired deadline returns [`crate::BleError::Timeout`].
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn connect_by_id(id: &str, timeout: std::time::Duration) -> Result<Self> {
        use tokio::time::{Instant, timeout_at};
        // Check before constructing the timer, which also needs a runtime.
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| crate::BleError::Unsupported("connect_by_id requires a Tokio runtime"))?;
        let deadline = Instant::now() + timeout;
        let mut device = timeout_at(deadline, Self::from_id(id))
            .await
            .map_err(|_| crate::BleError::Timeout)??;
        match timeout_at(deadline, device.connect()).await {
            Ok(result) => result.map(|()| device),
            Err(_) => {
                // The link may already be up if discovery timed out.
                runtime.spawn(async move {
                    let _ = device.disconnect().await;
                });
                Err(crate::BleError::Timeout)
            }
        }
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
    /// Calling [`Self::connect`] while already connected is an idempotent no-op.
    /// Reconnecting after a disconnect does not automatically restore previous subscriptions.
    pub async fn connect(&mut self) -> Result<()> {
        self.inner.connect().await
    }

    /// Check whether this handle has a live GATT session. A confirmed
    /// disconnect clears cached handles and closes the notification stream.
    /// Backend query failures are returned as errors.
    pub async fn is_connected(&mut self) -> Result<bool> {
        self.inner.is_connected().await
    }

    /// List accessible primary service UUIDs, sorted and deduplicated.
    /// Use [`Self::characteristics`] to inspect their capabilities.
    pub async fn services(&mut self) -> Result<Vec<Uuid>> {
        let mut services = self.inner.services().await?;
        services.sort_unstable();
        services.dedup();
        Ok(services)
    }

    /// List accessible characteristics and their capabilities without reading values.
    /// Web Bluetooth only exposes services granted to the application.
    pub async fn characteristics(&mut self) -> Result<Vec<CharacteristicInfo>> {
        self.inner.characteristics().await
    }

    /// Take the independent [`NotificationStream`] for the active connection.
    ///
    /// Can be called once per connection after [`Self::connect`].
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn connect_by_id_without_runtime_returns_error_before_creating_timer() {
        let result = futures::executor::block_on(BleDevice::connect_by_id(
            "",
            std::time::Duration::from_secs(1),
        ));
        assert!(matches!(result, Err(crate::BleError::Unsupported(_))));
    }
}
