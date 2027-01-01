use super::{
    ServerState,
    connection::{self, Channel, FrameWriter, Incoming},
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};
use zaino_protocol::{
    Frame, noise,
    relay::{ClientId, Event},
};
use zaino_relay::{Connection, connect_daemon, identity};
mod invite;
mod keys;
pub(crate) use invite::{pair, request};
use keys::Keys;
pub(crate) use keys::list;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(super) struct PairedPeer(Shared, [u8; 32]);
impl PairedPeer {
    pub(super) fn rename(&self, name: zaino_protocol::ClientName) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing unavailable"))?
            .rename(self.1, name)
    }
}
#[cfg(test)]
mod tests;

// A 1 MiB frame takes 17 Noise records. The Client can pipeline it behind
// the XK finish while the Daemon is still persisting the new key.
const LIMIT: usize = 128;
#[derive(Default)]
struct ClientRoute {
    key: Option<[u8; 32]>,
    stop: CancellationToken,
}
type ClientRoutes = Arc<Mutex<HashMap<ClientId, ClientRoute>>>;

fn client_routes(
    clients: &ClientRoutes,
) -> Result<std::sync::MutexGuard<'_, HashMap<ClientId, ClientRoute>>> {
    clients
        .lock()
        .map_err(|_| anyhow::anyhow!("routes unavailable"))
}
type Connected = tokio::sync::watch::Sender<Option<(zaino_relay::DaemonId, Outbound)>>;
type Outbound = mpsc::Sender<Write>;

enum Write {
    Control(ClientId, Vec<u8>),
    Record(ClientId, Vec<u8>, CancellationToken, &'static str),
    Abort(ClientId),
    Revoke(Vec<ClientId>, tokio::sync::oneshot::Sender<()>),
}

async fn next_write(writes: &mut mpsc::Receiver<Write>) -> Option<Write> {
    while let Some(write) = writes.recv().await {
        if let Write::Record(id, _, stop, path) = &write
            && stop.is_cancelled()
        {
            tracing::debug!(
                client_id = id,
                path,
                "dropped revoked or cancelled queued Relay record"
            );
            continue;
        }
        return Some(write);
    }
    None
}

type Shared = Arc<Mutex<Keys>>;

#[derive(Default)]
struct WriteGate(tokio::sync::Mutex<()>);

impl WriteGate {
    async fn send(
        &self,
        id: ClientId,
        path: &'static str,
        stop: Option<&CancellationToken>,
        send: impl Future<Output = Result<(), zaino_relay::Error>>,
    ) -> Result<()> {
        let _guard = self.0.lock().await;
        if stop.is_some_and(CancellationToken::is_cancelled) {
            tracing::debug!(
                client_id = id,
                path,
                "dropped revoked or cancelled Relay write"
            );
            return Ok(());
        }
        tracing::debug!(client_id = id, path, "attempting Relay write");
        timeout(super::WRITE_TIMEOUT, send).await??;
        Ok(())
    }

    async fn revoke(&self, keys: Shared, client: String, out: Option<Outbound>) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let guard = self.0.lock().await;
        let ids = tokio::task::spawn_blocking(move || {
            keys.lock()
                .map_err(|_| anyhow::anyhow!("pairing unavailable"))?
                .revoke(&client)
        })
        .await??;
        drop(guard);
        invite::confirm(out, ids, deadline).await
    }
}

struct Transport {
    gate: WriteGate,
    clients: ClientRoutes,
    token: Option<String>,
    registration: [u8; 32],
    url: String,
    keys: Shared,
    private: [u8; 32],
}
async fn start(dir: &Path, address: Option<std::ffi::OsString>) -> Result<Option<Transport>> {
    let Some(url) = address else {
        return Ok(None);
    };
    let url = url.into_string().ok().context("invalid Relay URL")?;
    let token = std::env::var_os("ZAINO_RELAY_TOKEN")
        .map(|v| v.into_string().ok().context("invalid Relay token"))
        .transpose()?;
    if let Err(reason) = zaino_relay::validate_endpoint(&url, token.as_deref()) {
        tracing::error!("Relay startup failed: {reason}");
        return Ok(None);
    }
    let dir = dir.to_owned();
    let keys = tokio::task::spawn_blocking(move || Keys::load(&dir)).await??;
    Ok(Some(Transport {
        gate: WriteGate::default(),
        token,
        registration: keys.registration(),
        clients: keys.routes.clone(),
        url,
        private: keys.private(),
        keys: Arc::new(Mutex::new(keys)),
    }))
}

fn enqueue<T>(tx: &mpsc::Sender<T>, data: T) -> Result<(), mpsc::error::TrySendError<T>> {
    tx.try_send(data)
}

type Routes = HashMap<ClientId, mpsc::Sender<Vec<u8>>>;

fn route(
    routes: &mut Routes,
    id: ClientId,
    data: Vec<u8>,
) -> Result<(), mpsc::error::TrySendError<Vec<u8>>> {
    let Some(tx) = routes.get(&id) else {
        return Err(mpsc::error::TrySendError::Closed(data));
    };
    let result = enqueue(tx, data);
    if result.is_err() {
        // Dropping the sole sender preserves the FIFO backlog and prevents
        // decryption across a gap in the Noise nonce sequence.
        routes.remove(&id);
    }
    result
}

#[derive(Default)]
struct Pending(std::collections::VecDeque<(ClientId, tokio::sync::oneshot::Sender<()>)>);

impl Pending {
    fn admit(
        &mut self,
        routes: &mut Routes,
        id: ClientId,
    ) -> Option<tokio::sync::oneshot::Receiver<()>> {
        if routes.contains_key(&id) {
            return None;
        }
        self.0
            .retain(|(peer, signal)| routes.contains_key(peer) && !signal.is_closed());
        while routes.len() >= super::MAX_CONCURRENT_CONNECTIONS {
            let (oldest, signal) = self.0.pop_front()?;
            if signal.send(()).is_ok() {
                routes.remove(&oldest);
            }
        }
        let (signal, evicted) = tokio::sync::oneshot::channel();
        self.0.push_back((id, signal));
        Some(evicted)
    }
}

#[derive(Default)]
struct Receipts(Vec<(Vec<ClientId>, tokio::sync::oneshot::Sender<()>)>);

impl Receipts {
    fn confirm(&mut self, id: ClientId) {
        for (ids, _) in &mut self.0 {
            ids.retain(|&target| target != id);
        }
        for (_, done) in self.0.extract_if(.., |(ids, _)| ids.is_empty()) {
            if done.send(()).is_err() {
                tracing::debug!("Relay confirmation arrived after deadline");
            }
        }
    }
}

impl Transport {
    async fn dispatch(
        &self,
        socket: &mut Connection,
        routes: &mut Routes,
        receipts: &mut Receipts,
        write: Write,
    ) -> Result<()> {
        match write {
            Write::Control(id, data) => {
                let path = if id == 0 {
                    "detach"
                } else if data == [0] {
                    "refusal"
                } else {
                    "handshake"
                };
                let stop = if id == 0 {
                    None
                } else {
                    let Some(stop) = client_routes(&self.clients)?
                        .get(&id)
                        .map(|route| route.stop.clone())
                    else {
                        return Ok(());
                    };
                    Some(stop)
                };
                self.gate
                    .send(id, path, stop.as_ref(), socket.send(id, &data))
                    .await?;
            }
            Write::Record(id, data, stop, path) => {
                self.gate
                    .send(id, path, Some(&stop), socket.send(id, &data))
                    .await?;
            }
            Write::Revoke(mut ids, done) => {
                // This command shares the socket writer with every record. Its
                // receipt cannot overtake a send already in progress.
                if ids.is_empty() {
                    ids.push(0);
                }
                for &id in &ids {
                    routes.remove(&id);
                    timeout(super::WRITE_TIMEOUT, socket.abort_client(id)).await??;
                }
                receipts.0.retain(|(_, done)| !done.is_closed());
                receipts.0.push((ids, done));
            }
            Write::Abort(id) => {
                routes.remove(&id);
                timeout(super::WRITE_TIMEOUT, socket.abort_client(id)).await??;
            }
        }
        Ok(())
    }

    async fn supervise(self, state: ServerState) -> Result<()> {
        let (connected, current) = tokio::sync::watch::channel(None);
        tokio::select! {
            result=self.reconnect(state.clone(),connected)=>result,
            ()=async {
                // CLI requests arrive as files without an in-process wakeup, even during backoff.
                let mut tick=tokio::time::interval(Duration::from_millis(250));
                loop {
                    tick.tick().await;
                    let id=current.borrow().clone();
                    invite::respond(state.paths.data_dir(),&self,id).await;
                }
            }=>Ok(()),
        }
    }

    async fn reconnect(&self, state: ServerState, connected: Connected) -> Result<()> {
        let key = identity(&self.registration)?;
        let mut window = Duration::from_secs(1);
        loop {
            let attempt = tokio::select! {
                () = state.shutdown.cancelled() => return Ok(()),
                result = Box::pin(connect_daemon(&self.url,self.token.as_deref(),&key)) => result,
            };
            if let Ok(socket) = attempt {
                let uptime = self.session(socket, state.clone(), &connected).await;
                if uptime >= Duration::from_secs(30) {
                    window = Duration::from_secs(1);
                }
                connected.send_replace(None);
            } else {
                tracing::error!("Relay startup failed, retrying");
            }
            tokio::select! {
                () = state.shutdown.cancelled() => return Ok(()),
                () = tokio::time::sleep(zaino_relay::retry_delay(window)) => {}
            }
            window = (window * 2).min(Duration::from_secs(30));
        }
    }

    async fn session(
        &self,
        socket: Connection,
        state: ServerState,
        connected: &Connected,
    ) -> Duration {
        let started = tokio::time::Instant::now();
        let mut jobs = tokio::task::JoinSet::new();
        if self
            .run(Box::new(socket), state, &mut jobs, connected)
            .await
            .is_err()
        {
            tracing::warn!("Relay disconnected. Another Daemon may be using the same identity.");
        }
        let uptime = started.elapsed();
        // Let each connection cancel its requests and finish cleanup on EOF.
        while jobs.join_next().await.is_some() {}
        uptime
    }

    async fn run(
        &self,
        mut socket: Box<Connection>,
        state: ServerState,
        jobs: &mut tokio::task::JoinSet<ClientId>,
        connected: &Connected,
    ) -> Result<()> {
        let mut routes = HashMap::new();
        let mut pending = Pending::default();
        let (out, mut writes) = mpsc::channel(64);
        let mut receipts = Receipts::default();
        // A previous session may have lost its final detach or abort reply.
        let previous: Vec<_> = client_routes(&self.clients)?.keys().copied().collect();
        for id in previous {
            timeout(super::WRITE_TIMEOUT, socket.abort_client(id)).await??;
        }
        connected.send_replace(Some((socket.id(), out.clone())));
        loop {
            tokio::select! {
                () = state.shutdown.cancelled() => return Ok(()),
                Some(result) = jobs.join_next() => { routes.remove(&result?); },
                Some(write) = next_write(&mut writes) => {
                    self.dispatch(&mut socket, &mut routes, &mut receipts, write).await?;
                },
                event = socket.recv_event() => match event? {
                    Event::Attached(id) => {
                        let Some(evicted) = pending.admit(&mut routes,id) else {
                            self.gate.send(id,"busy",None,socket.send(0, &zaino_protocol::relay::encode(id, &[0]))).await?;
                            continue;
                        };
                        let (tx, rx) = mpsc::channel(LIMIT);
                        client_routes(&self.clients)?.insert(id,ClientRoute::default());
                        routes.insert(id, tx);
                        let peer = Peer { id, rx, out: out.clone() };
                        let task=peer.run(self.private, self.keys.clone(), state.clone(),evicted);
                        let close = out.clone();
                        jobs.spawn(async move {
                            task.await;
                            drop(close.send(Write::Control(0, zaino_protocol::relay::encode(id, &[0]))).await);
                            id
                        });
                    }
                    Event::Detached(id) => {
                        routes.remove(&id);
                        client_routes(&self.clients)?.remove(&id);
                    }
                    Event::Aborted(id) => {
                        client_routes(&self.clients)?.remove(&id);
                        receipts.confirm(id);
                    }
                    Event::Record(id, data) => {
                        if let Err(mpsc::error::TrySendError::Full(_)) = route(&mut routes,id,data)
                        {
                            tracing::warn!(client_id = id, "Relay queue full, refusing record and closing Client route");
                        }
                    }
                }
            }
        }
    }
}

struct Peer {
    id: ClientId,
    rx: mpsc::Receiver<Vec<u8>>,
    out: Outbound,
}
impl Peer {
    async fn run(
        mut self,
        private: [u8; 32],
        keys: Shared,
        mut state: ServerState,
        mut evicted: tokio::sync::oneshot::Receiver<()>,
    ) {
        let handshake = tokio::select! {
            biased;
            _ = &mut evicted => return,
            result = timeout(
                super::HANDSHAKE_TIMEOUT,
                self.read_finish(private),
            ) => result,
        };
        // A blocking authorization cannot be cancelled. Exclude eviction before
        // starting it so its decision cannot race a refusal.
        evicted.close();
        if evicted.try_recv().is_ok() {
            return;
        }
        let decision = match handshake {
            Ok(Ok((daemon, finish))) => {
                Self::authorize(
                    self.id,
                    daemon,
                    finish,
                    keys.clone(),
                    state.shutdown.clone(),
                )
                .await
            }
            _ => Err(anyhow::anyhow!("incomplete Noise handshake")),
        };
        let Ok((mut channel, key, shutdown)) = decision else {
            // A refusal is advisory. Only an authenticated confirmation enables RPC.
            drop(self.out.send(Write::Control(self.id, vec![0])).await);
            return;
        };
        let Ok(confirmation) = channel.confirmation() else {
            return;
        };
        if !self
            .send_record(confirmation, &shutdown, "confirmation")
            .await
        {
            if shutdown.is_cancelled() {
                drop(self.out.send(Write::Abort(self.id)).await);
            }
            return;
        }
        state.relay_peer = Some(PairedPeer(keys, key));

        Box::pin(connection::serve(
            Encrypted {
                shutdown: shutdown.clone(),
                peer: self,
                channel,
            },
            state,
            shutdown,
        ))
        .await;
    }
    async fn send_record(
        &self,
        record: Vec<u8>,
        stop: &CancellationToken,
        path: &'static str,
    ) -> bool {
        tokio::select! {
            biased;
            () = stop.cancelled() => { tracing::debug!(client_id=self.id,path,"dropped revoked or cancelled Relay record before enqueue"); false },
            result = timeout(super::WRITE_TIMEOUT, self.out.send(Write::Record(self.id, record, stop.clone(),path))) => matches!(result, Ok(Ok(()))),
        }
    }

    async fn read_finish(&mut self, private: [u8; 32]) -> Result<(noise::Daemon, Vec<u8>)> {
        let mut daemon = noise::Daemon::new(&private)?;
        let hello = self.rx.recv().await.context("detached")?;
        let reply = daemon.hello(&hello)?;
        self.out.send(Write::Control(self.id, reply)).await?;
        loop {
            let finish = self.rx.recv().await.context("detached")?;
            if finish == hello {
                self.out
                    .send(Write::Control(self.id, daemon.hello(&hello)?))
                    .await?;
                continue;
            }
            return Ok((daemon, finish));
        }
    }

    async fn authorize(
        id: ClientId,
        daemon: noise::Daemon,
        finish: Vec<u8>,
        keys: Shared,
        shutdown: CancellationToken,
    ) -> Result<(noise::Channel, [u8; 32], CancellationToken)> {
        tokio::task::spawn_blocking(move || {
            let mut keys = keys
                .lock()
                .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
            let mut failure = None;
            let mut peer = None;
            let result = daemon.accept(&finish, |key, secret| match keys.authorize(key, secret) {
                Ok(ok) => {
                    peer = Some(*key);
                    ok
                }
                Err(err) => {
                    failure = Some(err);
                    false
                }
            });
            if let Some(err) = failure {
                return Err(err);
            }
            let channel = result?;
            let key = peer.context("missing Client key")?;
            if let Some(route) = client_routes(&keys.routes)?.get_mut(&id) {
                route.key = Some(key);
            }
            Ok((channel, key, keys.connection(key, &shutdown)))
        })
        .await?
    }
}

struct Encrypted {
    shutdown: CancellationToken,
    peer: Peer,
    channel: noise::Channel,
}
impl FrameWriter for Encrypted {
    async fn write_frame(&mut self, frame: Frame) -> bool {
        self.write_records(frame, "reply").await
    }
    async fn write_notification(&mut self, frame: Frame) -> bool {
        self.write_records(frame, "notification").await
    }
}
impl Encrypted {
    async fn write_records(&mut self, frame: Frame, path: &'static str) -> bool {
        let Ok(records) = self.channel.send(&frame) else {
            return false;
        };
        for record in records {
            if !self.peer.send_record(record, &self.shutdown, path).await {
                return false;
            }
        }
        true
    }
}
impl Channel for Encrypted {
    type Control = std::convert::Infallible;
    async fn next_frame(&mut self) -> Option<Incoming<Self::Control>> {
        loop {
            let data = self.peer.rx.recv().await?;
            if let Some(frame) = self.channel.receive(&data).ok()? {
                return Some(Incoming::Text(String::from_utf8(frame).ok()?));
            }
        }
    }
    async fn control(&mut self, event: Self::Control) -> bool {
        match event {}
    }
    async fn close(&mut self) {
        // A refusal ends the remote record stream on a graceful disconnect.
        if !self
            .peer
            .send_record(vec![0], &self.shutdown, "close")
            .await
            && self.shutdown.is_cancelled()
        {
            drop(self.peer.out.send(Write::Abort(self.peer.id)).await);
        }
    }
}

pub(super) fn spawn(state: &ServerState, conn_tasks: &mut tokio::task::JoinSet<()>) {
    spawn_at(state, conn_tasks, std::env::var_os("ZAINO_RELAY_URL"));
}
fn spawn_at(
    state: &ServerState,
    conn_tasks: &mut tokio::task::JoinSet<()>,
    address: Option<std::ffi::OsString>,
) {
    let state = state.clone();
    conn_tasks.spawn(async move {
        let started = tokio::select! {
            () = state.shutdown.cancelled() => return,
            result = Box::pin(start(state.paths.data_dir(),address)) => result,
        };
        match started {
            Ok(Some(relay)) => {
                if relay.supervise(state).await.is_err() {
                    tracing::warn!("Relay disconnected");
                }
            }
            Ok(None) => {}
            Err(_) => tracing::error!("Relay startup failed"),
        }
    });
}
