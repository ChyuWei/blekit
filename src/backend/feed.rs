//! Connection-scoped notification buffering and disconnect handling.
use crate::Notification;
use btleplug::api::ValueNotification;
use futures::{
    future::BoxFuture,
    stream::{Stream, StreamExt},
};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

// Maximum retained burst in btleplug 0.13.7. Bound the snapshot even if
// the producer is still sending when the caller explicitly disconnects.
const MAX_DRAIN: usize = 256;

type RawNotificationStream = Pin<Box<dyn Stream<Item = ValueNotification> + Send>>;
// A stream from btleplug can survive a reconnect. Both the device and the
// reader can seal it. The short lock protects polling only, never an await.
pub(super) struct Feed {
    live: Option<(RawNotificationStream, BoxFuture<'static, ()>)>,
    remaining: VecDeque<ValueNotification>,
    reader: Option<Waker>,
}

impl Feed {
    pub(super) fn new(raw: RawNotificationStream, disconnected: BoxFuture<'static, ()>) -> Self {
        Self {
            live: Some((raw, disconnected)),
            remaining: VecDeque::new(),
            reader: None,
        }
    }

    pub(super) fn close(&mut self) {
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

    pub(super) fn is_live(&mut self) -> bool {
        self.check_disconnect();
        self.live.is_some()
    }

    fn check_disconnect(&mut self) {
        let Some((_, disconnected)) = &mut self.live else {
            return;
        };
        // A synchronous take_notifications() must not replace a waiting reader's waker.
        let mut cx = Context::from_waker(self.reader.as_ref().unwrap_or(Waker::noop()));
        if disconnected.as_mut().poll(&mut cx).is_ready() {
            self.close();
        }
    }

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<ValueNotification>> {
        self.reader = Some(cx.waker().clone());
        self.check_disconnect();
        let Some((raw, _)) = &mut self.live else {
            self.reader = None;
            return Poll::Ready(self.remaining.pop_front());
        };
        let result = raw.as_mut().poll_next(cx);
        if result.is_ready() {
            self.reader = None;
        }
        if matches!(result, Poll::Ready(None)) {
            self.live = None;
        }
        result
    }
}

pub(crate) struct PlatformNotificationStream(pub(super) Arc<Mutex<Feed>>);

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

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::uuid16;
    use futures::{
        FutureExt,
        channel::{mpsc, oneshot},
        stream,
    };
    use std::time::Duration;

    pub(in crate::backend) fn item(n: u8) -> ValueNotification {
        ValueNotification {
            service_uuid: uuid16(n.into()),
            uuid: uuid16(42),
            value: vec![n],
        }
    }

    pub(in crate::backend) fn connection() -> (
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
}
