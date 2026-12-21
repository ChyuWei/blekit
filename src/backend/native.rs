use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::feed::{Feed, PlatformNotificationStream};
use btleplug::api::{
    Central, CentralEvent, Characteristic, Manager as _, Peripheral as _, PeripheralProperties,
    ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral, PeripheralId};
use futures::StreamExt;
use uuid::Uuid;

use crate::error::{BleError, Result};
use crate::types::{CharacteristicInfo, DeviceFilter, WriteMode};

const DEFAULT_SCAN_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct PlatformDevice {
    adapter: Adapter,
    peripheral: Peripheral,
    peripheral_id: PeripheralId,
    id: String,
    name: Option<String>,
    session: Session,
}

#[derive(Default)]
struct Session {
    feed: Option<Arc<Mutex<Feed>>>,
    subscriptions: HashSet<(Uuid, Uuid)>,
    characteristics: HashMap<(Uuid, Uuid), Characteristic>,
    pending_notifications: Option<PlatformNotificationStream>,
}

impl PlatformDevice {
    pub(crate) fn from_peripheral(
        adapter: Adapter,
        peripheral: Peripheral,
        peripheral_id: PeripheralId,
        name: Option<String>,
    ) -> Self {
        let id = peripheral_id.to_string();
        Self {
            adapter,
            peripheral,
            peripheral_id,
            id,
            name,
            session: Session::default(),
        }
    }

    pub async fn from_id(id: &str) -> Result<Self> {
        let (adapter, peripheral) = super::known::retrieve(id).await?;
        let name = peripheral
            .properties()
            .await
            .map_err(backend_error)?
            .and_then(|p| p.local_name);
        let id = peripheral.id();
        Ok(Self::from_peripheral(adapter, peripheral, id, name))
    }

    pub async fn request(filter: DeviceFilter) -> Result<Self> {
        Self::request_with_timeout(filter, DEFAULT_SCAN_TIMEOUT).await
    }

    pub async fn request_with_timeout(filter: DeviceFilter, timeout: Duration) -> Result<Self> {
        let crate::scanner::AdvertisementStream { scan, mut updates } =
            crate::BleScanner::advertisements(filter).await?;
        let search = async {
            updates
                .next()
                .await
                .ok_or(BleError::DeviceNotFound)?
                .map(crate::ScannedDevice::into_platform)
        };
        request_during_scan(timeout, search, scan.stop()).await
    }

    pub fn id(&self) -> String {
        self.id.clone()
    }

    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }

    pub async fn connect(&mut self) -> Result<()> {
        if self.is_connected().await? {
            return Ok(());
        }

        let mut events = self.adapter.events().await.map_err(backend_error)?;

        if let Err(e) = self.peripheral.connect().await {
            return Err(backend_error(e));
        }

        if let Err(e) = self.peripheral.discover_services().await {
            let _ = self.peripheral.disconnect().await;
            return Err(backend_error(e));
        }

        let stream = match self.peripheral.notifications().await {
            Ok(s) => s,
            Err(e) => {
                let _ = self.peripheral.disconnect().await;
                return Err(backend_error(e));
            }
        };

        let id = self.peripheral_id.clone();
        let disconnected = Box::pin(async move {
            while let Some(event) = events.next().await {
                if matches!(event, CentralEvent::DeviceDisconnected(device) if device == id) {
                    break;
                }
            }
        });
        let mut feed = Feed::new(stream, disconnected);
        if !feed.is_live() {
            let _ = self.peripheral.disconnect().await;
            return Err(BleError::NotConnected);
        }
        for ch in self.peripheral.characteristics() {
            self.session
                .characteristics
                .insert((ch.service_uuid, ch.uuid), ch);
        }
        let feed = Arc::new(Mutex::new(feed));
        self.session.pending_notifications = Some(PlatformNotificationStream(feed.clone()));
        self.session.feed = Some(feed);
        Ok(())
    }

    pub async fn characteristics(&mut self) -> Result<Vec<CharacteristicInfo>> {
        use btleplug::api::CharPropFlags as Flags;
        self.ensure_connected().await?;
        let mut result: Vec<_> = self
            .session
            .characteristics
            .values()
            .map(|ch| CharacteristicInfo {
                service: ch.service_uuid,
                characteristic: ch.uuid,
                read: ch.properties.contains(Flags::READ),
                write: ch.properties.contains(Flags::WRITE),
                write_without_response: ch.properties.contains(Flags::WRITE_WITHOUT_RESPONSE),
                notify: ch.properties.contains(Flags::NOTIFY),
                indicate: ch.properties.contains(Flags::INDICATE),
            })
            .collect();
        result.sort_by_key(|info| (info.service, info.characteristic));
        Ok(result)
    }

    pub fn take_notifications(&mut self) -> Result<PlatformNotificationStream> {
        if !self.session.is_live() {
            self.session.reset();
            return Err(BleError::NotConnected);
        }
        self.session
            .pending_notifications
            .take()
            .ok_or(BleError::NotificationsAlreadyTaken)
    }

    pub async fn disconnect(&mut self) -> Result<()> {
        self.session.reset();
        if self.peripheral.is_connected().await.unwrap_or(true) {
            self.peripheral.disconnect().await.map_err(backend_error)?;
        }
        Ok(())
    }

    pub async fn subscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.ensure_connected().await?;
        let ch = self.session.lookup_char(service, characteristic)?;
        if self
            .session
            .subscriptions
            .contains(&(service, characteristic))
        {
            return Ok(());
        }
        let result = self.peripheral.subscribe(ch).await;
        self.session
            .finish_gatt(
                (service, characteristic),
                result,
                self.peripheral.is_connected(),
            )
            .await?;
        self.session.subscriptions.insert((service, characteristic));
        Ok(())
    }

    pub async fn unsubscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<()> {
        self.ensure_connected().await?;
        if !self
            .session
            .subscriptions
            .contains(&(service, characteristic))
        {
            return Ok(());
        }
        let ch = self.session.lookup_char(service, characteristic)?;
        let result = self.peripheral.unsubscribe(ch).await;
        self.session
            .finish_gatt(
                (service, characteristic),
                result,
                self.peripheral.is_connected(),
            )
            .await?;
        self.session
            .subscriptions
            .remove(&(service, characteristic));
        Ok(())
    }

    pub async fn write(
        &mut self,
        service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        mode: WriteMode,
    ) -> Result<()> {
        self.ensure_connected().await?;
        let ch = self.session.lookup_char(service, characteristic)?;
        let write_type = match mode {
            WriteMode::WithResponse => WriteType::WithResponse,
            WriteMode::WithoutResponse => WriteType::WithoutResponse,
        };
        let result = self.peripheral.write(ch, data, write_type).await;
        self.session
            .finish_gatt(
                (service, characteristic),
                result,
                self.peripheral.is_connected(),
            )
            .await
    }

    pub async fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>> {
        self.ensure_connected().await?;
        let ch = self.session.lookup_char(service, characteristic)?;
        let result = self.peripheral.read(ch).await;
        self.session
            .finish_gatt(
                (service, characteristic),
                result,
                self.peripheral.is_connected(),
            )
            .await
    }

    pub async fn is_connected(&mut self) -> Result<bool> {
        self.session
            .check_link(self.peripheral.is_connected())
            .await
    }

    pub async fn services(&mut self) -> Result<Vec<Uuid>> {
        self.ensure_connected().await?;
        Ok(self
            .peripheral
            .services()
            .into_iter()
            .filter(|s| s.primary)
            .map(|s| s.uuid)
            .collect())
    }

    async fn ensure_connected(&mut self) -> Result<()> {
        if !self.is_connected().await? {
            return Err(BleError::NotConnected);
        }
        Ok(())
    }
}

async fn request_during_scan<T>(
    timeout: Duration,
    search: impl Future<Output = Result<T>>,
    stop: impl Future<Output = Result<()>>,
) -> Result<T> {
    let result = tokio::time::timeout(timeout, search)
        .await
        .unwrap_or(Err(BleError::DeviceNotFound));
    finish_scan(result, stop).await
}

pub(crate) async fn finish_scan<T>(
    result: Result<T>,
    stop: impl Future<Output = Result<()>>,
) -> Result<T> {
    // Some adapters already stopped scanning. Cleanup must not replace the search outcome.
    let _ = stop.await;
    result
}

impl Session {
    async fn check_link(
        &mut self,
        probe: impl Future<Output = btleplug::Result<bool>>,
    ) -> Result<bool> {
        if self.is_live() {
            let status = probe.await;
            // A disconnect event can arrive while the OS query is pending.
            if self.is_live() {
                match status {
                    Ok(true) => return Ok(true),
                    Ok(false) | Err(btleplug::Error::NotConnected) => {}
                    Err(err) => return Err(backend_error(err)),
                }
            }
        }
        self.reset();
        Ok(false)
    }

    async fn finish_gatt<T>(
        &mut self,
        (service, characteristic): (Uuid, Uuid),
        result: btleplug::Result<T>,
        connected: impl Future<Output = btleplug::Result<bool>>,
    ) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(err) => {
                if matches!(err, btleplug::Error::NotConnected)
                    || !self.is_live()
                    || !connected.await.unwrap_or(false)
                {
                    self.reset();
                    return Err(BleError::NotConnected);
                }
                if matches!(err, btleplug::Error::NoSuchCharacteristic) {
                    return Err(BleError::CharacteristicNotFound {
                        service,
                        characteristic,
                    });
                }
                Err(backend_error(err))
            }
        }
    }

    fn reset(&mut self) {
        if let Some(feed) = self.feed.take() {
            feed.lock().unwrap().close();
        }
        self.subscriptions.clear();
        self.pending_notifications = None;
        self.characteristics.clear();
    }

    fn is_live(&self) -> bool {
        self.feed
            .as_ref()
            .is_some_and(|feed| feed.lock().unwrap().is_live())
    }

    fn lookup_char(&self, service: Uuid, characteristic: Uuid) -> Result<&Characteristic> {
        self.characteristics.get(&(service, characteristic)).ok_or(
            BleError::CharacteristicNotFound {
                service,
                characteristic,
            },
        )
    }
}

pub(crate) fn backend_error(e: btleplug::Error) -> BleError {
    use btleplug::Error;
    match e {
        Error::PermissionDenied => BleError::PermissionDenied,
        Error::DeviceNotFound => BleError::DeviceNotFound,
        Error::NotConnected => BleError::NotConnected,
        Error::NoAdapterAvailable => BleError::NoAdapter,
        Error::TimedOut(_) => BleError::Timeout,
        Error::NotSupported(_) => BleError::Unsupported("native BLE operation"),
        Error::InvalidBDAddr(_) => BleError::InvalidDeviceId,
        other => BleError::Backend(other.to_string()),
    }
}

// Both discovery paths own their scan until stop_scan completes. Cancellation
// drops the guard, so schedule best-effort cleanup on the current runtime.
pub(crate) struct Scan(Option<Adapter>);

impl Scan {
    pub(crate) async fn start(adapter: &Adapter, filter: &DeviceFilter) -> Result<Self> {
        let mut scan = Self(Some(adapter.clone()));
        let options = ScanFilter {
            services: filter.services.clone(),
        };
        if let Err(err) = adapter.start_scan(options).await {
            scan.0 = None;
            return Err(backend_error(err));
        }
        Ok(scan)
    }

    pub(crate) async fn stop(mut self) -> Result<()> {
        // Keep the adapter in the guard so Drop can retry if this await is cancelled.
        let Some(adapter) = self.0.as_ref() else {
            return Ok(());
        };
        let result = adapter.stop_scan().await;
        self.0 = None;
        result.map_err(backend_error)
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        if let Some(adapter) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = adapter.stop_scan().await;
            });
        }
    }
}

pub(crate) async fn acquire_adapter() -> Result<Adapter> {
    let manager = Manager::new().await.map_err(backend_error)?;
    let adapters = manager.adapters().await.map_err(backend_error)?;
    adapters.into_iter().next().ok_or(BleError::NoAdapter)
}

pub(crate) fn matches_filter(props: &PeripheralProperties, filter: &DeviceFilter) -> bool {
    if !filter.services.is_empty() {
        let has_all_services = filter
            .services
            .iter()
            .all(|svc| props.services.contains(svc));
        if !has_all_services {
            return false;
        }
    }

    if let Some(ref target_name) = filter.name {
        let matches = props.local_name.as_deref() == Some(target_name.as_str());
        if !matches {
            return false;
        }
    }

    if let Some(ref prefix) = filter.name_prefix {
        let matches = props
            .local_name
            .as_deref()
            .is_some_and(|n| n.starts_with(prefix.as_str()));
        if !matches {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::feed::tests::{connection, item};
    use crate::uuid16;

    #[tokio::test]
    async fn link_query_distinguishes_backend_failure_from_disconnect() {
        let (_tx, trigger, reader) = connection();
        let mut session = Session::default();
        assert!(
            !session
                .check_link(async { panic!("no session") })
                .await
                .unwrap()
        );
        session.feed = Some(reader.0.clone());
        session.pending_notifications = Some(reader);
        assert!(session.check_link(async { Ok(true) }).await.unwrap());
        assert!(matches!(
            session
                .check_link(async { Err(btleplug::Error::PermissionDenied) })
                .await,
            Err(BleError::PermissionDenied)
        ));
        assert!(session.is_live());
        assert!(
            !session
                .check_link(async {
                    trigger.send(()).unwrap();
                    Ok(true)
                })
                .await
                .unwrap()
        );
        assert!(session.pending_notifications.is_none());
        assert!(session.feed.is_none());
    }

    #[tokio::test]
    async fn link_loss_drains_pending_notifications() {
        for status in [Ok(false), Err(btleplug::Error::NotConnected)] {
            let (tx, _trigger, mut reader) = connection();
            let mut session = Session {
                feed: Some(reader.0.clone()),
                ..Session::default()
            };
            tx.unbounded_send(item(7)).unwrap();
            assert!(!session.check_link(async { status }).await.unwrap());
            assert_eq!(reader.next().await.unwrap().value, [7]);
            assert_eq!(reader.next().await, None);
        }
    }

    #[test]
    fn maps_native_errors_without_parsing_messages() {
        use btleplug::Error;
        assert!(matches!(
            backend_error(Error::TimedOut(Duration::ZERO)),
            BleError::Timeout
        ));
        assert!(matches!(
            backend_error(Error::PermissionDenied),
            BleError::PermissionDenied
        ));
        assert!(matches!(
            backend_error(Error::NoAdapterAvailable),
            BleError::NoAdapter
        ));
        assert!(matches!(
            backend_error(Error::DeviceNotFound),
            BleError::DeviceNotFound
        ));
        assert!(matches!(
            backend_error(Error::NotConnected),
            BleError::NotConnected
        ));
        assert!(matches!(
            backend_error(Error::NotSupported(String::new())),
            BleError::Unsupported(_)
        ));
    }

    #[tokio::test]
    async fn invalid_id_fails_before_opening_adapter() {
        assert!(matches!(
            crate::BleDevice::from_id("").await,
            Err(BleError::InvalidDeviceId)
        ));
    }

    #[tokio::test]
    async fn snapshot_survives_failed_cleanup() {
        let result = finish_scan(Ok(vec![1, 2]), async { Err(BleError::NoAdapter) }).await;
        assert_eq!(result.unwrap(), vec![1, 2]);
        let result = finish_scan::<()>(Err(BleError::PermissionDenied), async {
            Err(BleError::NoAdapter)
        })
        .await;
        assert!(matches!(result, Err(BleError::PermissionDenied)));
    }

    #[tokio::test]
    async fn stop_error_preserves_device_and_not_found_outcomes() {
        let mut stops = 0;
        for outcome in [Ok(42), Err(BleError::DeviceNotFound)] {
            let found = outcome.is_ok();
            let result = request_during_scan(Duration::from_secs(1), async { outcome }, async {
                stops += 1;
                Err(BleError::Backend("already stopped".into()))
            })
            .await;
            if found {
                assert_eq!(result.unwrap(), 42);
            } else {
                assert!(matches!(result, Err(BleError::DeviceNotFound)));
            }
        }
        assert_eq!(stops, 2);
    }

    #[tokio::test]
    async fn scan_timeout_still_stops_and_preserves_not_found() {
        let mut stopped = false;
        let result = request_during_scan::<()>(Duration::ZERO, std::future::pending(), async {
            stopped = true;
            Err(BleError::Backend("already stopped".into()))
        })
        .await;
        assert!(stopped);
        assert!(matches!(result, Err(BleError::DeviceNotFound)));
    }

    #[tokio::test]
    async fn gatt_error_clears_session_only_on_link_loss() {
        let (tx, _trigger, mut reader) = connection();
        let key = (uuid16(1), uuid16(42));
        let mut session = Session {
            feed: Some(reader.0.clone()),
            ..Session::default()
        };
        session.subscriptions.insert(key);
        session.characteristics.insert(
            key,
            Characteristic {
                service_uuid: key.0,
                uuid: key.1,
                properties: btleplug::api::CharPropFlags::NOTIFY,
                descriptors: Default::default(),
            },
        );
        let missing = session
            .finish_gatt::<()>(key, Err(btleplug::Error::NoSuchCharacteristic), async {
                Ok(true)
            })
            .await;
        assert!(
            matches!(missing,Err(BleError::CharacteristicNotFound{service,characteristic}) if (service,characteristic)==key)
        );
        let failure = || Err::<(), _>(btleplug::Error::UnexpectedCallback);
        let result = session
            .finish_gatt(key, failure(), async { Ok(true) })
            .await;
        assert!(matches!(result, Err(BleError::Backend(_))));
        assert!(session.is_live());
        assert!(session.subscriptions.contains(&key));
        assert!(session.characteristics.contains_key(&key));

        tx.unbounded_send(item(1)).unwrap();
        let result = session
            .finish_gatt(key, failure(), async { Ok(false) })
            .await;
        assert!(matches!(result, Err(BleError::NotConnected)));
        assert!(session.feed.is_none());
        assert!(session.subscriptions.is_empty());
        assert!(session.characteristics.is_empty());
        assert_eq!(reader.next().await.unwrap().value, [1]);
        assert_eq!(reader.next().await, None);
    }

    #[tokio::test]
    async fn disconnect_event_overrides_stale_link_status_after_gatt_failure() {
        let (_tx, trigger, reader) = connection();
        let mut session = Session {
            feed: Some(reader.0.clone()),
            pending_notifications: Some(reader),
            ..Session::default()
        };
        trigger.send(()).unwrap();
        let result = session
            .finish_gatt::<()>(
                (uuid16(1), uuid16(42)),
                Err(btleplug::Error::UnexpectedCallback),
                async { Ok(true) },
            )
            .await;
        assert!(matches!(result, Err(BleError::NotConnected)));
        assert!(session.pending_notifications.is_none());
        assert!(session.feed.is_none());
    }

    #[test]
    fn filters_require_all_fields_and_ignore_optional_services() {
        let mut props = PeripheralProperties::default();
        let filter = DeviceFilter::new().with_optional_service(uuid16(9));
        assert!(matches_filter(&props, &filter));
        let filter = filter
            .with_service(uuid16(1))
            .with_service(uuid16(2))
            .with_name("Keep S3")
            .with_name_prefix("Keep");
        props.services.push(uuid16(1));
        props.local_name = Some("Keep S3".into());
        assert!(!matches_filter(&props, &filter));
        props.services.push(uuid16(2));
        assert!(matches_filter(&props, &filter));
        assert!(!matches_filter(
            &props,
            &filter.clone().with_name_prefix("keep")
        ));
        assert!(!matches_filter(&props, &filter.with_name("Keep s3")));
    }
}
