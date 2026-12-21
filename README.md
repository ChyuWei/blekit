# blekit

Cross-platform Rust BLE GATT client with a single unified API across desktop, mobile (`btleplug`), and browser (`Web Bluetooth` via WASM), plus a native nearby BLE scanner.

See [the architecture guide](https://github.com/ChyuWei/blekit/blob/main/docs/ARCHITECTURE.md) for detailed design decisions, lifecycle contracts, and platform behavior differences.

## Getting started

Requires Rust 1.89 or later. Native applications need a Tokio runtime with time enabled.

```sh
cargo add blekit --git https://github.com/ChyuWei/blekit
```

The following example reads the standard Battery Level characteristic from a device advertising the Battery Service. In a browser, call `battery_level` from a user gesture.

```rust
use blekit::{BleDevice, DeviceFilter, uuid16};

pub async fn battery_level() -> blekit::Result<Option<u8>> {
    let service = uuid16(0x180f);
    let filter = DeviceFilter::new().with_service(service);
    let mut device = BleDevice::request(filter).await?;
    device.connect().await?;

    let level = device.read(service, uuid16(0x2a19)).await;
    let _ = device.disconnect().await;
    Ok(level?.first().copied())
}
```

## Native discovery and reconnect

Save `device.id()` on the same host. Use `BleDevice::from_id(&id).await?` to retrieve a handle without scanning, or `BleDevice::connect_by_id(&id, Duration::from_secs(10)).await?` to also connect and discover GATT services. A known ID does not imply that the device is awake. Lookup depends on the OS cache on Apple platforms and Linux, and on a valid Bluetooth address on Windows and Android.

For a sorted snapshot use `BleScanner::scan(filter, duration)`. To process updates as they arrive, use the native stream. A device can produce multiple updates per packet.

```rust
use blekit::{BleScanner, DeviceFilter};

pub async fn listen() -> blekit::Result<()> {
    let mut updates = BleScanner::advertisements(DeviceFilter::new()).await?;
    while let Some(item) = updates.next().await {
        let device = item?;
        println!("{} {:?}", device.id, device.rssi);
        if device.name.is_some() {
            break;
        }
    }
    updates.stop().await
}
```

## Backends

* **macOS / Linux / Windows / Android / iOS**: automatically uses `btleplug` (`0.13+`).
* **Browser (`wasm32-unknown-unknown`)**: automatically uses `web-sys` Web Bluetooth API (`--cfg=web_sys_unstable_apis` is configured in `.cargo/config.toml`).

For a Web Bluetooth application, add this to the consuming workspace's `.cargo/config.toml` and start `BleDevice::request` from a user gesture.

```toml
[target.wasm32-unknown-unknown]
rustflags = ["--cfg=web_sys_unstable_apis"]
```

## Tests

Run `cargo test --locked --all-targets` for native coverage. The Web Bluetooth mock uses Node.js 24, the `wasm32-unknown-unknown` Rust target, and a `wasm-bindgen` CLI matching Cargo.lock (0.2.130). From the repository root run

```sh
cargo test --locked --target wasm32-unknown-unknown --test web --no-run --message-format=json | node tests/web.cjs
```

The mock exercises the compiled Wasm bindings without a Bluetooth radio. Browser permissions and physical connections require separate hardware checks.

## Roadmap

* **v0.1 (Current)**
  * [x] Unified GATT API (`BleDevice`, `NotificationStream`, `DeviceFilter`, `WriteMode`, `BleError`)
  * [x] Native backend (`btleplug 0.13`) + `BleScanner` verified on macOS
  * [x] Web backend (`web-sys` Web Bluetooth) with bounded notification queue and passive disconnect handling
  * [x] Verify `wasm32-unknown-unknown` build target
  * [x] `BleScanner::advertisements()` for continuous native advertisement updates
  * [x] `BleDevice::characteristics()` for characteristic enumeration by service
* **v0.2**
  * [ ] Connection state helper (`is_connected()`)
  * [ ] Hardware & Chrome browser end-to-end verification

## License

Licensed under either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.
