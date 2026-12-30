//! Noise XK with a pinned Daemon and an encrypted final Client credential.
use snow::{Builder, HandshakeState, TransportState};

/// The only supported Relay protocol.
pub const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_SHA256";
const MAX: usize = 65535;

/// A fatal protocol or authorization failure.
#[derive(Debug, thiserror::Error)]
#[error("Noise channel rejected")]
pub struct Rejected;

impl From<snow::Error> for Rejected {
    fn from(_: snow::Error) -> Self {
        Self
    }
}

fn builder<'a>() -> Result<Builder<'a>, Rejected> {
    Ok(Builder::new(PATTERN.parse()?))
}

/// Generate a static identity for persistent storage.
pub fn generate_keypair() -> Result<snow::Keypair, Rejected> {
    Ok(builder()?.generate_keypair()?)
}

fn write(state: &mut HandshakeState, data: &[u8]) -> Result<Vec<u8>, Rejected> {
    if data.len() > MAX - 64 {
        return Err(Rejected);
    }
    let mut buf = vec![0; MAX];
    let n = state.write_message(data, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Initiator waiting for a Daemon reply.
pub struct Client(HandshakeState);
impl Client {
    /// Start a fresh handshake with the pinned public key.
    pub fn start(private: &[u8], pin: &[u8]) -> Result<(Self, Vec<u8>), Rejected> {
        let mut state = builder()?
            .local_private_key(private)?
            .remote_public_key(pin)?
            .build_initiator()?;
        let hello = write(&mut state, &[])?;
        Ok((Self(state), hello))
    }
    /// Send the returned final message before any records. Use None for reconnects.
    pub fn finish(
        mut self,
        reply: &[u8],
        secret: Option<&[u8]>,
    ) -> Result<(Channel, Vec<u8>), Rejected> {
        if reply.len() != 48 || secret.is_some_and(<[u8]>::is_empty) {
            return Err(Rejected);
        }
        self.0.read_message(reply, &mut [])?;
        let finish = write(&mut self.0, secret.unwrap_or_default())?;
        Ok((Channel::new(self.0, None)?, finish))
    }
}

struct Exchange {
    hello: Vec<u8>,
    reply: Vec<u8>,
}

/// Responder for a single connection.
pub struct Daemon {
    state: Option<HandshakeState>,
    exchange: Option<Exchange>,
}
impl Daemon {
    /// Create a responder with the persistent private key.
    pub fn new(private: &[u8]) -> Result<Self, Rejected> {
        Ok(Self {
            state: Some(builder()?.local_private_key(private)?.build_responder()?),
            exchange: None,
        })
    }
    /// Authenticate the initial hello and return the response.
    pub fn hello(&mut self, hello: &[u8]) -> Result<Vec<u8>, Rejected> {
        let mut state = self.state.take().ok_or(Rejected)?;
        if let Some(exchange) = &self.exchange {
            if exchange.hello != hello {
                return Err(Rejected);
            }
            self.state = Some(state);
            return Ok(exchange.reply.clone());
        }
        if hello.len() != 48 {
            return Err(Rejected);
        }
        state.read_message(hello, &mut [])?;
        let reply = write(&mut state, &[])?;
        self.exchange = Some(Exchange {
            hello: hello.to_vec(),
            reply: reply.clone(),
        });
        self.state = Some(state);
        Ok(reply)
    }
    /// Check the authenticated static key and optional pairing secret before enabling RPC.
    pub fn accept(
        self,
        finish: &[u8],
        authorize: impl FnOnce(&[u8; 32], Option<&[u8]>) -> bool,
    ) -> Result<Channel, Rejected> {
        let mut state = self.state.ok_or(Rejected)?;
        if self.exchange.is_none() || !(64..=MAX).contains(&finish.len()) {
            return Err(Rejected);
        }
        let mut data = vec![0; finish.len()];
        let n = state.read_message(finish, &mut data)?;
        let key = state
            .get_remote_static()
            .ok_or(Rejected)?
            .try_into()
            .map_err(|_| Rejected)?;
        if !authorize(key, (n > 0).then_some(&data[..n])) {
            return Err(Rejected);
        }
        Channel::new(state, self.exchange)
    }
}

/// Ordered bidirectional record stream.
pub struct Channel {
    partial: Option<(usize, Vec<u8>)>,
    transport: Option<TransportState>,
    exchange: Option<Exchange>,
}
impl Channel {
    fn new(state: HandshakeState, exchange: Option<Exchange>) -> Result<Self, Rejected> {
        Ok(Self {
            partial: None,
            transport: Some(state.into_transport_mode()?),
            exchange,
        })
    }
}

impl Channel {
    /// Confirm authorization before the Client can issue any RPC.
    pub fn confirmation(&mut self) -> Result<Vec<u8>, Rejected> {
        let mut record = vec![0; 16];
        self.transport
            .as_mut()
            .ok_or(Rejected)?
            .write_message(&[], &mut record)?;
        Ok(record)
    }

    /// Require a fresh authenticated empty record from the pinned Daemon.
    pub fn verify_confirmation(&mut self, record: &[u8]) -> Result<(), Rejected> {
        if record.len() != 16 {
            return Err(Rejected);
        }
        self.transport
            .as_mut()
            .ok_or(Rejected)?
            .read_message(record, &mut [])?;
        Ok(())
    }

    /// Replay the cached Daemon reply only for the original hello.
    pub fn hello(&mut self, hello: &[u8]) -> Result<Vec<u8>, Rejected> {
        let transport = self.transport.take().ok_or(Rejected)?;
        let exchange = self
            .exchange
            .as_ref()
            .filter(|e| e.hello == hello)
            .ok_or(Rejected)?;
        self.transport = Some(transport);
        Ok(exchange.reply.clone())
    }
}
const HEADER: usize = 6;
const CHUNK: usize = MAX - 16 - HEADER;
const RPC: u8 = 1;
const FIRST: u8 = 1;
const LAST: u8 = 2;

impl Channel {
    /// Encrypt a complete frame. Deliver the records in order without interleaving.
    pub fn send(&mut self, frame: &crate::Frame) -> Result<Vec<Vec<u8>>, Rejected> {
        let mut transport = self.transport.take().ok_or(Rejected)?;
        let bytes: &[u8] = frame.as_ref();
        let total = u32::try_from(bytes.len()).map_err(|_| Rejected)?;
        let chunks = bytes.chunks(CHUNK);
        let count = chunks.len();
        let mut records = Vec::with_capacity(count);
        for (i, chunk) in chunks.enumerate() {
            let mut plain = Vec::with_capacity(HEADER + chunk.len());
            let flags = if i == 0 { FIRST } else { 0 } | if i + 1 == count { LAST } else { 0 };
            plain.extend([RPC, flags]);
            plain.extend(total.to_be_bytes());
            plain.extend(chunk);
            let mut record = vec![0; plain.len() + 16];
            transport.write_message(&plain, &mut record)?;
            records.push(record);
        }
        self.transport = Some(transport);
        Ok(records)
    }

    /// Return the unchanged JSON bytes only when complete. Any error closes both directions.
    pub fn receive(&mut self, record: &[u8]) -> Result<Option<Vec<u8>>, Rejected> {
        let mut transport = self.transport.take().ok_or(Rejected)?;
        if !(HEADER + 17..=MAX).contains(&record.len()) {
            return Err(Rejected);
        }
        let mut plain = vec![0; record.len() - 16];
        transport.read_message(record, &mut plain)?;
        let [RPC, flags, a, b, c, d, body @ ..] = plain.as_slice() else {
            return Err(Rejected);
        };
        let total = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        if total > crate::MAX_FRAME_SIZE_BYTES || *flags > FIRST | LAST {
            return Err(Rejected);
        }
        let mut bytes = match self.partial.take() {
            None if flags & FIRST != 0 => Vec::with_capacity(total),
            Some((expected, data)) if flags & FIRST == 0 && expected == total => data,
            _ => return Err(Rejected),
        };
        let length = bytes.len() + body.len();
        if length > total || (length == total) != (flags & LAST != 0) {
            return Err(Rejected);
        }
        bytes.extend(body);
        self.transport = Some(transport);
        if length == total {
            Ok(Some(bytes))
        } else {
            self.partial = Some((total, bytes));
            Ok(None)
        }
    }
}
