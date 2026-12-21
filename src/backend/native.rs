use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use btleplug::api::{
    Central, CentralEvent, Characteristic, Manager as _, Peripheral as _, PeripheralProperties,
    ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral, PeripheralId};
use futures::future::BoxFuture;
use futures::stream::{Stream, StreamExt};
use uuid::Uuid;

use crate::error::{BleError, Result};
use crate::types::{DeviceFilter, Notification, WriteMode};

const DEFAULT_SCAN_TIMEOUT: Duration = Duration::from_secs(15);

// Maximum retained burst in btleplug 0.13.7. Bound the snapshot even if
// the producer is still sending when the caller explicitly disconnects.
const MAX_DRAIN: usize = 256;

type RawNotificationStream = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;
// A stream from btleplug can survive a reconnect. Both the device and the
// reader can seal it. The short lock protects polling only, never an await.
struct Feed {
    live: Option<(RawNotificationStream, BoxFuture<'static, ()>)>,
    remaining: VecDeque<ValueNotification>,
    reader: Option<Waker>,
}

impl Feed {
    fn new(raw: RawNotificationStream, disconnected: BoxFuture<'static, ()>) -> Self {
        Self {
            live: Some((raw, disconnected)),
            remaining: VecDeque::new(),
            reader: None,
        }
    }

    fn close(&mut self) {
        if let Some((mut raw, _)) = self.live.take() {
            // Snapshot only immediately ready items before allowing a reconnect.
            let mut cx = Context::from_waker(Waker::noop());
            while self.remaining.len() < MAX_DRAIN {
                // A Tokio cooperative yield does not mean the queue is empty.
                let mut next = tokio::task::unconstrained(raw.next());
                let Poll::Ready(Some(item)) = Pin::new(&mut next).poll(&mut cx) else {
                    break;
                };
                self.remaining.push_back(item);
            }
            if let Some(waker) = self.reader.take() {
                waker.wake();
            }
        }
    }

    fn is_live(&mut self) -> bool {
        let Some((_, disconnected)) = &mut self.live else {
            return false;
        };
        // A synchronous take_notifications() must not replace a waiting reader's waker.
        let mut cx = Context::from_waker(self.reader.as_ref().unwrap_or(Waker::noop()));
        if disconnected.as_mut().poll(&mut cx).is_ready() {
            self.close();
            return false;
        }
        true
    }

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<ValueNotification>> {
        self.reader = Some(cx.waker().clone());
        if !self.is_live() {
            self.reader = None;
            return Poll::Ready(self.remaining.pop_front());
        }
        let result = self.live.as_mut().unwrap().0.as_mut().poll_next(cx);
        if result.is_ready() {
            self.reader = None;
        }
        if matches!(result, Poll::Ready(None)) {
            self.live = None;
        }
        result
    }
}

pub(crate) struct PlatformNotificationStream(Arc<Mutex<Feed>>);

impl PlatformNotificationStream {
    pub async fn next(&mut self) -> Option<Notification> {
        let item = std::future::poll_fn(|cx| self.0.lock().unwrap().poll_next(cx)).await?;
        Some(Notification {
            service: item.service_uuid,
            characteristic: item.uuid,
            value: item.value,
        })
    }
}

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

    pub async fn request(filter: DeviceFilter) -> Result<Self> {
        Self::request_with_timeout(filter, DEFAULT_SCAN_TIMEOUT).await
    }

    pub async fn request_with_timeout(filter: DeviceFilter, timeout: Duration) -> Result<Self> {
        let adapter = acquire_adapter().await?;
        let mut events = adapter.events().await.map_err(backend_error)?;

        let scan = Scan::start(&adapter, &filter).await?;

        let scan_future = async {
            while let Some(event) = events.next().await {
                let id = match event {
                    CentralEvent::DeviceDiscovered(id) | CentralEvent::DeviceUpdated(id) => id,
                    _ => continue,
                };

                let Ok(peripheral) = adapter.peripheral(&id).await else {
                    continue;
                };
                let Ok(Some(props)) = peripheral.properties().await else {
                    continue;
                };

                if matches_filter(&props, &filter) {
                    return Ok(Self::from_peripheral(
                        adapter.clone(),
                        peripheral,
                        id,
                        props.local_name,
                    ));
                }
            }
            Err(BleError::DeviceNotFound)
        };

        request_during_scan(timeout, scan_future, scan.stop()).await
    }

    pub fn id(&self) -> String {
        self.id.clone()
    }

    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }

    pub async fn connect(&mut self) -> Result<()> {
        if self.session.is_live()
            && self
                .peripheral
                .is_connected()
                .await
                .map_err(backend_error)?
        {
            return Ok(());
        }

        self.session.reset();

        let mut events = self.adapter.events().await.map_err(backend_error)?;

        if let Err(e) = self.peripheral.connect().await {
            return Err(BleError::Backend(e.to_string()));
        }

        if let Err(e) = self.peripheral.discover_services().await {
            let _ = self.peripheral.disconnect().await;
            return Err(BleError::Backend(e.to_string()));
        }

        let stream = match self.peripheral.notifications().await {
            Ok(s) => s,
            Err(e) => {
                let _ = self.peripheral.disconnect().await;
                return Err(BleError::Backend(e.to_string()));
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
            .finish_gatt(result, self.peripheral.is_connected())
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
            .finish_gatt(result, self.peripheral.is_connected())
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
            .finish_gatt(result, self.peripheral.is_connected())
            .await
    }

    pub async fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>> {
        self.ensure_connected().await?;
        let ch = self.session.lookup_char(service, characteristic)?;
        let result = self.peripheral.read(ch).await;
        self.session
            .finish_gatt(result, self.peripheral.is_connected())
            .await
    }

    async fn ensure_connected(&mut self) -> Result<()> {
        if !self.session.is_live()
            || !self
                .peripheral
                .is_connected()
                .await
                .map_err(backend_error)?
        {
            self.session.reset();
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
    // Some adapters already stopped scanning. Cleanup must not replace the search outcome.
    let _ = stop.await;
    result
}

impl Session {
    async fn finish_gatt<T>(
        &mut self,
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

fn backend_error(e: btleplug::Error) -> BleError {
    BleError::Backend(e.to_string())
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
        let result = self.0.as_ref().unwrap().stop_scan().await;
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
    use crate::uuid16;
    use futures::{
        FutureExt,
        channel::{mpsc, oneshot},
        stream,
    };

    fn item(n: u8) -> ValueNotification {
        ValueNotification {
            service_uuid: uuid16(n.into()),
            uuid: uuid16(42),
            value: vec![n],
        }
    }

    fn connection() -> (
        mpsc::UnboundedSender<ValueNotification>,
        oneshot::Sender<()>,
        PlatformNotificationStream,
    ) {
        let (tx, rx) = mpsc::unbounded();
        let (trigger, disconnected) = oneshot::channel();
        let feed = Feed::new(
            rx.boxed(),
            Box::pin(async move { disconnected.await.unwrap() }),
        );
        (
            tx,
            trigger,
            PlatformNotificationStream(Arc::new(Mutex::new(feed))),
        )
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
        let failure = || Err::<(), _>(btleplug::Error::UnexpectedCallback);
        let result = session.finish_gatt(failure(), async { Ok(true) }).await;
        assert!(matches!(result, Err(BleError::Backend(_))));
        assert!(session.is_live());
        assert!(session.subscriptions.contains(&key));
        assert!(session.characteristics.contains_key(&key));

        tx.unbounded_send(item(1)).unwrap();
        let result = session.finish_gatt(failure(), async { Ok(false) }).await;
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
            .finish_gatt::<()>(Err(btleplug::Error::UnexpectedCallback), async { Ok(true) })
            .await;
        assert!(matches!(result, Err(BleError::NotConnected)));
        assert!(session.pending_notifications.is_none());
        assert!(session.feed.is_none());
    }

    #[tokio::test]
    async fn passive_disconnect_drains_then_permanently_detaches() {
        let (tx, trigger, mut reader) = connection();
        tx.unbounded_send(item(1)).unwrap();
        tx.unbounded_send(item(2)).unwrap();
        trigger.send(()).unwrap();
        for n in [1, 2] {
            let notification = reader.next().await.unwrap();
            assert_eq!(notification.service, uuid16(n));
            assert_eq!(notification.characteristic, uuid16(42));
        }
        assert!(tx.unbounded_send(item(3)).is_err());
        assert_eq!(reader.next().await, None);
        assert_eq!(reader.next().await, None);
    }

    #[tokio::test]
    async fn explicit_close_seals_unpolled_reader_before_reconnect() {
        let (tx, _trigger, mut old) = connection();
        tx.unbounded_send(item(1)).unwrap();
        old.0.lock().unwrap().close();
        let (new_tx, _other_trigger, mut new) = connection();
        new_tx.unbounded_send(item(2)).unwrap();
        assert!(tx.unbounded_send(item(2)).is_err());
        assert_eq!(old.next().await.unwrap().value, [1]);
        assert_eq!(old.next().await, None);
        assert_eq!(new.next().await.unwrap().value, [2]);
    }

    #[tokio::test]
    async fn cancellation_does_not_consume_the_next_item() {
        let (tx, _trigger, mut reader) = connection();
        assert!(reader.next().now_or_never().is_none());
        tx.unbounded_send(item(9)).unwrap();
        assert_eq!(reader.next().await.unwrap().value, [9]);
    }

    #[tokio::test]
    async fn disconnect_wakes_idle_reader_even_with_open_producer() {
        let (_tx, trigger, mut reader) = connection();
        let shared = reader.0.clone();
        let task = tokio::spawn(async move { reader.next().await });
        tokio::task::yield_now().await;
        assert!(shared.lock().unwrap().is_live());
        trigger.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap(),
            None
        );
    }

    #[test]
    fn closure_is_bounded_even_for_continuously_ready_input() {
        let mut feed = Feed::new(
            stream::repeat(item(1)).boxed(),
            Box::pin(std::future::pending()),
        );
        feed.close();
        assert_eq!(feed.remaining.len(), MAX_DRAIN);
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
