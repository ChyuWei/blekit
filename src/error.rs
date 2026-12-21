use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BleError {
    #[error("no Bluetooth adapter available")]
    NoAdapter,

    #[error("no matching BLE device found")]
    DeviceNotFound,

    #[error("invalid platform BLE device identifier")]
    InvalidDeviceId,

    #[error("Bluetooth operation timed out")]
    Timeout,

    #[error("BLE device is not connected")]
    NotConnected,

    #[error("notification stream has already been taken for this connection")]
    NotificationsAlreadyTaken,

    #[error("characteristic {characteristic} not found in service {service}")]
    CharacteristicNotFound { service: Uuid, characteristic: Uuid },

    #[error("Bluetooth permission denied or cancelled by user")]
    PermissionDenied,

    #[error("operation not supported on this platform: {0}")]
    Unsupported(&'static str),

    #[error("backend error: {0}")]
    Backend(String),
}

pub type Result<T> = std::result::Result<T, BleError>;
