#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use blekit::{BleScanner, DeviceFilter};

#[cfg(not(target_arch = "wasm32"))]
#[tokio::main]
async fn main() -> blekit::Result<()> {
    println!("Scanning nearby BLE devices for 5 seconds...");
    let devices = BleScanner::scan(DeviceFilter::new(), Duration::from_secs(5)).await?;

    println!("Found {} device(s):\n", devices.len());
    for dev in devices {
        let name = dev.name.as_deref().unwrap_or("<unnamed>");
        let rssi = dev
            .rssi
            .map(|r| format!("{r} dBm"))
            .unwrap_or_else(|| "n/a".into());
        println!("- {name} | id={} | rssi={rssi}", dev.id);
        if !dev.services.is_empty() {
            println!("    services: {:?}", dev.services);
        }
        if !dev.manufacturer_data.is_empty() {
            println!("    mfg_data: {:02X?}", dev.manufacturer_data);
        }
    }

    Ok(())
}
