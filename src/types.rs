use uuid::Uuid;

/// Construct a standard 128-bit Bluetooth Base UUID from a 16-bit assigned number.
///
/// Example: `uuid16(0x00FF)` -> `000000ff-0000-1000-8000-00805f9b34fb`.
pub const fn uuid16(short: u16) -> Uuid {
    let hi = ((short as u128) << 96) | 0x0000_0000_0000_1000_8000_0080_5f9b_34fb;
    Uuid::from_u128(hi)
}

/// Filter criteria used when discovering or requesting a BLE device.
///
/// Matching semantics match Web Bluetooth `BluetoothLeScanFilterInit` across all backends:
/// - Empty filter matches all devices.
/// - All populated fields are combined with `AND`.
/// - Multiple entries in `services` are combined with `AND`.
/// - `name` and `name_prefix` are case-sensitive.
#[derive(Debug, Clone, Default)]
pub struct DeviceFilter {
    /// Service UUIDs that a device must advertise (all listed services must be present).
    pub services: Vec<Uuid>,
    /// Additional service UUIDs that will be accessed after connection
    /// (required by Web Bluetooth `optionalServices` if not already in `services`).
    pub optional_services: Vec<Uuid>,
    /// Exact device name match (case-sensitive).
    pub name: Option<String>,
    /// Device name prefix match (case-sensitive).
    pub name_prefix: Option<String>,
}

impl DeviceFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_service(mut self, service: Uuid) -> Self {
        self.services.push(service);
        self
    }

    pub fn with_optional_service(mut self, service: Uuid) -> Self {
        self.optional_services.push(service);
        self
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn with_name_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.name_prefix = Some(prefix.into());
        self
    }
}

/// Write semantics for GATT characteristic writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    WithResponse,
    WithoutResponse,
}

/// Incoming notification payload from a subscribed GATT characteristic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub service: Uuid,
    pub characteristic: Uuid,
    pub value: Vec<u8>,
}

/// Public GATT metadata. UUIDs can be passed directly to [`crate::BleDevice`] methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacteristicInfo {
    pub service: Uuid,
    pub characteristic: Uuid,
    pub read: bool,
    pub write: bool,
    pub write_without_response: bool,
    pub notify: bool,
    pub indicate: bool,
}
