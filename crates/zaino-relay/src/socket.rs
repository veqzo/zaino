use super::{ClientId, DaemonId, Error, HashMap, Mutex, Result, TcpStream};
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

type Address = (DaemonId, ClientId);
type Receipt = oneshot::Sender<io::Result<()>>;
#[derive(Default)]
pub(super) struct Sockets(Mutex<HashMap<Address, super::mpsc::Sender<Receipt>>>);

impl Sockets {
    pub(super) async fn has_clients(&self, id: DaemonId) -> bool {
        self.0.lock().await.keys().any(|(daemon, _)| *daemon == id)
    }

    pub(super) async fn disconnect(&self, id: DaemonId) {
        for ((daemon, _), socket) in self.0.lock().await.iter() {
            if *daemon == id {
                // A full queue already has an abort pending.
                drop(socket.try_send(oneshot::channel().0));
            }
        }
    }

    pub(super) async fn register(
        &self,
        address: Address,
    ) -> Result<super::mpsc::Receiver<Receipt>> {
        let mut sockets = self.0.lock().await;
        ensure!(!sockets.contains_key(&address));
        let (tx, rx) = super::mpsc::channel(1);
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
        rx.await
            .map_err(|_| Error::Protocol("abort interrupted"))??;
        Ok(())
    }

    pub(super) async fn close(
        &self,
        address: Address,
        socket: super::LimitedSocket,
        mut abort: super::mpsc::Receiver<Receipt>,
        receipt: Option<Receipt>,
        detach: super::mpsc::OwnedPermit<super::Queued>,
    ) {
        let mut sockets = self.0.lock().await;
        sockets.remove(&address);
        let receipt = receipt.or_else(|| abort.try_recv().ok());
        let reset = receipt
            .as_ref()
            .map(|_| socket.get_ref().0.get_ref().set_zero_linger());
        drop(socket);
        detach.send(super::Queued::control(&super::Event::Detached(address.1)));
        if let Some((receipt, reset)) = receipt.zip(reset) {
            drop(receipt.send(reset));
        }
    }
}

#[tokio::test]
async fn abort_interrupts_a_draining_route() -> anyhow::Result<()> {
    use super::{Routes, Semaphore, accept_with_retry, handle};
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
