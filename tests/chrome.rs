#![cfg(target_arch = "wasm32")]
use blekit::{BleDevice, DeviceFilter, uuid16};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub async fn check() -> Result<(), JsValue> {
    lifecycle()
        .await
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

async fn lifecycle() -> blekit::Result<()> {
    let service = uuid16(0x180f);
    let level = uuid16(0x2a19);
    let mut device = BleDevice::request(DeviceFilter::new().with_service(service)).await?;
    assert!(!device.is_connected().await?);
    device.connect().await?;
    assert!(device.is_connected().await?);
    assert_eq!(device.services().await?, [service]);
    let chars = device.characteristics().await?;
    assert!(
        chars
            .iter()
            .any(|ch| ch.service == service && ch.characteristic == level && ch.read)
    );
    assert_eq!(device.read(service, level).await?, [85]);
    device.disconnect().await?;
    assert!(!device.is_connected().await?);
    Ok(())
}
