use zaino_protocol::noise::{Client, Daemon, generate_keypair};

#[test]
fn authorize_after_client_proves_key() -> Result<(), Box<dyn std::error::Error>> {
    let c = generate_keypair()?;
    let d = generate_keypair()?;
    let (client, hello) = Client::start(&c.private, &d.public)?;
    let mut daemon = Daemon::new(&d.private)?;
    let reply = daemon.hello(&hello)?;
    let (_channel, finish) = client.finish(&reply, Some(b"synthetic"))?;
    let _accepted = daemon.accept(&finish, |key, secret| {
        key == c.public.as_slice() && secret == Some(b"synthetic".as_slice())
    })?;
    Ok(())
}

#[test]
fn retry_hello() -> Result<(), Box<dyn std::error::Error>> {
    let c = generate_keypair()?;
    let d = generate_keypair()?;
    let (client, hello) = Client::start(&c.private, &d.public)?;
    let mut daemon = Daemon::new(&d.private)?;
    let reply = daemon.hello(&hello)?;
    assert_eq!(reply, daemon.hello(&hello)?);
    let (_, finish) = client.finish(&reply, None)?;
    let mut channel = daemon.accept(&finish, |key, s| key == c.public.as_slice() && s.is_none())?;
    assert_eq!(reply, channel.hello(&hello)?);
    let (_, other) = Client::start(&c.private, &d.public)?;
    assert!(channel.hello(&other).is_err());
    assert!(channel.hello(&hello).is_err());
    Ok(())
}

use zaino_protocol::{Frame, noise::Channel};
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn connected() -> TestResult<(Channel, Channel)> {
    let c = generate_keypair()?;
    let d = generate_keypair()?;
    let (client, hello) = Client::start(&c.private, &d.public)?;
    let mut daemon = Daemon::new(&d.private)?;
    let (tx, finish) = client.finish(&daemon.hello(&hello)?, None)?;
    Ok((
        tx,
        daemon.accept(&finish, |key, s| key == c.public.as_slice() && s.is_none())?,
    ))
}

#[test]
fn round_trip() -> TestResult {
    let (mut client, mut daemon) = connected()?;
    let frame = Frame::encode(
        &serde_json::json!({"jsonrpc":"2.0","method":"ping","params":["a".repeat(150_000)]}),
        "ping",
    )?;
    let records = client.send(&frame)?;
    assert_eq!(records.len(), 3);
    let mut bytes = Vec::new();
    for record in records {
        assert!(record.len() <= 65535);
        if let Some(data) = daemon.receive(&record)? {
            bytes = data;
        }
    }
    assert_eq!(bytes, AsRef::<[u8]>::as_ref(&frame));
    let response = Frame::encode(
        &serde_json::json!({"jsonrpc":"2.0","id":1,"result":true}),
        "ping",
    )?;
    assert_eq!(
        client.receive(&daemon.send(&response)?[0])?.as_deref(),
        Some(response.as_ref())
    );
    Ok(())
}

#[test]
fn reject_invalid_records() -> TestResult {
    for case in ["repeat", "reorder", "reflect", "modify", "plain"] {
        let (mut client, mut daemon) = connected()?;
        let frame = Frame::encode("ping", "ping")?;
        let first = client.send(&frame)?.remove(0);
        let second = client.send(&frame)?.remove(0);
        let bad = match case {
            "repeat" => {
                daemon.receive(&first)?;
                first.clone()
            }
            "reorder" => second.clone(),
            "reflect" => daemon.send(&frame)?.remove(0),
            "modify" => {
                let mut b = first.clone();
                b[0] ^= 1;
                b
            }
            _ => b"ping".to_vec(),
        };
        assert!(daemon.receive(&bad).is_err(), "{case}");
        assert!(daemon.receive(&first).is_err());
        assert!(daemon.receive(&second).is_err());
        assert!(daemon.send(&frame).is_err());
    }
    Ok(())
}

#[test]
fn different_pattern_closes_responder() -> TestResult {
    let d = generate_keypair()?;
    let c = generate_keypair()?;
    let mut daemon = Daemon::new(&d.private)?;
    let mut nk = snow::Builder::new("Noise_NK_25519_ChaChaPoly_SHA256".parse()?)
        .remote_public_key(&d.public)?
        .build_initiator()?;
    let mut hello = [0; 48];
    nk.write_message(&[], &mut hello)?;
    assert!(daemon.hello(&hello).is_err());
    let (_, valid) = Client::start(&c.private, &d.public)?;
    assert!(daemon.hello(&valid).is_err());
    Ok(())
}

#[test]
fn oversized_authenticated_total_closes_channel() -> TestResult {
    let d = generate_keypair()?;
    let c = generate_keypair()?;
    let mut daemon = Daemon::new(&d.private)?;
    let mut client = snow::Builder::new(zaino_protocol::noise::PATTERN.parse()?)
        .local_private_key(&c.private)?
        .remote_public_key(&d.public)?
        .build_initiator()?;
    let mut hello = [0; 48];
    client.write_message(&[], &mut hello)?;
    client.read_message(&daemon.hello(&hello)?, &mut [])?;
    let mut finish = [0; 64];
    client.write_message(&[], &mut finish)?;
    let mut channel = daemon.accept(&finish, |_, _| true)?;
    let mut record = [0; 23];
    client
        .into_transport_mode()?
        .write_message(&[1, 1, 255, 255, 255, 255, 0], &mut record)?;
    assert!(channel.receive(&record).is_err());
    assert!(channel.hello(&hello).is_err());
    Ok(())
}
