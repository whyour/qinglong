use super::*;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::json;
use tokio::time::timeout;

fn fixture(path: &std::path::Path) -> Hub {
    Hub {
        sessions: Sessions {
            pending: Default::default(),
            db: Database {
                path: path.into(),
                slots: Arc::new(Semaphore::new(1)),
            },
            key: Arc::new(DecodingKey::from_secret(b"fixture").unwrap()),
            validation: Arc::new(Validation::new(Algorithm::HS384)),
        },
        peers: Default::default(),
        wake: Default::default(),
    }
}

fn client(name: &str) -> Arc<Peer> {
    Peer::new(
        Some(name.into()),
        Identity {
            token: "fixture".into(),
            device: "desktop",
        },
        json!({"exp": now()+60.}),
        None,
    )
}

#[tokio::test]
async fn fanout_skips_revoked_peers_and_echo_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let hub = fixture(&dir.path().join("keyv.sqlite"));
    let first = client("a");
    let second = client("b");
    let revoked = client("c");
    let mut one = first.attach().unwrap();
    let mut two = second.attach().unwrap();
    let mut third = revoked.attach().unwrap();
    hub.peers
        .lock()
        .unwrap()
        .extend([first.clone(), second, revoked.clone()]);
    revoked.close("401");
    first.enqueue("private".into());
    let event = json!({"type":"manuallyRunScript","message":"青龙\n","references":[1]});
    hub.publish(&event);
    for rx in [&mut one, &mut two, &mut third] {
        assert!(matches!(rx.next().await, Event::Open));
    }
    assert!(matches!(one.next().await,Event::Message(s) if &*s=="private"));
    for rx in [&mut one, &mut two] {
        assert!(matches!(rx.next().await,Event::Message(s) if &*s==event.to_string()));
    }
    assert!(matches!(third.next().await, Event::Close("401")));
    assert_eq!(revoked.messages.capacity(), revoked.messages.max_capacity());
}

#[tokio::test]
async fn slow_consumer_limits_count_and_bytes_and_releases_permits() {
    let slow = client("slow");
    let mut rx = slow.attach().unwrap();
    assert!(matches!(rx.next().await, Event::Open));
    slow.enqueue("a".repeat(MAX_MESSAGE).into());
    assert_eq!(slow.budget.available_permits(), 0);
    assert!(matches!(rx.next().await, Event::Message(_)));
    assert_eq!(slow.budget.available_permits(), MAX_MESSAGE);
    slow.enqueue("a".repeat(MAX_MESSAGE).into());
    slow.enqueue("b".into());
    assert!(matches!(rx.next().await, Event::Close("3000")));
    let other = client("small");
    for _ in 0..=other.messages.max_capacity() {
        other.enqueue("x".into());
    }
    assert!(!other.active());
}

#[tokio::test]
async fn polling_reconnect_recovers_queue_then_expires_without_replaying() {
    let dir = tempfile::tempdir().unwrap();
    let hub = fixture(&dir.path().join("keyv.sqlite"));
    let peer = hub.register(client("poll")).unwrap();
    let mut first = peer.attach().unwrap();
    assert!(matches!(first.next().await, Event::Open));
    assert!(peer.attach().is_none());
    drop(first);
    peer.enqueue("between polls".into());
    let mut next = peer.attach().unwrap();
    assert!(matches!(next.next().await,Event::Message(s) if &*s=="between polls"));
    drop(next);
    peer.detached.lock().unwrap().as_mut().unwrap().1 -= DETACH_TIMEOUT;
    assert!(hub.find("poll").is_none());
    let fresh = hub.register(client("poll")).unwrap();
    assert!(!Arc::ptr_eq(&peer, &fresh));
    assert!(matches!(fresh.attach().unwrap().next().await, Event::Open));
}

#[tokio::test]
async fn store_read_failure_closes_entire_batch_and_empty_monitor_stops() {
    let dir = tempfile::tempdir().unwrap();
    let hub = fixture(&dir.path().join("missing.sqlite"));
    let mut peers = vec![];
    for name in ["first", "second"] {
        let peer = hub.register(client(name)).unwrap();
        let mut rx = peer.attach().unwrap();
        assert!(matches!(rx.next().await, Event::Open));
        peers.push(rx);
    }
    hub.wake.notify_one();
    for mut rx in peers {
        assert!(matches!(
            timeout(Duration::from_secs(3), rx.next()).await,
            Ok(Event::Close("401"))
        ));
    }
    for peer in hub.peers.lock().unwrap().iter() {
        peer.detached.lock().unwrap().as_mut().unwrap().1 -= DETACH_TIMEOUT;
    }
    hub.wake.notify_one();
    timeout(Duration::from_secs(3), async {
        while Arc::strong_count(&hub.peers) > 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(hub.peers.lock().unwrap().is_empty());
}
