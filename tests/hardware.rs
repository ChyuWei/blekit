#![cfg(not(target_arch = "wasm32"))]

use blekit::{BleDevice, BleError};
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
#[ignore = "requires BLEKIT_DEVICE_ID and a reachable peripheral"]
async fn known_device_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let id = std::env::var("BLEKIT_DEVICE_ID")?;
    let mut device = timeout(Duration::from_secs(5), BleDevice::from_id(&id)).await??;
    assert!(!device.is_connected().await?);
    assert!(matches!(
        device.services().await,
        Err(BleError::NotConnected)
    ));
    eprintln!("Known device resolved, connecting without scanning");
    let check = timeout(Duration::from_secs(15), async {
        device.connect().await?;
        assert!(device.is_connected().await?);
        let services = device.services().await?;
        let chars = device.characteristics().await?;
        eprintln!(
            "{} primary services, {} characteristics",
            services.len(),
            chars.len()
        );
        Ok::<_, BleError>(())
    })
    .await;
    let cleanup = timeout(Duration::from_secs(5), device.disconnect()).await;
    check??;
    cleanup??;
    assert!(!device.is_connected().await?);
    Ok(())
}
