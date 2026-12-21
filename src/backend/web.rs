use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::mpsc::{self, Receiver, Sender};
use futures::stream::StreamExt;
use js_sys::{DataView, JsString, Uint8Array};
use uuid::Uuid;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    BluetoothDevice, BluetoothLeScanFilterInit, BluetoothRemoteGattCharacteristic,
    BluetoothRemoteGattServer, BluetoothRemoteGattService, Event, EventTarget,
    RequestDeviceOptions,
};

use crate::error::{BleError, Result};
use crate::types::{CharacteristicInfo, DeviceFilter, Notification, WriteMode};

/// Bounded notification queue capacity matching native bounded-queue semantics.
const NOTIFICATION_BUFFER_CAPACITY: usize = 128;

pub(crate) struct PlatformNotificationStream {
    rx: Receiver<Notification>,
}

impl PlatformNotificationStream {
    pub async fn next(&mut self) -> Option<Notification> {
        self.rx.next().await
    }
}

// Register before awaiting the JS promise. Dropping a cancelled future must
// unregister its callback before wasm-bindgen frees the Rust closure.
struct Listener {
    target: EventTarget,
    kind: &'static str,
    callback: Closure<dyn FnMut(Event)>,
}

impl Listener {
    fn attach(
        target: &EventTarget,
        kind: &'static str,
        callback: Closure<dyn FnMut(Event)>,
    ) -> Result<Self> {
        target
            .add_event_listener_with_callback(kind, callback.as_ref().unchecked_ref())
            .map_err(map_js_error)?;
        Ok(Self {
            target: target.clone(),
            kind,
            callback,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback(self.kind, self.callback.as_ref().unchecked_ref());
    }
}

#[derive(Default)]
struct GattCache {
    characteristics: HashMap<(Uuid, Uuid), BluetoothRemoteGattCharacteristic>,
    subscriptions: HashMap<(Uuid, Uuid), Listener>,
}

pub(crate) struct PlatformDevice {
    device: BluetoothDevice,
    server: Option<BluetoothRemoteGattServer>,
    cache: Rc<RefCell<GattCache>>,
    disconnect_listener: Option<Listener>,
    tx: Option<Rc<RefCell<Sender<Notification>>>>,
    pending_rx: Option<Receiver<Notification>>,
}

impl PlatformDevice {
    /// Trigger the browser's Web Bluetooth device chooser (`navigator.bluetooth.requestDevice`).
    ///
    /// Must be called from a user gesture (such as a button click handler).
    pub async fn request(filter: DeviceFilter) -> Result<Self> {
        let window = web_sys::window().ok_or(BleError::Unsupported("window not available"))?;
        let bluetooth = window
            .navigator()
            .bluetooth()
            .ok_or(BleError::Unsupported("Web Bluetooth API not available"))?;

        let options = build_request_options(&filter);
        let js_device = JsFuture::from(bluetooth.request_device(&options))
            .await
            .map_err(|err| {
                if error_name(&err).as_deref() == Some("NotFoundError") {
                    BleError::PermissionDenied
                } else {
                    map_js_error(err)
                }
            })?;
        let device: BluetoothDevice = js_device
            .dyn_into()
            .map_err(|_| BleError::Backend("failed to cast BluetoothDevice".into()))?;

        Ok(Self {
            device,
            server: None,
            cache: Rc::default(),
            disconnect_listener: None,
            tx: None,
            pending_rx: None,
        })
    }

    pub fn id(&self) -> String {
        self.device.id()
    }

    pub fn name(&self) -> Option<String> {
        self.device.name()
    }

    pub async fn connect(&mut self) -> Result<()> {
        if self.is_server_connected() {
            return Ok(());
        }

        self.reset_state();

        let gatt = self
            .device
            .gatt()
            .ok_or_else(|| BleError::Backend("device has no GATT server".into()))?;
        // futures mpsc gives each sender one additional slot. Share one sender.
        let (tx, rx) = mpsc::channel(NOTIFICATION_BUFFER_CAPACITY - 1);
        let tx = Rc::new(RefCell::new(tx));
        let on_disconnect = tx.clone();
        let cache = self.cache.clone();
        let listener = Listener::attach(
            &self.device,
            "gattserverdisconnected",
            Closure::new(move |_: Event| {
                cache.take();
                on_disconnect.borrow_mut().close_channel();
            }),
        )?;
        JsFuture::from(gatt.connect()).await.map_err(map_js_error)?;
        if !gatt.connected() || tx.borrow().is_closed() {
            return Err(BleError::NotConnected);
        }
        self.disconnect_listener = Some(listener);
        self.server = Some(gatt);
        self.tx = Some(tx);
        self.pending_rx = Some(rx);
        Ok(())
    }

    pub async fn is_connected(&mut self) -> Result<bool> {
        let connected = self.is_server_connected();
        if !connected {
            self.reset_state();
        }
        Ok(connected)
    }

    async fn primary_services(&mut self) -> Result<js_sys::Array<BluetoothRemoteGattService>> {
        self.ensure_connected()?;
        let server = self.server.as_ref().ok_or(BleError::NotConnected)?;
        let services = JsFuture::from(server.get_primary_services()).await;
        self.ensure_connected()?;
        services.map_err(map_js_error)
    }

    pub async fn services(&mut self) -> Result<Vec<Uuid>> {
        self.primary_services()
            .await?
            .iter()
            .map(|s| parse_uuid(s.uuid()))
            .collect()
    }

    pub async fn characteristics(&mut self) -> Result<Vec<CharacteristicInfo>> {
        let mut result = vec![];
        for service in self.primary_services().await?.iter() {
            let id = parse_uuid(service.uuid())?;
            let chars = JsFuture::from(service.get_characteristics()).await;
            self.ensure_connected()?;
            let chars = chars.map_err(map_js_error)?;
            for ch in chars.iter() {
                let props = ch.properties();
                result.push(CharacteristicInfo {
                    service: id,
                    characteristic: parse_uuid(ch.uuid())?,
                    read: props.read(),
                    write: props.write(),
                    write_without_response: props.write_without_response(),
                    notify: props.notify(),
                    indicate: props.indicate(),
                });
            }
        }
        result.sort_by_key(|info| (info.service, info.characteristic));
        Ok(result)
    }

    pub fn take_notifications(&mut self) -> Result<PlatformNotificationStream> {
        if !self.is_server_connected() {
            self.reset_state();
            return Err(BleError::NotConnected);
        }
        let rx = self
            .pending_rx
            .take()
            .ok_or(BleError::NotificationsAlreadyTaken)?;
        Ok(PlatformNotificationStream { rx })
    }

    pub async fn disconnect(&mut self) -> Result<()> {
        let server = self.server.clone().or_else(|| self.device.gatt());
        self.reset_state();
        if let Some(server) = server
            && server.connected()
        {
            server.disconnect();
        }
        Ok(())
    }

    pub async fn subscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.ensure_connected()?;

        if self
            .cache
            .borrow()
            .subscriptions
            .contains_key(&(service, characteristic))
        {
            return Ok(());
        }

        let ch = self.get_or_fetch_char(service, characteristic).await?;
        let tx = self.tx.clone().ok_or(BleError::NotConnected)?;
        let closure = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            let Some(target) = event.target() else {
                return;
            };
            let Ok(ch) = target.dyn_into::<BluetoothRemoteGattCharacteristic>() else {
                return;
            };
            let Some(view) = ch.value() else {
                return;
            };
            let value = dataview_to_vec(&view);
            // Bounded non-blocking delivery: drop newest notification if consumer falls behind.
            let _ = tx.borrow_mut().try_send(Notification {
                service,
                characteristic,
                value,
            });
        });

        let listener = Listener::attach(&ch, "characteristicvaluechanged", closure)?;
        JsFuture::from(ch.start_notifications())
            .await
            .map_err(map_js_error)?;
        self.ensure_connected()?;
        self.cache
            .borrow_mut()
            .subscriptions
            .insert((service, characteristic), listener);
        Ok(())
    }

    pub async fn unsubscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.ensure_connected()?;

        let key = (service, characteristic);
        // Drop the listener before JS can emit another event, even if stopping fails.
        if self.cache.borrow_mut().subscriptions.remove(&key).is_none() {
            return Ok(());
        }
        let ch = self
            .cache
            .borrow()
            .characteristics
            .get(&key)
            .cloned()
            .ok_or(BleError::CharacteristicNotFound {
                service,
                characteristic,
            })?;
        JsFuture::from(ch.stop_notifications())
            .await
            .map_err(map_js_error)?;
        Ok(())
    }

    pub async fn write(
        &mut self,
        service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        mode: WriteMode,
    ) -> Result<()> {
        self.ensure_connected()?;

        let ch = self.get_or_fetch_char(service, characteristic).await?;
        let promise = match mode {
            WriteMode::WithResponse => ch
                .write_value_with_response_with_u8_slice(data)
                .map_err(map_js_error)?,
            WriteMode::WithoutResponse => ch
                .write_value_without_response_with_u8_slice(data)
                .map_err(map_js_error)?,
        };
        JsFuture::from(promise).await.map_err(map_js_error)?;
        Ok(())
    }

    pub async fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>> {
        self.ensure_connected()?;

        let ch = self.get_or_fetch_char(service, characteristic).await?;
        let js_val = JsFuture::from(ch.read_value())
            .await
            .map_err(map_js_error)?;
        let view: DataView = js_val
            .dyn_into()
            .map_err(|_| BleError::Backend("failed to cast DataView".into()))?;
        Ok(dataview_to_vec(&view))
    }

    fn is_server_connected(&self) -> bool {
        self.server.as_ref().is_some_and(|s| s.connected())
    }

    fn ensure_connected(&mut self) -> Result<()> {
        if !self.is_server_connected() {
            self.reset_state();
            return Err(BleError::NotConnected);
        }
        Ok(())
    }

    fn reset_state(&mut self) {
        self.disconnect_listener = None;
        self.cache.take();
        self.pending_rx = None;
        if let Some(tx) = self.tx.take() {
            tx.borrow_mut().close_channel();
        }
        self.server = None;
    }

    async fn get_or_fetch_char(
        &mut self,
        service: Uuid,
        characteristic: Uuid,
    ) -> Result<BluetoothRemoteGattCharacteristic> {
        if let Some(ch) = self
            .cache
            .borrow()
            .characteristics
            .get(&(service, characteristic))
        {
            return Ok(ch.clone());
        }

        let server = self.server.as_ref().ok_or(BleError::NotConnected)?;
        let lookup_error = |err| {
            if error_name(&err).as_deref() == Some("NotFoundError") {
                BleError::CharacteristicNotFound {
                    service,
                    characteristic,
                }
            } else {
                map_js_error(err)
            }
        };
        let svc_uuid = service.to_string();
        let js_svc = JsFuture::from(server.get_primary_service_with_str(&svc_uuid))
            .await
            .map_err(lookup_error)?;
        let gatt_svc: BluetoothRemoteGattService = js_svc
            .dyn_into()
            .map_err(|_| BleError::Backend("failed to cast BluetoothRemoteGattService".into()))?;

        let char_uuid = characteristic.to_string();
        let js_ch = JsFuture::from(gatt_svc.get_characteristic_with_str(&char_uuid))
            .await
            .map_err(lookup_error)?;
        let gatt_ch: BluetoothRemoteGattCharacteristic =
            js_ch
                .dyn_into()
                .map_err(|_| BleError::CharacteristicNotFound {
                    service,
                    characteristic,
                })?;

        self.ensure_connected()?;
        self.cache
            .borrow_mut()
            .characteristics
            .insert((service, characteristic), gatt_ch.clone());
        Ok(gatt_ch)
    }
}

impl Drop for PlatformDevice {
    fn drop(&mut self) {
        let server = self.server.take();
        self.reset_state();
        if let Some(server) = server {
            server.disconnect();
        }
    }
}

fn build_request_options(filter: &DeviceFilter) -> RequestDeviceOptions {
    let options = RequestDeviceOptions::new();

    let has_filter =
        !filter.services.is_empty() || filter.name.is_some() || filter.name_prefix.is_some();

    if has_filter {
        let scan_filter = BluetoothLeScanFilterInit::new();
        if !filter.services.is_empty() {
            let services: Vec<JsString> = filter
                .services
                .iter()
                .map(|id| id.to_string().into())
                .collect();
            scan_filter.set_services(&services);
        }
        if let Some(ref name) = filter.name {
            scan_filter.set_name(name);
        }
        if let Some(ref prefix) = filter.name_prefix {
            scan_filter.set_name_prefix(prefix);
        }
        options.set_filters(&[scan_filter]);
    } else {
        options.set_accept_all_devices(true);
    }

    let opt_services: Vec<JsString> = filter
        .optional_services
        .iter()
        .map(|id| id.to_string().into())
        .collect();
    if !opt_services.is_empty() {
        options.set_optional_services(&opt_services);
    }

    options
}

fn dataview_to_vec(view: &DataView) -> Vec<u8> {
    let array = Uint8Array::new_with_byte_offset_and_length(
        &view.buffer(),
        view.byte_offset() as u32,
        view.byte_length() as u32,
    );
    array.to_vec()
}

fn error_name(err: &JsValue) -> Option<String> {
    js_sys::Reflect::get(err, &JsValue::from_str("name"))
        .ok()?
        .as_string()
}

fn parse_uuid(s: String) -> Result<Uuid> {
    Uuid::parse_str(&s).map_err(|e| BleError::Backend(e.to_string()))
}

fn map_js_error(err: JsValue) -> BleError {
    let msg = err
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(&err, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
        })
        .unwrap_or_else(|| format!("{err:?}"));

    match error_name(&err).as_deref() {
        Some("SecurityError" | "NotAllowedError") => BleError::PermissionDenied,
        Some("TimeoutError") => BleError::Timeout,
        Some("NotSupportedError") => BleError::Unsupported("Web Bluetooth operation"),
        _ => BleError::Backend(msg),
    }
}
