use std::collections::HashMap;
use std::time::Duration;

use btleplug::api::{Central, Peripheral as _};
use btleplug::platform::{Adapter, Peripheral, PeripheralId};
use uuid::Uuid;

use crate::backend::PlatformDevice;
use crate::backend::native::{Scan, acquire_adapter, matches_filter};
use crate::device::BleDevice;
use crate::error::{BleError, Result};
use crate::types::DeviceFilter;

/// A nearby BLE device discovered by [`BleScanner`].
pub struct ScannedDevice {
    adapter: Adapter,
    peripheral: Peripheral,
    peripheral_id: PeripheralId,
    pub id: String,
    pub name: Option<String>,
    pub rssi: Option<i16>,
    pub services: Vec<Uuid>,
    pub manufacturer_data: HashMap<u16, Vec<u8>>,
    pub service_data: HashMap<Uuid, Vec<u8>>,
}

impl ScannedDevice {
    /// Convert this discovered device into a [`BleDevice`] ready for GATT connection.
    pub fn into_device(self) -> BleDevice {
        BleDevice::from_platform(PlatformDevice::from_peripheral(
            self.adapter,
            self.peripheral,
            self.peripheral_id,
            self.name,
        ))
    }
}

/// Nearby BLE device & advertisement scanner (native platforms only).
pub struct BleScanner;

impl BleScanner {
    /// Scan for nearby BLE devices matching `filter` for `duration` and return discovered devices.
    pub async fn scan(filter: DeviceFilter, duration: Duration) -> Result<Vec<ScannedDevice>> {
        let adapter = acquire_adapter().await?;

        let scan = Scan::start(&adapter, &filter).await?;
        tokio::time::sleep(duration).await;
        scan.stop().await?;

        let peripherals = adapter
            .peripherals()
            .await
            .map_err(|e| BleError::Backend(e.to_string()))?;

        let mut results = Vec::new();
        for peripheral in peripherals {
            let Ok(Some(props)) = peripheral.properties().await else {
                continue;
            };
            if !matches_filter(&props, &filter) {
                continue;
            }
            let peripheral_id = peripheral.id();
            results.push(ScannedDevice {
                adapter: adapter.clone(),
                id: peripheral_id.to_string(),
                peripheral_id,
                name: props.local_name,
                rssi: props.rssi,
                services: props.services,
                manufacturer_data: props.manufacturer_data,
                service_data: props.service_data,
                peripheral,
            });
        }

        // Sort strongest signal first for convenient display.
        results.sort_by_key(|device| std::cmp::Reverse(device.rssi));
        Ok(results)
    }
}
