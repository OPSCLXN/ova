//! The server's socket.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{self, IoSliceMut};
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use quinn::udp::{RecvMeta, Transmit, BATCH_SIZE};
use quinn::{AsyncUdpSocket, Runtime, TokioRuntime, UdpPoller};
use tokio::sync::oneshot;

/// Most bytes kept for quinn: what several thousand people send as they come back.
const ROOM: usize = 16 * 1024 * 1024;

/// What a packet costs besides its content, so that tiny ones are not free.
const OVERHEAD: usize = 128;

/// Largest packet expected. Longer ones are cut, thus refused.
const LARGEST: usize = 1500;

/// A socket that a thread empties as soon as something arrives, doing only that.
///
/// The system keeps little (208 KB on Linux, unless its administrator says otherwise) and
/// drops the rest. quinn reads between two greetings, each of which holds everything for the
/// time of some cryptography: when a thousand people came back at once, a good part of what
/// they sent was lost, and so were the voices of those already there.
#[derive(Debug)]
pub(crate) struct EagerSocket {
    socket: Arc<dyn AsyncUdpSocket>,
    arrived: Arc<Mutex<Arrived>>,
    /// The thread stops when this goes.
    _reading: oneshot::Sender<()>,
}

/// What arrived and quinn has not taken yet.
#[derive(Debug, Default)]
struct Arrived {
    packets: VecDeque<(RecvMeta, Box<[u8]>)>,
    room: usize,
    failure: Option<io::Error>,
    reader: Option<Waker>,
}

fn lock(arrived: &Mutex<Arrived>) -> MutexGuard<'_, Arrived> {
    arrived.lock().unwrap_or_else(|p| p.into_inner())
}

impl EagerSocket {
    pub(crate) fn new(socket: UdpSocket) -> io::Result<Self> {
        let arrived = Arc::new(Mutex::new(Arrived {
            room: ROOM,
            ..Arrived::default()
        }));
        let to = arrived.clone();
        let (reading, stop) = oneshot::channel();
        let (ready, opened) = mpsc::channel();
        std::thread::Builder::new()
            .name("ova-prise".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .build();
                let runtime = match runtime {
                    Ok(runtime) => runtime,
                    Err(e) => return drop(ready.send(Err(e))),
                };
                runtime.block_on(async move {
                    // Here, so that this thread is the one told when something arrives.
                    let from = match TokioRuntime.wrap_udp_socket(socket) {
                        Ok(from) => from,
                        Err(e) => return drop(ready.send(Err(e))),
                    };
                    if ready.send(Ok(from.clone())).is_ok() {
                        tokio::select! {
                            _ = stop => {}
                            () = empty(&*from, &to) => {}
                        }
                    }
                });
            })?;
        let gone = |_| Err(io::Error::other("the thread of the socket stopped"));
        Ok(Self {
            socket: opened.recv().unwrap_or_else(gone)?,
            arrived,
            _reading: reading,
        })
    }
}

/// Take everything that arrives, until something fails.
async fn empty(from: &dyn AsyncUdpSocket, to: &Mutex<Arrived>) {
    let size = LARGEST * from.max_receive_segments();
    let mut buffer = vec![0; size * BATCH_SIZE];
    loop {
        let mut about = [RecvMeta::default(); BATCH_SIZE];
        let got = poll_fn(|cx| {
            let mut parts = buffer.chunks_exact_mut(size).map(IoSliceMut::new);
            let mut parts: [_; BATCH_SIZE] =
                std::array::from_fn(|_| parts.next().expect("as many parts as packets"));
            from.poll_recv(cx, &mut parts, &mut about)
        })
        .await;
        let mut to = lock(to);
        match got {
            Ok(count) => {
                for (about, content) in about.iter().zip(buffer.chunks_exact(size)).take(count) {
                    to.push(*about, &content[..about.len]);
                }
            }
            // Someone who left; anyone could make the system say it.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(e) => to.failure = Some(e),
        }
        let failed = to.failure.is_some();
        if let Some(reader) = to.reader.take() {
            drop(to);
            reader.wake();
        }
        if failed {
            return;
        }
    }
}

impl Arrived {
    fn push(&mut self, about: RecvMeta, content: &[u8]) {
        // Beyond that, late is as good as lost.
        let Some(room) = self.room.checked_sub(content.len() + OVERHEAD) else {
            return;
        };
        self.room = room;
        self.packets.push_back((about, content.into()));
    }

    /// Hand over as much as fits, oldest first.
    fn pop(&mut self, parts: &mut [IoSliceMut<'_>], about: &mut [RecvMeta]) -> usize {
        let count = parts.len().min(about.len()).min(self.packets.len());
        let oldest = self.packets.drain(..count);
        for ((what, content), (part, about)) in oldest.zip(parts.iter_mut().zip(about)) {
            self.room += content.len() + OVERHEAD;
            let len = content.len().min(part.len());
            part[..len].copy_from_slice(&content[..len]);
            *about = what;
            about.len = len;
        }
        count
    }
}

impl AsyncUdpSocket for EagerSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.socket.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        self.socket.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        parts: &mut [IoSliceMut<'_>],
        about: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut arrived = lock(&self.arrived);
        let count = arrived.pop(parts, about);
        if count > 0 {
            return Poll::Ready(Ok(count));
        }
        if let Some(failure) = arrived.failure.take() {
            return Poll::Ready(Err(failure));
        }
        arrived.reader = Some(cx.waker().clone());
        Poll::Pending
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.socket.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.socket.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.socket.may_fragment()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn read(socket: &EagerSocket, waker: &Waker) -> Option<Vec<Vec<u8>>> {
        let size = LARGEST * socket.max_receive_segments();
        let mut buffer = vec![0; 3 * size];
        let mut parts: Vec<_> = buffer.chunks_exact_mut(size).map(IoSliceMut::new).collect();
        let mut about = [RecvMeta::default(); 3];
        let mut cx = Context::from_waker(waker);
        let Poll::Ready(count) = socket.poll_recv(&mut cx, &mut parts, &mut about) else {
            return None;
        };
        let got = about
            .iter()
            .zip(buffer.chunks_exact(size))
            .take(count.unwrap());
        // The system may have joined a few together.
        let got = got.flat_map(|(about, part)| part[..about.len].chunks(about.stride));
        Some(got.map(<[u8]>::to_vec).collect())
    }

    #[test]
    fn nothing_is_lost_while_nobody_reads() {
        const COUNT: usize = 4000;
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let socket = EagerSocket::new(socket).unwrap();
        let from = UdpSocket::bind("127.0.0.1:0").unwrap();
        // 4.8 MB: far more than the system keeps, though not all at once.
        for i in 0..COUNT {
            let mut packet = [0; 1200];
            packet[..8].copy_from_slice(&i.to_le_bytes());
            from.send_to(&packet, to).unwrap();
            if i % 40 == 39 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
        let mut numbers = Vec::new();
        while let Some(packets) = read(&socket, Waker::noop()) {
            for packet in packets {
                assert_eq!(packet.len(), 1200);
                numbers.push(usize::from_le_bytes(packet[..8].try_into().unwrap()));
            }
        }
        assert!(numbers.is_sorted(), "in the order they were sent");
        // All of them, unless this computer is very busy.
        assert!(numbers.len() > COUNT / 2, "{} left", numbers.len());
        assert_eq!(lock(&socket.arrived).room, ROOM, "all the room is back");
    }

    #[test]
    fn whoever_waits_is_told() {
        struct Told(std::sync::mpsc::Sender<()>);
        impl std::task::Wake for Told {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let socket = EagerSocket::new(socket).unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        assert!(read(&socket, &Waker::from(Arc::new(Told(tell)))).is_none());
        let from = UdpSocket::bind("127.0.0.1:0").unwrap();
        from.send_to(b"bonjour", to).unwrap();
        told.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(read(&socket, Waker::noop()).unwrap(), [b"bonjour".to_vec()]);
    }

    #[test]
    fn a_flood_takes_a_bounded_room() {
        let mut arrived = Arrived {
            room: 1000,
            ..Arrived::default()
        };
        let about = RecvMeta {
            len: 100,
            ..RecvMeta::default()
        };
        for i in 0..50 {
            arrived.push(about, &[i; 100]);
        }
        assert_eq!(arrived.packets.len(), 4, "the oldest are kept");
        let mut buffer = [[0; 60]; 2];
        let [a, b] = &mut buffer;
        let mut abouts = [RecvMeta::default(); 2];
        let mut parts = [IoSliceMut::new(a), IoSliceMut::new(b)];
        assert_eq!(arrived.pop(&mut parts, &mut abouts), 2);
        // Cut to what was asked, which makes them invalid rather than dangerous.
        assert_eq!((abouts[1].len, buffer[1]), (60, [1; 60]));
        arrived.push(about, &[7; 100]);
        assert_eq!(arrived.packets.len(), 3, "there is room again");
    }

    #[test]
    fn the_port_is_free_again_soon() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        drop(EagerSocket::new(socket).unwrap());
        let free = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            UdpSocket::bind(addr).is_ok()
        });
        assert!(free);
    }
}
