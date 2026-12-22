//! The media plane over real QUIC: datagrams cross a pinned loopback
//! connection, unreliably and unordered, in both directions.

use std::net::SocketAddr;

use ova_net::{tls, Client, Server};

/// Stand up a pinned server + client on loopback and return both ends of one
/// established connection (server-accepted, client-dialed).
async fn loopback() -> (ova_net::Connection, ova_net::Connection) {
    let id = tls::self_signed(vec!["localhost".into()]).expect("self-signed id");
    let pin = id.pin();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).expect("bind");
    let addr: SocketAddr = server.local_addr().expect("local addr");

    let accept = tokio::spawn(async move { server.accept().await.unwrap().unwrap() });

    let client = Client::new(pin).expect("client");
    let client_conn = client.connect(addr, "localhost").await.expect("connect");
    let server_conn = accept.await.expect("join");
    (server_conn, client_conn)
}

#[tokio::test]
async fn datagrams_cross_a_pinned_connection_both_ways() {
    let (server_conn, client_conn) = loopback().await;

    // Both peers negotiated datagram support.
    assert!(
        client_conn.max_datagram_size().is_some(),
        "client path supports datagrams"
    );
    assert!(
        server_conn.max_datagram_size().is_some(),
        "server path supports datagrams"
    );

    // Client → server.
    client_conn
        .send_datagram(b"audio-frame-1".to_vec())
        .expect("send c->s");
    assert_eq!(server_conn.recv_datagram().await.unwrap(), b"audio-frame-1");

    // Server → client (the SFU forwarding direction).
    server_conn
        .send_datagram(b"relayed-frame".to_vec())
        .expect("send s->c");
    assert_eq!(client_conn.recv_datagram().await.unwrap(), b"relayed-frame");
}

#[tokio::test]
async fn an_oversized_datagram_is_rejected_not_fragmented() {
    let (_server_conn, client_conn) = loopback().await;
    let max = client_conn
        .max_datagram_size()
        .expect("datagrams supported");
    // One byte past the path maximum must fail fast rather than be fragmented or
    // silently truncated — the caller is expected to packetize within the limit.
    let err = client_conn.send_datagram(vec![0u8; max + 1]);
    assert!(err.is_err(), "oversized datagram rejected");
}
