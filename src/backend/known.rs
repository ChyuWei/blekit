//! Resolve only the requested platform ID. Never fall back to an active scan.
use super::native::backend_error;
use crate::{BleError, Result};
use btleplug::{
    api::Central,
    platform::{Adapter, Peripheral},
};

#[cfg(any(target_vendor = "apple", target_os = "linux"))]
use btleplug::api::Peripheral as _;

#[cfg(target_vendor = "apple")]
pub(super) async fn retrieve(id: &str) -> Result<(Adapter, Peripheral)> {
    let id = btleplug::platform::PeripheralId::from(
        uuid::Uuid::parse_str(id).map_err(|_| BleError::InvalidDeviceId)?,
    );
    let adapter = super::native::acquire_adapter().await?;
    let device = adapter
        .retrieve_peripherals(btleplug::api::RetrievePeripheralsOptions {
            identifiers: Some(vec![id.clone()]),
            services: None,
        })
        .await
        .map_err(backend_error)?
        .into_iter()
        .find(|p| p.id() == id)
        .ok_or(BleError::DeviceNotFound)?;
    Ok((adapter, device))
}

#[cfg(target_os = "linux")]
pub(super) async fn retrieve(id: &str) -> Result<(Adapter, Peripheral)> {
    // BlueZ IDs include the adapter. Its peripherals() lists known D-Bus
    // devices without starting discovery.
    use btleplug::api::Manager as _;
    if id.is_empty() {
        return Err(BleError::InvalidDeviceId);
    }
    let adapters = btleplug::platform::Manager::new()
        .await
        .map_err(backend_error)?
        .adapters()
        .await
        .map_err(backend_error)?;
    if adapters.is_empty() {
        return Err(BleError::NoAdapter);
    }
    for adapter in adapters {
        if let Some(p) = adapter
            .peripherals()
            .await
            .map_err(backend_error)?
            .into_iter()
            .find(|p| p.id().to_string() == id)
        {
            return Ok((adapter, p));
        }
    }
    Err(BleError::DeviceNotFound)
}

#[cfg(any(target_os = "windows", target_os = "android"))]
pub(super) async fn retrieve(id: &str) -> Result<(Adapter, Peripheral)> {
    let address = id
        .parse::<btleplug::api::BDAddr>()
        .map_err(|_| BleError::InvalidDeviceId)?;
    #[cfg(target_os = "windows")]
    let id = btleplug::platform::PeripheralId::from(address);
    #[cfg(target_os = "android")]
    let id = serde_json::from_value(serde_json::Value::String(address.to_string()))
        .map_err(|_| BleError::InvalidDeviceId)?;
    let adapter = super::native::acquire_adapter().await?;
    let peripheral = adapter.add_peripheral(&id).await.map_err(backend_error)?;
    Ok((adapter, peripheral))
}
