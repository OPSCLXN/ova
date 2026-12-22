//! The connection runtime: accept QUIC connections and serve each one.
//!
//! Each connection gets its own task. Within it the control stream is split: a
//! reader loop decodes [`ClientMsg`]s and feeds them to the [`Service`], while a
//! writer task drains the connection's bounded outbox to the wire. Splitting
//! lets server-initiated pushes (new messages, presence) interleave with
//! request/response traffic on the one stream.

use std::sync::atomic::{AtomicU64, Ordering};

use ova_net::{Connection, Server};
use ova_proto::{decode_control, encode_control, ClientMsg, ErrorCode, ServerMsg};
use tokio::sync::mpsc;

use crate::hub::OUTBOX_CAPACITY;
use crate::service::{ConnState, Service};

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// Accept connections until the endpoint closes, serving each concurrently.
pub async fn serve(server: Server, service: Service) {
    while let Some(incoming) = server.accept().await {
        match incoming {
            Ok(conn) => {
                let svc = service.clone();
                tokio::spawn(handle_connection(conn, svc));
            }
            Err(e) => tracing::warn!("accept failed: {e}"),
        }
    }
}

/// Serve one connection to completion.
async fn handle_connection(conn: Connection, service: Service) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let peer = conn.remote_address();
    tracing::debug!(conn_id, %peer, "connection accepted");

    let ctrl = match conn.accept_control().await {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(conn_id, %peer, "no control stream: {e}");
            return;
        }
    };
    let (mut writer, mut reader) = ctrl.into_split();
    let (tx, mut rx) = mpsc::channel::<ServerMsg>(OUTBOX_CAPACITY);

    // Writer task: drain the outbox to the wire until the channel closes.
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match encode_control(&msg) {
                Ok(bytes) => {
                    if writer.send(&bytes).await.is_err() {
                        break;
                    }
                }
                Err(e) => tracing::warn!("encode failed: {e}"),
            }
        }
        let _ = writer.finish();
    });

    let mut st = ConnState::new();
    loop {
        match reader.recv().await {
            Ok(Some(payload)) => match decode_control::<ClientMsg>(&payload) {
                Ok(msg) => service.handle(conn_id, &tx, &mut st, msg).await,
                Err(e) => {
                    tracing::debug!(conn_id, "undecodable frame: {e}");
                    let _ = tx.try_send(ServerMsg::Error {
                        code: ErrorCode::Protocol,
                        detail: "trame illisible".to_string(),
                    });
                    break;
                }
            },
            Ok(None) => break, // peer finished the stream
            Err(e) => {
                tracing::debug!(conn_id, %peer, "read error: {e}");
                break;
            }
        }
    }

    service.disconnect(conn_id).await;
    drop(tx); // closes the outbox so the writer task can finish
    let _ = writer_task.await;
    conn.close();
    tracing::debug!(conn_id, %peer, "connection closed");
}
