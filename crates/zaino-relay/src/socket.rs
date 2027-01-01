use super::{ClientId, DaemonId, Error, HashMap, Mutex, Result, TcpStream};
use super::{DEADLINE, LimitedSocket, Message, Queued, Routes, forward, mpsc, timeout};
use super::{Duration, Instant};
use futures_util::{SinkExt, StreamExt};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, Take},
    sync::oneshot,
};

// OwnedWriteHalf shuts down the write side on drop, which can send a FIN before
// the abortive close. Keep the stream whole until the last write is cancelled.
pub(super) struct Limited(pub(super) Take<TcpStream>);

impl Limited {
    pub(super) fn new(stream: TcpStream) -> Self {
        Self(stream.take(super::READ_LIMIT))
    }
}
impl AsyncRead for Limited {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl AsyncWrite for Limited {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(self.0.get_mut()).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.0.get_mut()).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.0.get_mut()).poll_shutdown(cx)
    }
}

#[derive(Default)]
pub(super) struct Controls {
    window: Option<Instant>,
    count: usize,
}

impl Controls {
    pub(super) fn record(&mut self) -> Result<()> {
        if self
            .window
            .is_none_or(|start| start.elapsed() >= Duration::from_secs(1))
        {
            self.window = Some(Instant::now());
            self.count = 0;
        }
        self.count += 1;
        ensure!(self.count <= 256, "control rate exceeded");
        Ok(())
    }
}

pub(super) enum Progress {
    Flushed,
    Incoming(Message),
}

// Keep reading while TCP backpressure blocks a flush. Both peers may be
// writing an entire RPC frame before either starts reading its response.
pub(super) async fn progress(
    socket: &mut LimitedSocket,
    flushing: bool,
    read: bool,
) -> Result<Progress> {
    use futures_util::{Sink, Stream};
    std::future::poll_fn(|cx| {
        if flushing && let Poll::Ready(result) = Pin::new(&mut *socket).poll_flush(cx) {
            result?;
            return Poll::Ready(Ok(Progress::Flushed));
        }
        if read && let Poll::Ready(message) = Pin::new(&mut *socket).poll_next(cx) {
            return Poll::Ready(Ok(Progress::Incoming(
                message.ok_or(Error::Protocol("closed"))??,
            )));
        }
        Poll::Pending
    })
    .await
}

pub(super) async fn transfer(
    socket: &mut LimitedSocket,
    routes: &Routes,
    id: DaemonId,
    client: ClientId,
    rx: &mut mpsc::Receiver<Queued>,
    removed: oneshot::Receiver<Result<()>>,
) -> Result<()> {
    tokio::select! {
        biased;
        finish = removed => {
            if let Ok(decision) = finish {
                decision?;
                timeout(DEADLINE, async {
                    while let Some(record) = rx.recv().await {
                        if let Queued::Ready(message, _permit) = record { socket.send(message).await?; }
                    }
                    socket.send(Message::Close(None)).await?;
                    while let Some(message) = socket.next().await {
                        if matches!(message?, Message::Close(_)) {
                            break;
                        }
                    }
                    Ok::<_, Error>(())
                }).await??;
            }
            Ok(())
        }
        result = forward(socket, routes, id, client, rx) => result,
    }
}

type Address = (DaemonId, ClientId);
type Receipt = oneshot::Sender<()>;
#[derive(Default)]
pub(super) struct Sockets(Mutex<HashMap<Address, mpsc::Sender<Receipt>>>);

impl Sockets {
    // Only a verified registration reaches this point. Wait outside the
    // route lock so the old handlers can finish their own cleanup.
    pub(super) async fn claim<'a>(
        &self,
        id: DaemonId,
        peers: &'a Mutex<HashMap<Address, super::Route>>,
    ) -> tokio::sync::MutexGuard<'a, HashMap<Address, super::Route>> {
        loop {
            let mut map = peers.lock().await;
            if let Some(owner) = map.get_mut(&(id, 0)) {
                if owner.tx.is_closed() {
                    self.disconnect(id).await;
                    map.retain(|(daemon, _), _| *daemon != id);
                    continue;
                }
                if let Some(stop) = owner.finish.take() {
                    drop(stop.send(Ok(())));
                }
                let previous = owner.tx.clone();
                drop(map);
                previous.closed().await;
                continue;
            }
            let mut sockets = self.0.lock().await;
            sockets.retain(|(daemon, _), socket| *daemon != id || !socket.is_closed());
            let closing = sockets
                .iter()
                .find(|((daemon, _), _)| *daemon == id)
                .map(|(_, socket)| socket.clone());
            drop(sockets);
            let Some(closing) = closing else { return map };
            drop(map);
            closing.closed().await;
        }
    }

    pub(super) async fn disconnect(&self, id: DaemonId) {
        for ((daemon, _), socket) in self.0.lock().await.iter() {
            if *daemon == id {
                // A full queue already has an abort pending.
                drop(socket.try_send(oneshot::channel().0));
            }
        }
    }

    pub(super) async fn register(&self, address: Address) -> Result<mpsc::Receiver<Receipt>> {
        let mut sockets = self.0.lock().await;
        ensure!(!sockets.contains_key(&address));
        let (tx, rx) = mpsc::channel(1);
        sockets.insert(address, tx);
        Ok(rx)
    }

    pub(super) async fn abort(&self, address: Address) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        let sockets = self.0.lock().await;
        let Some(socket) = sockets.get(&address) else {
            return Ok(());
        };
        socket
            .try_send(tx)
            .map_err(|_| Error::Protocol("abort failed"))?;
        drop(sockets);
        rx.await.map_err(|_| Error::Protocol("abort interrupted"))
    }

    pub(super) async fn close(
        &self,
        address: Address,
        socket: LimitedSocket,
        mut abort: mpsc::Receiver<Receipt>,
        receipt: Option<Receipt>,
        detach: mpsc::OwnedPermit<Queued>,
    ) {
        let mut sockets = self.0.lock().await;
        let receipt = receipt.or_else(|| abort.try_recv().ok());
        drop(socket);
        sockets.remove(&address);
        detach.send(Queued::control(&super::Event::Detached(address.1)));
        if let Some(receipt) = receipt {
            let _sent = receipt.send(());
        }
    }
}

#[tokio::test]
async fn interrupted_abort_keeps_daemon_connected_without_confirming() -> anyhow::Result<()> {
    use super::{Event, Semaphore, accept_with_retry, handle};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::protocol::Role};
    let listener = super::bind("127.0.0.1:0".parse()?)?;
    let id = DaemonId([1; 32]);
    let routes = Routes {
        peers: std::sync::Arc::default(),
        sockets: std::sync::Arc::default(),
        burst: std::sync::Arc::new(Semaphore::new(1024)),
    };
    let stream = TcpStream::connect(listener.local_addr()?).await?;
    let (server, _) = accept_with_retry(&listener).await?;
    let socket = WebSocketStream::from_raw_socket(Limited::new(server), Role::Server, None).await;
    let owner = tokio::spawn(handle((socket, id, 0), routes.clone()));
    let mut socket =
        WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(stream), Role::Client, None).await;
    socket.next().await.unwrap()?;
    drop(routes.sockets.register((id, 7)).await?);
    let mut daemon = super::Connection {
        socket,
        id,
        client: 0,
        last_read: super::Instant::now(),
    };
    daemon.abort_client(7).await?;
    daemon.abort_client(0).await?;
    assert_eq!(daemon.recv_event().await?, Event::Aborted(0));
    owner.abort();
    Ok(())
}

#[tokio::test]
async fn abort_interrupts_a_draining_route() -> anyhow::Result<()> {
    use super::{Semaphore, accept_with_retry, handle};
    use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
    let listener = super::bind("127.0.0.1:0".parse()?)?;
    let id = DaemonId([1; 32]);
    let routes = Routes {
        peers: std::sync::Arc::default(),
        sockets: std::sync::Arc::default(),
        burst: std::sync::Arc::new(Semaphore::new(1024)),
    };
    let open = async |client| {
        let stream = TcpStream::connect(listener.local_addr()?).await?;
        let (server, _) = accept_with_retry(&listener).await?;
        let socket =
            WebSocketStream::from_raw_socket(Limited::new(server), Role::Server, None).await;
        anyhow::Ok((
            stream,
            Box::pin(handle((socket, id, client), routes.clone())),
        ))
    };
    let (_daemon, mut owner) = open(0).await?;
    assert!(futures_util::poll!(&mut owner).is_pending());
    let (_client, mut route) = open(7).await?;
    assert!(futures_util::poll!(&mut route).is_pending());
    let removed = routes.peers.lock().await.remove(&(id, 7)).unwrap();
    // Keep recv pending inside the graceful drain even on loopback.
    let queued = removed.tx.clone();
    super::finish_route(Some(removed), Ok(()));
    assert!(futures_util::poll!(&mut route).is_pending());
    let mut abort = Box::pin(routes.sockets.abort((id, 7)));
    assert!(futures_util::poll!(&mut abort).is_pending());
    assert!(matches!(
        futures_util::poll!(&mut route),
        Poll::Ready(Ok(()))
    ));
    abort.await?;
    assert!(queued.is_closed());
    Ok(())
}
