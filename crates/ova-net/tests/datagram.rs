//! The media plane over real QUIC: datagrams cross a pinned loopback
//! connection, unreliably and unordered, in both directions.

use bytes::Bytes;
use ova_media_limits::MAX_FORWARDED;
use ova_net::{tls, Client, Connection, Server, ServerAddr};

/// The largest datagram the server ever forwards: a full media packet plus the
/// sender id (kept in step with `ova-media`, which this crate does not use).
mod ova_media_limits {
    pub const MAX_FORWARDED: usize = 1100 + 8;
}

/// Both ends of one established connection (server-accepted, client-dialed),
/// and the endpoints that keep it alive.
async fn loopback() -> (Connection, Connection, Client) {
    let id = tls::self_signed(vec!["localhost".into()]).expect("self-signed id");
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).expect("bind");
    let port = server.local_addr().expect("local addr").port();
    let accept = tokio::spawn(async move {
        let (conn, handshake) = server.accept().await.unwrap().accept().unwrap();
        assert!(handshake.completed().await);
        conn
    });
    let client = Client::new(id.fingerprint()).expect("client");
    let dialed = client
        .connect(&ServerAddr::new("127.0.0.1", port))
        .await
        .expect("connect");
    (accept.await.expect("join"), dialed.connection, client)
}

#[tokio::test]
async fn datagrams_cross_a_pinned_connection_both_ways() {
    let (server_conn, client_conn, _client) = loopback().await;
    client_conn
        .send_datagram(Bytes::from_static(b"audio-frame-1"))
        .expect("send c->s");
    assert_eq!(
        server_conn.recv_datagram().await.unwrap().as_ref(),
        b"audio-frame-1"
    );
    // Server → client (the SFU forwarding direction).
    server_conn
        .send_datagram(Bytes::from_static(b"relayed-frame"))
        .expect("send s->c");
    assert_eq!(
        client_conn.recv_datagram().await.unwrap().as_ref(),
        b"relayed-frame"
    );
}

#[tokio::test]
async fn a_full_media_packet_fits_even_before_the_path_is_measured() {
    let (server_conn, client_conn, _client) = loopback().await;
    for conn in [&server_conn, &client_conn] {
        let max = conn.max_datagram_size().expect("datagrams supported");
        assert!(max >= MAX_FORWARDED, "{max} < {MAX_FORWARDED}");
    }
}

#[tokio::test]
async fn an_oversized_datagram_is_rejected_not_fragmented() {
    let (_server_conn, client_conn, _client) = loopback().await;
    let max = client_conn
        .max_datagram_size()
        .expect("datagrams supported");
    let err = client_conn.send_datagram(Bytes::from(vec![0u8; max + 1]));
    assert!(err.is_err(), "oversized datagram rejected");
}

/// A picture of several hundred packets is on its way: a voice sent meanwhile
/// passes in front of what is left of it.
#[tokio::test(flavor = "multi_thread")]
async fn voices_overtake_waiting_video() {
    let (server_conn, client_conn, _client) = loopback().await;
    const PICTURE: usize = 1500;
    let queue = std::sync::Arc::new(ova_net::VideoQueue::default());
    for _ in 0..PICTURE {
        assert!(queue.push(Bytes::from(vec![0; 1100])));
    }
    let (sender, video) = (client_conn.clone(), queue.clone());
    let sending = tokio::spawn(async move { video.send_on(&sender).await });
    let voices = tokio::spawn(async move {
        for n in 1..=10u8 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            client_conn.send_datagram(Bytes::from(vec![n; 80])).unwrap();
        }
        client_conn
    });
    let (mut pictures, mut heard) = (0, Vec::new());
    while pictures < PICTURE * 9 / 10 {
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(40),
            server_conn.recv_datagram(),
        );
        let datagram = next.await.expect("the video keeps coming").unwrap();
        if datagram.len() == 1100 {
            pictures += 1;
        } else {
            heard.push((datagram[0], pictures));
        }
    }
    let _conn = voices.await.unwrap();
    assert_eq!(heard.len(), 10, "{heard:?}");
    assert!(heard[0].1 < PICTURE / 2, "{heard:?}");
    assert!(queue.lag() < std::time::Duration::from_secs(5));
    sending.abort();
}
