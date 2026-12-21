# `blekit` Architecture

> **Overview**: A cross-platform Rust BLE GATT client library providing a unified async API across desktop, mobile (`btleplug`), and browser (`Web Bluetooth` via WASM), alongside a native-only nearby device & advertisement scanner.

---

## 1. Goals & Non-Goals

### Goals
1. **Single GATT API, multiple targets**: Write BLE GATT logic once and compile it for desktop/mobile (`btleplug`) or browser (`Web Bluetooth` via WASM) without caller-side `#[cfg]` branching.
2. **Minimal, UUID-addressed GATT surface**: Hide platform-specific Adapter / Peripheral / Service / Characteristic handle trees and expose a concise API for discovery, connection, read, write, and notifications.
3. **Idiomatic async on every target**: Preserve native ergonomics without compromise—`Send` futures on native multi-threaded runtimes, and zero-`unsafe` `!Send` futures on single-threaded browser WASM.

### Non-Goals
* **No Bluetooth Classic (BR/EDR, SPP, A2DP)**: Both `btleplug` and Web Bluetooth are BLE-only.
* **No forced emulation of unsupported browser features**: Passive nearby scanning and advertisement listening are not part of the cross-platform `BleDevice` API; they are provided explicitly on native targets via `BleScanner` (see ADR-4).

---

## 2. Layered Architecture

```mermaid
flowchart TD
    App["Application / Protocol Layer\n(Caller crates)"]
    DeviceAPI["BleDevice + NotificationStream\n(Cross-platform GATT API)"]
    ScannerAPI["BleScanner + ScannedDevice\n(Native-only discovery & advertisements)"]
    Router{"Compile-Time Routing\n#[cfg(target_arch)]"}

    Native["backend::native\n(btleplug 0.13+)"]
    Web["backend::web\n(web-sys + wasm-bindgen-futures)"]

    OS["macOS / iOS (CoreBluetooth)\nLinux (BlueZ) / Windows (WinRT)\nAndroid (JNI)"]
    Browser["Chrome / Edge\nWeb Bluetooth API"]

    App --> DeviceAPI
    App -.->|"not(wasm32)"| ScannerAPI
    ScannerAPI -->|"into_device()"| DeviceAPI
    ScannerAPI --> Native
    DeviceAPI --> Router
    Router -->|"not(wasm32)"| Native
    Router -->|"wasm32"| Web

    Native --> OS
    Web --> Browser
```

---

## 3. Architecture Decision Records (ADRs)

### ADR-1: Facade Struct (`BleDevice`) + `#[cfg]` Backend Delegation Instead of `async trait`
* **Context**: Native async runtimes like `tokio` require `Send` futures, whereas browser WASM types (`web_sys::BluetoothDevice`, `JsFuture`) are `!Send`. At the same time, `blekit` has a small, fixed set of platform backends selected at compile time and does not need third-party external backend implementations or dynamic dispatch. Directly re-exporting separate per-platform structs without a shared wrapper also risks API drift across backends.
* **Decision**: Expose a single public facade struct `BleDevice { inner: backend::PlatformDevice }` in `src/device.rs`. All public method signatures and documentation live in one place and forward directly to the compile-time-selected `PlatformDevice` (`backend::native` or `backend::web`). New platforms are contributed as internal backends under `src/backend/`.
* **Benefits**:
  * **Single source of truth**: Public API signatures and documentation exist once; any backend signature mismatch fails to compile when building for that target.
  * **Zero extra abstraction cost**: Thin forwarding compiles away with no `#[async_trait]` heap boxing or generic boilerplate for callers.
  * **Target-native async**: Native futures are naturally `Send`; Web futures are naturally `!Send` with zero `unsafe`.

### ADR-2: Platform-Dependent Selection & Matching Semantics Under `BleDevice::request(DeviceFilter)`
* **Context**: Native BLE stacks scan passively and enumerate matching devices, whereas Web Bluetooth forbids silent scanning and requires a user-gesture-triggered chooser (`navigator.bluetooth.requestDevice`). When multiple devices of the same model are nearby, auto-selection and user selection behave differently. Additionally, filter matching rules must be identical across platforms so protocol crates remain portable.
* **Decision**: Define `BleDevice::request(filter)` with the explicit contract: **acquire one device matching `DeviceFilter`, where the selection policy is platform-defined**:
  * **Native**: Automatically selects the first matching device discovered within the timeout, then stops scanning.
  * **Web**: Presents the browser's device chooser so the user selects one matching device.
  * Callers on native platforms who need deterministic selection among multiple nearby devices should use `BleScanner::scan()` and convert the chosen entry via `ScannedDevice::into_device()`.
* **Filter matching semantics** (aligned with Web Bluetooth `BluetoothLeScanFilterInit` across all backends):
  * **Empty filter** (no `services`, `name`, or `name_prefix` set): matches all BLE devices (`acceptAllDevices: true` on Web).
  * **Conjunction (`AND`) across fields**: Every populated criterion must match—`services` AND `name` AND `name_prefix` (if both `name` and `name_prefix` are set, both must hold).
  * **Conjunction (`AND`) within `services`**: A device matches `services` only if it advertises **all** listed service UUIDs.
  * **Case-sensitive names**: Both `name` (exact match) and `name_prefix` (prefix match) are **case-sensitive** on all platforms.
* **Handling `optional_services`**: Web Bluetooth requires any service accessed after connection—if not already listed in `filters`—to be declared upfront in `optionalServices`. `DeviceFilter::with_optional_service()` captures this declaratively; native backends ignore it while web forwards it to `RequestDeviceOptions`.

### ADR-3: Address GATT Characteristics by `(service_uuid, char_uuid)`
* **Context**: Platform handles differ significantly (`btleplug` discovers all characteristics upfront as value structs; Web Bluetooth fetches services and characteristics asynchronously on demand).
* **Decision**: `subscribe`, `unsubscribe`, `write`, and `read` accept `(service: Uuid, characteristic: Uuid)` directly. Each backend maintains an internal `HashMap<(Uuid, Uuid), PlatformChar>` cache.
* **Benefits**: Upper layers never hold platform-specific GATT handle types.
* **Trade-offs**: Devices exposing multiple characteristics with the exact same UUID under a single service are not disambiguated by handle (matching Web Bluetooth's default `getCharacteristic(uuid)` behavior). `device.services()` lists unique primary service UUIDs in sorted order, including services with no visible characteristics. `device.characteristics()` returns service and characteristic UUIDs with their capabilities. Web Bluetooth restricts discovery to granted services.

### ADR-4: Separation of Discovery (`BleScanner`) and GATT Interaction (`BleDevice`)
* **Context**: Listing nearby peripherals and passively inspecting advertisements is essential on desktop/mobile (e.g., multi-device selection, broadcast-only sensors), but unsupported by standard Web Bluetooth.
* **Decision**: Separate responsibilities cleanly across three entry points:
  1. **`BleScanner`** (`#[cfg(not(target_arch = "wasm32"))]`):
     * **Snapshot discovery (`BleScanner::scan`, implemented in v0.1)**: Scans for a fixed duration and returns a deduplicated `Vec<ScannedDevice>` with advertisement metadata (RSSI, advertised services, manufacturer/service data).
     * **Continuous advertisement stream (`BleScanner::advertisements`)**: Streams live advertisement updates for broadcast-only sensors without establishing a GATT connection. Each update combines the event payload with cached properties. Repeated IDs and multiple events per advertisement are expected.
  2. **`BleDevice::request(filter)`**: Cross-platform convenience entry point to acquire a single matching device.
  3. **`BleDevice`**: Owns the GATT connection lifecycle and characteristic I/O.
  * Native `BleDevice::from_id` resolves a previously saved platform ID without scanning. `connect_by_id` shares one deadline across lookup, connection and GATT discovery. On connection timeout it schedules best-effort disconnect.
  * On native targets, `BleDevice::request()` and `BleScanner::scan()` share the same underlying adapter acquisition and filter-matching logic inside `backend::native`.
* **Benefits**: Platform capability boundaries are enforced at compile time—no cross-platform `BleDevice` GATT method is stubbed out with `Unsupported` on Web, while native callers retain full scanning capabilities.

### ADR-5: Concurrency Model, Notification Ownership & Cancellation Semantics
* **Context**: Two practical requirements conflict if notification reception and GATT writes both require `&mut BleDevice`:
  1. Callers frequently need to await incoming notifications while concurrently sending commands or ACKs (e.g., inside `select!` or split tasks).
  2. Web Bluetooth forbids concurrent GATT operations on the same device (overlapping `write` / `read` calls throw `GATT operation already in progress`), and many BLE peripherals behave poorly under concurrent GATT requests.
* **Decision**:
  * **Serialized GATT operations**: `connect`, `disconnect`, `subscribe`, `unsubscribe`, `write`, and `read` require `&mut BleDevice`, preventing concurrent GATT calls during normal sequential usage without internal mutexes. A single `BleDevice` is not shared across tasks for simultaneous GATT writes/reads.
  * **Independent `NotificationStream` ownership**:
    * Each transition from `Disconnected` to `Connected` creates a single, connection-scoped `NotificationStream`, retrieved once via `device.take_notifications()`.
    * Dropping the `NotificationStream` does **not** allow taking it again during the same connection (`take_notifications()` continues to return `Err(BleError::NotificationsAlreadyTaken)` until a new `Disconnected -> Connected` transition).
    * Connection lifecycle state is owned and tracked independently by `BleDevice`—it does **not** depend on whether the caller holds or consumes `NotificationStream`.
    * Reconnecting creates a brand-new stream; a `NotificationStream` from an earlier connection is completely isolated and will never receive notifications from a subsequent connection.
    * Dropping `BleDevice` closes the notification channel on Web (so `stream.next().await` drains and returns `None`), while on Native stream termination depends on the underlying link lifecycle; callers should explicitly call `disconnect().await` before dropping `BleDevice`.
  * **Cancellation semantics**:
    * `NotificationStream::next()` is **cancellation-safe** and may be freely used inside `select!` or timeout wrappers.
    * GATT control/I/O futures (`connect`, `disconnect`, `write`, `read`, `subscribe`, `unsubscribe`) are **not cancellation-safe**: dropping an in-flight future (e.g., via `select!` timeout) does not synchronously abort the underlying OS or Web Bluetooth operation.
    * **Recovery after cancellation**:
      * After cancelling a **GATT I/O operation** (`write`, `read`, `subscribe`, `unsubscribe`), subsequent calls may fail with `BleError::Backend` while the cancelled operation finishes; recover by calling `disconnect().await` and reconnecting.
      * After cancelling **`connect()`** or **`disconnect()`**, the underlying operation may still complete asynchronously, leaving the local state temporarily inconsistent with the platform link state. Calling `disconnect().await` performs a best-effort teardown of any already-established underlying link, but cannot guarantee that an in-flight cancelled operation will not still complete after `disconnect().await` returns; `blekit` intentionally avoids introducing a complex cancellation state machine for this race.

### ADR-6: Notification Buffering & Best-Effort Delivery
* **Context**: BLE peripherals push notifications asynchronously over the radio and cannot be flow-controlled by a slow application consumer.
* **Decision**: Notifications are defined as **best-effort delivery** with bounded buffering and no drop-reporting API:
  * **No backpressure & possible drops**:
    * **Web**: Bounded `mpsc` channel (`capacity = 128`) using non-blocking `try_send`; when full, **newest** incoming notifications are dropped.
    * **Native (`btleplug`)**: Backed by `btleplug`'s internal bounded queue, which drops **oldest** unread notifications when a slow consumer lags behind.
  * **Protocol responsibility**: Protocols that cannot tolerate silent loss (e.g., multi-packet reassembly or request-response framing) must handle sequencing, checksums, or timeouts at the protocol layer.
  * **Drain on disconnect (connection-scoped)**: When the device disconnects (actively or passively), `NotificationStream::next()` drains only the buffered notifications already received for that connection before returning `None`. On Native—where disconnect events and notifications arrive from separate streams—observing `CentralEvent::DeviceDisconnected` terminates the stream once immediately ready notifications are drained, preserving strict connection isolation so an old stream can never observe notifications from a subsequent reconnection.

---

## 4. Connection Lifecycle & Platform Differences

### Connection State Machine

```mermaid
stateDiagram-v2
    [*] --> Disconnected: request() / into_device()
    Disconnected --> Connected: connect() succeeds
    Disconnected --> Disconnected: connect() fails (clean rollback)
    Disconnected --> Disconnected: disconnect() (best-effort teardown)
    Connected --> Connected: connect() (idempotent no-op)
    Connected --> Disconnected: disconnect() (always transitions, even on error)
    Connected --> Disconnected: passive disconnect (device sleep / out of range)
```

### State Transition Contracts
1. **Independent connection state management**: `BleDevice` tracks connection state independently of `NotificationStream`—dropping or ignoring `NotificationStream` never prevents `BleDevice` from detecting a dropped link and reconnecting cleanly.
2. **Repeated `connect()`**: Calling `connect()` while the underlying link is genuinely `Connected` is an **idempotent no-op** returning `Ok(())` (and does not create a new `NotificationStream`). If the peripheral has passively disconnected in the meantime, `connect()` detects the dead link, resets local state, and establishes a fresh connection with a new `NotificationStream`.
3. **Failed `connect()`**: Rolls back cleanly to `Disconnected` with no leaked listeners, handles, or partial cache; callers may safely retry `connect()`.
4. **`disconnect()` while `Disconnected`**: Performs a best-effort check/teardown of any lingering underlying platform link (e.g., after a cancelled `connect()`) and returns `Ok(())` idempotently when already disconnected.
5. **Failed `disconnect()`**: Always transitions local state to `Disconnected` and clears all caches, subscriptions, and listeners even if the underlying platform disconnect returns an error, so the device never gets stuck in a half-connected state.
6. **Passive disconnect & in-flight GATT operations**: When the peripheral drops the link, any in-flight or subsequent GATT I/O operation (`read`, `write`, `subscribe`, `unsubscribe`, or `take_notifications`) returns `Err(BleError::NotConnected)` or `Err(BleError::Backend(_))`, local state transitions to `Disconnected`, caches are invalidated, and `NotificationStream::next()` drains buffered items before returning `None`. Meanwhile, `connect()` remains allowed to establish a fresh connection and `disconnect()` remains best-effort idempotent.
7. **Reconnection & subscriptions**: Reconnecting via `connect()` **does not automatically restore previous subscriptions**. Because peripheral CCCD state across reconnects varies by device and OS, callers must explicitly re-subscribe and call `take_notifications()` for the new connection.
8. **`Drop` while `Connected`**: Rust's `Drop` is synchronous and cannot `await` async BLE teardown. On Web, `Drop` synchronously detaches JS listeners and calls `server.disconnect()`; on Native, `Drop` releases Rust handles without guaranteeing an immediate OS-level BLE disconnect. Callers requiring deterministic disconnection must explicitly call `disconnect().await`.
9. **Connection status**. `is_connected().await` reports whether the handle has an active GATT session. An inactive session returns `Ok(false)` without querying the adapter. A confirmed disconnect resets local state. Other link query errors propagate without discarding a live session. The result is a snapshot.

### Typical Interaction Flow

```mermaid
sequenceDiagram
    participant App as Caller
    participant Dev as BleDevice
    participant Stream as NotificationStream

    App->>Dev: BleDevice::request(filter)
    App->>Dev: dev.connect()
    App->>Dev: let mut rx = dev.take_notifications()?
    App->>Dev: dev.subscribe(svc, notify_chr)

    par Concurrent receive & command loop
        App->>Dev: dev.write(svc, write_chr, cmd, WithResponse)
    and
        Stream-->>App: rx.next() -> Some(Notification)
    end

    App->>Dev: dev.disconnect()
    Stream-->>App: rx.next() -> None (after draining buffered items)
```

### Cross-Platform Behavioral Differences

| Aspect | Native (`btleplug`) | Web (`web-sys` Web Bluetooth) |
| :--- | :--- | :--- |
| **`request(filter)` selection** | Auto-selects first matching device within timeout (default 15s) | Opens browser chooser; user picks one device (requires user gesture) |
| **`optional_services` in filter** | Ignored (all services accessible after connect) | Required upfront for any service accessed after connect that is not already listed in `filters` |
| **Characteristic discovery** | Eagerly discovered during `connect()` | Lazily fetched and cached on first `read`/`write`/`subscribe` |
| **Passive disconnect detection** | `BleDevice` queries live link state (`peripheral.is_connected()`) independently; `NotificationStream` actively monitors `CentralEvent::DeviceDisconnected` to guarantee stream termination even if `btleplug`'s own notification stream stays open | `BleDevice` checks `server.connected()` and attaches `gattserverdisconnected` to reset state and close the notification channel |
| **Notification overflow** | Drops oldest unread items (`btleplug` internal bounded queue) | Drops newest incoming items (`mpsc` bounded channel, capacity 128) |
| **Nearby / broadcast scanning** | Supported via `BleScanner` | Unavailable (excluded at compile time) |
| **Future `Send` bound** | `Send` (compatible with `tokio::spawn`) | `!Send` (single-threaded WASM, zero `unsafe`) |
| **`Drop` while connected** | Releases Rust handles only; OS disconnect not guaranteed | Synchronously detaches listeners and calls `server.disconnect()` |

---

## 5. Module Layout

```text
blekit/
├── Cargo.toml                  # Rust 2024 edition; target-gated native & WASM deps
├── .cargo/
│   └── config.toml             # Enables web_sys_unstable_apis for wasm32-unknown-unknown
├── docs/
│   └── ARCHITECTURE.md         # This document
├── README.md                   # Quickstart, examples, and roadmap
├── examples/
│   └── scan.rs                 # Native nearby BLE scanner example
└── src/
    ├── lib.rs                  # Public re-exports
    ├── device.rs               # Public BleDevice facade & NotificationStream
    ├── scanner.rs              # Native-only BleScanner & ScannedDevice
    ├── error.rs                # Unified BleError & Result<T>
    ├── types.rs                # DeviceFilter, WriteMode, Notification, uuid16()
    └── backend/
        ├── mod.rs              # Compile-time PlatformDevice routing
        ├── native.rs           # Desktop & mobile backend (btleplug) + shared scan helpers
        └── web.rs              # Browser WASM backend (web-sys Web Bluetooth)
```

---

## 6. Error Model & Resource Cleanup

### Unified Error Model (`BleError`)

| Variant | Meaning | Platform Notes |
| :--- | :--- | :--- |
| `NoAdapter` | No Bluetooth adapter available | Native: empty `adapters()` list |
| `DeviceNotFound` | No matching device discovered | Native: scan timed out or known device missing |
| `InvalidDeviceId` | Malformed platform identifier | Native ID lookup |
| `Timeout` | Operation exceeded its deadline | Native direct connection, backend timeout or Web TimeoutError |
| `PermissionDenied` | User cancelled or permission denied | Web: `NotFoundError` / user cancelled chooser |
| `NotConnected` | GATT call made while `Disconnected` | Returned before issuing backend I/O or on detected disconnect |
| `NotificationsAlreadyTaken` | `take_notifications()` called more than once per connection | Only one `NotificationStream` per `connect()` cycle |
| `CharacteristicNotFound` | Target UUID not found on device | Cache miss or `getCharacteristic` failure |
| `Unsupported(&'static str)` | Runtime environment lacks BLE support | E.g., missing `window` or browser without Web Bluetooth API |
| `Backend(String)` | Underlying backend error | Catch-all for platform errors (including dropped-link I/O failures) |

### Resource Cleanup Guarantees
* **Native**: `request_with_timeout` and `BleScanner::scan` always invoke `adapter.stop_scan()` on exit (success, error, or timeout) and preserve the original result if cleanup fails. Explicit `AdvertisementStream::stop()` reports cleanup failures. Dropping the stream schedules best-effort cleanup on the current Tokio runtime.
* **Web**: Event listener closures (`characteristicvaluechanged` and `gattserverdisconnected`) are owned inside `PlatformDevice` instead of `.forget()`-ing them, and are explicitly removed and dropped on `unsubscribe()`, `disconnect()`, and `Drop`.
* **Idempotent Subscriptions**: Repeated `subscribe(service, char)` calls on an already-subscribed characteristic are a no-op, preventing duplicate callbacks.
