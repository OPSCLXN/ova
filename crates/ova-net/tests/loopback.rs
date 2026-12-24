//! The transport over a real loopback socket: planes, pinning, first contact,
//! fast reconnection, and behaviour towards misbehaving peers.

use std::time::Duration;

use bytes::Bytes;
use ova_net::{tls, Client, CloseCode, Connection, Identity, NetError, Server, ServerAddr};
use tokio::time::timeout;

/// Only a failing test waits this long: a busy machine must not make one fail.
const SOON: Duration = Duration::from_secs(40);

fn server() -> (Server, Identity, ServerAddr) {
    let id = tls::self_signed(vec!["localhost".into()]).unwrap();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let port = server.local_addr().unwrap().port();
    (server, id, ServerAddr::new("127.0.0.1", port))
}

/// Accept one connection and wait for its handshake.
async fn accept(server: &Server) -> Connection {
    let (conn, handshake) = server.accept().await.unwrap().accept().unwrap();
    assert!(handshake.completed().await);
    conn
}

/// Echo control messages, upper-cased, on every connection; report whether each
/// one had already spoken before its handshake was over.
fn echo_server(server: Server) -> tokio::sync::mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(incoming) = server.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let (conn, handshake) = incoming.accept().unwrap();
                let done = tokio::spawn(handshake.completed());
                let Ok(mut ctrl) = conn.accept_control().await else {
                    return;
                };
                let mut first = true;
                while let Ok(Some(msg)) = ctrl.recv().await {
                    if std::mem::take(&mut first) {
                        let _ = tx.send(!done.is_finished());
                    }
                    let _ = ctrl.send(&msg.to_ascii_uppercase()).await;
                }
                conn.closed().await;
            });
        }
    });
    rx
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_messages_make_the_round_trip() {
    let (server, id, addr) = server();
    let _early = echo_server(server);
    let client = Client::new(id.fingerprint()).unwrap();
    let conn = client.connect(&addr).await.unwrap().connection;
    let mut ctrl = conn.open_control().await.unwrap();
    for word in ["bonjour", "encore"] {
        ctrl.send(word.as_bytes()).await.unwrap();
        let reply = ctrl.recv().await.unwrap().unwrap();
        assert_eq!(reply, word.to_uppercase().as_bytes());
    }
    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wrong_certificate_is_refused_and_named_as_such() {
    let (server, _id, addr) = server();
    let _early = echo_server(server);
    let other = tls::self_signed(vec!["localhost".into()]).unwrap();
    let client = Client::new(other.fingerprint()).unwrap();
    let err = client.connect(&addr).await.unwrap_err();
    assert!(matches!(err, NetError::WrongCertificate), "{err:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_contact_learns_the_fingerprint_and_says_nothing() {
    let (server, id, addr) = server();
    let spoke = tokio::spawn(async move {
        // Not `accept()`: the probe may be gone before our side of the handshake
        // is over. Either way it must never open a stream.
        let (conn, _handshake) = server.accept().await.unwrap().accept().unwrap();
        conn.accept_control().await.is_ok()
    });
    assert_eq!(Client::probe(&addr).await.unwrap(), id.fingerprint());
    assert!(!timeout(SOON, spoke).await.unwrap().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnecting_takes_no_round_trip() {
    let (server, id, addr) = server();
    let mut early = echo_server(server);
    let client = Client::new(id.fingerprint()).unwrap();

    let first = client.connect(&addr).await.unwrap();
    assert!(first.early.is_none(), "nothing to resume yet");
    let mut ctrl = first.connection.open_control().await.unwrap();
    ctrl.send(b"un").await.unwrap();
    assert_eq!(ctrl.recv().await.unwrap().unwrap(), b"UN");
    early.recv().await.unwrap();
    first.connection.close(CloseCode::Normal);

    let again = client.connect(&addr).await.unwrap();
    let resumed = again.early.expect("the session is resumed");
    let mut ctrl = again.connection.open_control().await.unwrap();
    ctrl.send(b"deux").await.unwrap(); // sent with the very first packet
    assert_eq!(ctrl.recv().await.unwrap().unwrap(), b"DEUX");
    assert!(resumed.accepted().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_server_rejects_early_data_cleanly() {
    let (server, id, addr) = server();
    let local = server.local_addr().unwrap();
    let client = Client::new(id.fingerprint()).unwrap();
    let serve = tokio::spawn(async move {
        let conn = accept(&server).await;
        let mut ctrl = conn.accept_control().await.unwrap();
        let msg = ctrl.recv().await.unwrap().unwrap();
        ctrl.send(&msg).await.unwrap();
        conn.closed().await;
        server.shutdown().await;
    });
    let conn = client.connect(&addr).await.unwrap().connection;
    let mut ctrl = conn.open_control().await.unwrap();
    ctrl.send(b"x").await.unwrap();
    ctrl.recv().await.unwrap();
    conn.close(CloseCode::Normal);
    timeout(SOON, serve).await.unwrap().unwrap();

    // Same identity, but every remembered session is gone.
    let reborn = loop {
        match Server::bind(local, &id) {
            Ok(s) => break s,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    let _early = echo_server(reborn);
    let again = client.connect(&addr).await.unwrap();
    let conn = again.connection;
    let mut lost = conn.open_control().await.unwrap();
    let _ = lost.send(b"perdu").await;
    assert!(!again.early.expect("tried").accepted().await);
    // The connection itself is fine: open the stream again.
    let mut ctrl = conn.open_control().await.unwrap();
    ctrl.send(b"revenu").await.unwrap();
    assert_eq!(ctrl.recv().await.unwrap().unwrap(), b"REVENU");
}

/// Without a word: everything the first server was made of goes at once, as when
/// the program is killed.
#[test]
fn a_killed_server_is_noticed_as_soon_as_it_is_back() {
    let runtime = || {
        let mut b = tokio::runtime::Builder::new_multi_thread();
        b.worker_threads(2).enable_all().build().unwrap()
    };
    let (first, main) = (runtime(), runtime());
    let (server, id, addr) = first.block_on(async { server() });
    let local = server.local_addr().unwrap();
    let client = main.block_on(async { Client::new(id.fingerprint()).unwrap() });
    let _alive = first.block_on(async { echo_server(server) });
    let conn = main.block_on(async {
        let conn = client.connect(&addr).await.unwrap().connection;
        let mut ctrl = conn.open_control().await.unwrap();
        ctrl.send(b"la").await.unwrap();
        assert_eq!(ctrl.recv().await.unwrap().unwrap(), b"LA");
        conn
    });
    first.shutdown_timeout(Duration::from_secs(2));
    main.block_on(async {
        let reborn = loop {
            match Server::bind(local, &id) {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let _alive = echo_server(reborn);
        // Well before the connection would have been given up for dead.
        timeout(Duration::from_secs(8), conn.closed())
            .await
            .expect("told that the connection is gone");
        client.connect(&addr).await.unwrap();
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_and_datagrams_travel_beside_the_control_stream() {
    let (server, id, addr) = server();
    let client = Client::new(id.fingerprint()).unwrap();
    let file: Bytes = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();

    let expected = file.clone();
    let srv = tokio::spawn(async move {
        let conn = accept(&server).await;
        conn.allow_data_streams(4);
        let mut up = conn.accept_data().await.unwrap();
        assert_eq!(up.ticket().await.unwrap(), 77);
        let mut got = Vec::new();
        while let Some(piece) = up.read().await.unwrap() {
            got.extend_from_slice(&piece);
        }
        assert_eq!(got, expected);
        // And back the other way, with a datagram for good measure.
        conn.send_datagram(Bytes::from_static(b"media")).unwrap();
        let mut down = conn.open_data(78).await.unwrap();
        down.write(Bytes::from(got)).await.unwrap();
        down.finish().await.unwrap();
        conn.closed().await;
    });

    let conn = client.connect(&addr).await.unwrap().connection;
    let mut up = timeout(SOON, conn.open_data(77)).await.unwrap().unwrap();
    up.write(file.clone()).await.unwrap();
    up.finish().await.unwrap();
    assert_eq!(conn.recv_datagram().await.unwrap().as_ref(), b"media");
    let mut down = conn.accept_data().await.unwrap();
    assert_eq!(down.ticket().await.unwrap(), 78);
    let mut got = Vec::new();
    while let Some(piece) = down.read().await.unwrap() {
        got.extend_from_slice(&piece);
    }
    assert_eq!(got, file);
    conn.close(CloseCode::Normal);
    timeout(SOON, srv).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_file_stream_before_the_server_allows_it() {
    let (server, id, addr) = server();
    let hold = tokio::spawn(async move { accept(&server).await.closed().await });
    let client = Client::new(id.fingerprint()).unwrap();
    let conn = client.connect(&addr).await.unwrap().connection;
    let blocked = timeout(Duration::from_millis(300), conn.open_data(1)).await;
    assert!(blocked.is_err(), "the stream must wait for permission");
    conn.close(CloseCode::Normal);
    let _ = timeout(SOON, hold).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_aborted_file_is_an_error_not_a_short_file() {
    let (server, id, addr) = server();
    let srv = tokio::spawn(async move {
        let conn = accept(&server).await;
        conn.allow_data_streams(1);
        let mut up = conn.accept_data().await.unwrap();
        if up.ticket().await.is_err() {
            return true; // the abort overtook the data: still an error
        }
        loop {
            match up.read().await {
                Ok(Some(_)) => {}
                Ok(None) => return false,
                Err(_) => return true,
            }
        }
    });
    let client = Client::new(id.fingerprint()).unwrap();
    let conn = client.connect(&addr).await.unwrap().connection;
    let mut up = conn.open_data(1).await.unwrap();
    up.write(Bytes::from_static(b"debut")).await.unwrap();
    up.abort();
    assert!(timeout(SOON, srv).await.unwrap().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_peer_learns_why_it_was_disconnected() {
    let (server, id, addr) = server();
    tokio::spawn(async move {
        let conn = accept(&server).await;
        conn.close(CloseCode::SessionEnded);
        server.shutdown().await;
    });
    let client = Client::new(id.fingerprint()).unwrap();
    let conn = client.connect(&addr).await.unwrap().connection;
    let why = timeout(SOON, conn.closed()).await.unwrap();
    assert!(
        matches!(why, NetError::Closed(CloseCode::SessionEnded)),
        "{why:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_peer_does_not_hold_up_the_others() {
    let (server, id, addr) = server();
    let port = addr.port;
    let _early = echo_server(server);
    // Garbage that looks like nothing in particular, from another socket.
    let noise = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for _ in 0..50 {
        let _ = noise.send_to(&[0xC3; 1200], ("127.0.0.1", port)).await;
    }
    let client = Client::new(id.fingerprint()).unwrap();
    let conn = timeout(SOON, client.connect(&addr)).await.unwrap().unwrap();
    let mut ctrl = conn.connection.open_control().await.unwrap();
    ctrl.send(b"ok").await.unwrap();
    assert_eq!(ctrl.recv().await.unwrap().unwrap(), b"OK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_there_is_a_timeout_not_a_hang() {
    // A bound socket that never answers.
    let mute = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = mute.local_addr().unwrap().port();
    let fp = tls::self_signed(vec!["x".into()]).unwrap().fingerprint();
    let client = Client::new(fp)
        .unwrap()
        .with_patience(Duration::from_millis(300));
    let r = timeout(SOON, client.connect(&ServerAddr::new("127.0.0.1", port)))
        .await
        .expect("gives up by itself");
    assert!(matches!(r, Err(NetError::Timeout)), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_with_several_addresses_reaches_the_one_that_answers() {
    // `localhost` usually resolves to ::1 and 127.0.0.1; only v4 listens here.
    let (server, id, addr) = server();
    let _early = echo_server(server);
    let client = Client::new(id.fingerprint()).unwrap();
    let by_name = ServerAddr::new("localhost", addr.port);
    let conn = timeout(SOON, client.connect(&by_name)).await.unwrap();
    assert!(conn.is_ok(), "{conn:?}");
}
