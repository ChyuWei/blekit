#![cfg(target_arch = "wasm32")]
use blekit::*;
use futures::FutureExt;
use wasm_bindgen::prelude::*;
#[wasm_bindgen]
extern "C" {
    fn emit(n: u32);
    fn lose();
    fn mode(s: &str);
}
#[wasm_bindgen]
pub async fn run() -> std::result::Result<(), JsValue> {
    let (svc, c) = (uuid16(1), uuid16(2));
    let request = || {
        BleDevice::request(
            DeviceFilter::new()
                .with_service(svc)
                .with_optional_service(c)
                .with_name_prefix("ABC"),
        )
    };
    mode("cancel");
    assert!(matches!(request().await, Err(BleError::PermissionDenied)));
    mode("ok");
    let mut dev = request().await.unwrap();
    assert!(!dev.is_connected().await.unwrap());
    assert!(matches!(dev.services().await, Err(BleError::NotConnected)));
    assert!(matches!(
        dev.take_notifications(),
        Err(BleError::NotConnected)
    ));
    mode("pending");
    assert!(dev.connect().now_or_never().is_none());
    for scenario in ["lose-services", "lose-chars", "lose-chars-error"] {
        mode("ok");
        dev.connect().await.unwrap();
        let mut notifications = dev.take_notifications().unwrap();
        mode(scenario);
        assert!(matches!(
            dev.characteristics().await,
            Err(BleError::NotConnected)
        ));
        assert_eq!(notifications.next().await, None);
    }
    mode("ok");
    dev.connect().await.unwrap();
    assert!(dev.is_connected().await.unwrap());
    assert_eq!(dev.services().await.unwrap(), [svc, uuid16(3)]);
    let expected = |service| CharacteristicInfo {
        service,
        characteristic: c,
        read: true,
        write: false,
        write_without_response: true,
        notify: true,
        indicate: false,
    };
    assert_eq!(
        dev.characteristics().await.unwrap(),
        [expected(svc), expected(uuid16(3))]
    );
    let mut rx = dev.take_notifications().unwrap();
    dev.connect().await.unwrap();
    assert!(matches!(
        dev.take_notifications(),
        Err(BleError::NotificationsAlreadyTaken)
    ));
    assert!(matches!(
        dev.read(svc, uuid16(3)).await,
        Err(BleError::CharacteristicNotFound { .. })
    ));
    mode("timeout");
    assert!(matches!(dev.read(svc, c).await, Err(BleError::Timeout)));
    mode("unsupported");
    assert!(matches!(
        dev.read(svc, c).await,
        Err(BleError::Unsupported(_))
    ));
    mode("ok");
    assert_eq!(dev.read(svc, c).await.unwrap(), vec![10, 20]);
    mode("pending");
    assert!(dev.subscribe(svc, c).now_or_never().is_none());
    mode("ok");
    for _ in 0..2 {
        dev.subscribe(svc, c).await.unwrap();
    }
    for w in [WriteMode::WithResponse, WriteMode::WithoutResponse] {
        dev.write(svc, c, &[4, 5], w).await.unwrap();
    }
    for i in 0..140 {
        emit(i);
    }
    lose();
    assert!(!dev.is_connected().await.unwrap());
    assert!(matches!(
        dev.take_notifications(),
        Err(BleError::NotConnected)
    ));
    dev.connect().await.unwrap();
    let mut second = dev.take_notifications().unwrap();
    dev.subscribe(svc, c).await.unwrap();
    emit(200);
    for i in 0..128 {
        assert_eq!(rx.next().await.unwrap().value, vec![i]);
    }
    assert_eq!(rx.next().await, None);
    assert_eq!(second.next().await.unwrap().value, vec![200]);
    dev.unsubscribe(svc, uuid16(3)).await.unwrap();
    mode("stop-error");
    assert!(matches!(
        dev.unsubscribe(svc, c).await,
        Err(BleError::Backend(_))
    ));
    emit(201);
    assert!(second.next().now_or_never().is_none());
    dev.unsubscribe(svc, c).await.unwrap();
    mode("ok");
    dev.subscribe(svc, c).await.unwrap();
    emit(202);
    assert_eq!(second.next().await.unwrap().value, [202]);
    dev.unsubscribe(svc, c).await.unwrap();
    dev.unsubscribe(svc, c).await.unwrap();
    emit(201);
    assert!(second.next().now_or_never().is_none());
    dev.disconnect().await.unwrap();
    assert!(!dev.is_connected().await.unwrap());
    assert_eq!(second.next().await, None);
    dev.connect().await.unwrap();
    let mut last = dev.take_notifications().unwrap();
    drop(dev);
    assert_eq!(last.next().await, None);
    Ok(())
}
