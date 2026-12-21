use std::collections::HashMap;
use std::time::Duration;

use btleplug::api::{Central, CentralEvent, Peripheral as _, PeripheralProperties};
use btleplug::platform::{Adapter, Peripheral, PeripheralId};
use futures::stream::{BoxStream, StreamExt};
use std::fmt;
use uuid::Uuid;

use crate::backend::PlatformDevice;
use crate::backend::native::{Scan, acquire_adapter, backend_error, finish_scan, matches_filter};
use crate::device::BleDevice;
use crate::error::Result;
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

impl fmt::Debug for ScannedDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScannedDevice")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("rssi", &self.rssi)
            .finish_non_exhaustive()
    }
}

impl ScannedDevice {
    /// Convert this discovered device into a [`BleDevice`] ready for GATT connection.
    pub fn into_device(self) -> BleDevice {
        BleDevice::from_platform(self.into_platform())
    }

    pub(crate) fn into_platform(self) -> PlatformDevice {
        PlatformDevice::from_peripheral(
            self.adapter,
            self.peripheral,
            self.peripheral_id,
            self.name,
        )
    }

    async fn matching(
        adapter: &Adapter,
        peripheral: Peripheral,
        filter: &DeviceFilter,
        event: Option<CentralEvent>,
    ) -> Result<Option<Self>> {
        let mut props = match peripheral.properties().await {
            Ok(Some(props)) => props,
            Ok(None) | Err(btleplug::Error::DeviceNotFound) => return Ok(None),
            Err(e) => return Err(backend_error(e)),
        };
        if let Some(event) = event {
            apply_update(&mut props, event);
        }
        if !matches_filter(&props, filter) {
            return Ok(None);
        }
        let peripheral_id = peripheral.id();
        Ok(Some(Self {
            adapter: adapter.clone(),
            peripheral,
            id: peripheral_id.to_string(),
            peripheral_id,
            name: props.local_name,
            rssi: props.rssi,
            services: props.services,
            manufacturer_data: props.manufacturer_data,
            service_data: props.service_data,
        }))
    }
}

// The cache may already contain a newer payload when queued events are polled.
fn apply_update(props: &mut PeripheralProperties, event: CentralEvent) {
    match event {
        CentralEvent::ManufacturerDataAdvertisement {
            manufacturer_data, ..
        } => props.manufacturer_data = manufacturer_data,
        CentralEvent::ServiceDataAdvertisement { service_data, .. } => {
            props.service_data = service_data
        }
        CentralEvent::ServicesAdvertisement { services, .. } => props.services = services,
        CentralEvent::RssiUpdate { rssi, .. } => props.rssi = Some(rssi),
        _ => {}
    }
}

async fn update(
    adapter: &Adapter,
    filter: &DeviceFilter,
    event: CentralEvent,
) -> Result<Option<ScannedDevice>> {
    let id = match &event {
        CentralEvent::DeviceDiscovered(id)
        | CentralEvent::DeviceUpdated(id)
        | CentralEvent::ManufacturerDataAdvertisement { id, .. }
        | CentralEvent::ServiceDataAdvertisement { id, .. }
        | CentralEvent::ServicesAdvertisement { id, .. }
        | CentralEvent::RssiUpdate { id, .. } => id,
        _ => return Ok(None),
    };
    match adapter.peripheral(id).await {
        Ok(p) => ScannedDevice::matching(adapter, p, filter, Some(event)).await,
        Err(btleplug::Error::DeviceNotFound) => Ok(None),
        Err(e) => Err(backend_error(e)),
    }
}

/// Live native discovery updates. One radio packet may generate multiple updates.
/// Drop schedules best-effort cleanup. Use [`Self::stop`] to await it.
pub struct AdvertisementStream {
    pub(crate) scan: Scan,
    pub(crate) updates: BoxStream<'static, Result<ScannedDevice>>,
}

impl fmt::Debug for AdvertisementStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdvertisementStream")
            .finish_non_exhaustive()
    }
}

impl AdvertisementStream {
    /// Wait for the next matching update, or None when the adapter stream ends.
    pub async fn next(&mut self) -> Option<Result<ScannedDevice>> {
        self.updates.next().await
    }
    /// Stop scanning and report any adapter cleanup error.
    pub async fn stop(self) -> Result<()> {
        self.scan.stop().await
    }
}

/// Nearby BLE device & advertisement scanner (native platforms only).
#[derive(Debug)]
pub struct BleScanner;

impl BleScanner {
    /// Start scanning immediately. Updates from the same device are not deduplicated.
    pub async fn advertisements(filter: DeviceFilter) -> Result<AdvertisementStream> {
        let adapter = acquire_adapter().await?;
        let events = adapter.events().await.map_err(backend_error)?;
        let scan = Scan::start(&adapter, &filter).await?;
        let updates = futures::stream::unfold(
            (events, adapter, filter),
            |(mut events, adapter, filter)| async move {
                while let Some(event) = events.next().await {
                    if let Some(item) = update(&adapter, &filter, event).await.transpose() {
                        return Some((item, (events, adapter, filter)));
                    }
                }
                None
            },
        )
        .boxed();
        Ok(AdvertisementStream { scan, updates })
    }

    /// Scan for nearby BLE devices matching `filter` for `duration`, strongest signal first.
    pub async fn scan(filter: DeviceFilter, duration: Duration) -> Result<Vec<ScannedDevice>> {
        let adapter = acquire_adapter().await?;
        let scan = Scan::start(&adapter, &filter).await?;
        tokio::time::sleep(duration).await;
        let result = Self::snapshot(&adapter, &filter).await;
        finish_scan(result, scan.stop()).await
    }

    async fn snapshot(adapter: &Adapter, filter: &DeviceFilter) -> Result<Vec<ScannedDevice>> {
        let mut results = Vec::new();
        for peripheral in adapter.peripherals().await.map_err(backend_error)? {
            if let Some(device) = ScannedDevice::matching(adapter, peripheral, filter, None).await?
            {
                results.push(device);
            }
        }
        results.sort_by_key(|device| std::cmp::Reverse(device.rssi));
        Ok(results)
    }
}

#[cfg(all(test, target_vendor = "apple"))]
mod tests {
    use super::*;
    #[test]
    fn queued_updates_keep_their_own_data_and_filter_services() {
        let id = PeripheralId::from(crate::uuid16(1));
        let service = crate::uuid16(2);
        let mut props = PeripheralProperties::default();
        let filter = DeviceFilter::new().with_service(service);
        assert!(!matches_filter(&props, &filter));
        apply_update(
            &mut props,
            CentralEvent::ServicesAdvertisement {
                id: id.clone(),
                services: vec![service],
            },
        );
        assert!(matches_filter(&props, &filter));
        for n in [10, 20] {
            apply_update(
                &mut props,
                CentralEvent::ManufacturerDataAdvertisement {
                    id: id.clone(),
                    manufacturer_data: HashMap::from([(1, vec![n])]),
                },
            );
            assert_eq!(props.manufacturer_data[&1], [n]);
            apply_update(
                &mut props,
                CentralEvent::ServiceDataAdvertisement {
                    id: id.clone(),
                    service_data: HashMap::from([(service, vec![n])]),
                },
            );
            assert_eq!(props.service_data[&service], [n]);
            apply_update(
                &mut props,
                CentralEvent::RssiUpdate {
                    id: id.clone(),
                    rssi: -(n as i16),
                },
            );
            assert_eq!(props.rssi, Some(-(n as i16)));
        }
    }
}
