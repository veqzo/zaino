use futures_util::{SinkExt, StreamExt};
use ring::signature::KeyPair;
use tokio::net::TcpListener;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use zaino_relay::{connect_client, connect_daemon, identity, serve};

async fn server(token: Option<String>) -> anyhow::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    tokio::spawn(serve(listener, token));
    Ok(url)
}

#[tokio::test]
async fn routes_only_to_addressed_peer() -> anyhow::Result<()> {
    let url = server(None).await?;
    let first_key = identity(&[1; 32])?;
    let second_key = identity(&[2; 32])?;
    let mut first = connect_daemon(&url, None, &first_key).await?;
    let mut second = connect_daemon(&url, None, &second_key).await?;
    let mut alice = connect_client(&url, None, first.id()).await?;
    let mut bob = connect_client(&url, None, first.id()).await?;
    let mut carol = connect_client(&url, None, second.id()).await?;
    for (client, value) in [(&mut alice, 1), (&mut bob, 2), (&mut carol, 3)] {
        let daemon = if value == 3 { &mut second } else { &mut first };
        client.send(client.client_id(), &[value]).await?;
        let (id, data) = daemon.recv().await?;
        assert_eq!(data, [value]);
        assert_eq!(id, client.client_id());
        daemon.send(id, &data).await?;
    }
    assert_eq!(carol.recv().await?.1, [3]);
    assert_eq!(bob.recv().await?.1, [2]);
    assert_eq!(alice.recv().await?.1, [1]);
    Ok(())
}

#[tokio::test]
async fn foreign_key_cannot_claim_known_id() -> anyhow::Result<()> {
    let url = server(None).await?;
    let owner = identity(&[1; 32])?;
    let foreign = identity(&[2; 32])?;
    let (mut ws, _) = connect_async(&url).await?;
    let mut claim = vec![1];
    claim.extend(owner.public_key().as_ref());
    ws.send(Message::binary(claim)).await?;
    let challenge = ws
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing challenge"))??
        .into_data();
    assert_eq!(challenge.len(), 32);
    ws.send(Message::binary(foreign.sign(&challenge).as_ref().to_vec()))
        .await?;
    assert!(!matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
    let _registered = connect_daemon(&url, None, &owner).await?;
    assert!(connect_daemon(&url, None, &owner).await.is_err());
    Ok(())
}

#[tokio::test]
async fn token_required_for_both_roles() -> anyhow::Result<()> {
    let token = Some("synthetic");
    let url = server(token.map(String::from)).await?;
    let key = identity(&[1; 32])?;
    for bad in [None, Some("incorrect")] {
        assert!(connect_daemon(&url, bad, &key).await.is_err());
    }
    let daemon = connect_daemon(&url, token, &key).await?;
    for bad in [None, Some("incorrect")] {
        assert!(connect_client(&url, bad, daemon.id()).await.is_err());
    }
    connect_client(&url, token, daemon.id()).await?;
    Ok(())
}

async fn pair() -> anyhow::Result<(zaino_relay::Connection, zaino_relay::Connection)> {
    let url = server(None).await?;
    let daemon = connect_daemon(&url, None, &identity(&[1; 32])?).await?;
    let client = connect_client(&url, None, daemon.id()).await?;
    Ok((daemon, client))
}

#[tokio::test]
async fn size_boundary() -> anyhow::Result<()> {
    let (mut daemon, mut client) = pair().await?;
    let payload = vec![42; 65536];
    client.send(client.client_id(), &payload).await?;
    assert_eq!(daemon.recv().await?.1, payload);
    client.send(client.client_id(), &vec![42; 65537]).await?;
    tokio::select! {
        msg = client.recv() => assert!(msg.is_err()),
        msg = daemon.recv() => anyhow::bail!("oversize delivered: {}",msg?.1.len())
    }
    Ok(())
}

#[tokio::test]
async fn rate_boundary() -> anyhow::Result<()> {
    let (mut daemon, mut client) = pair().await?;
    for n in 0..128 {
        client.send(client.client_id(), &[n]).await?;
        assert_eq!(daemon.recv().await?.1, [n]);
    }
    client.send(client.client_id(), &[128]).await?;
    tokio::select! {
        msg = client.recv() => assert!(msg.is_err()),
        msg = daemon.recv() => anyhow::bail!("above rate delivered: {:?}",msg?)
    }
    Ok(())
}

#[tokio::test]
async fn secure_connection_refuses_plaintext_endpoint() -> anyhow::Result<()> {
    let url = server(None).await?.replacen("ws://", "wss://", 1);
    assert!(
        connect_daemon(&url, None, &identity(&[1; 32])?)
            .await
            .is_err()
    );
    Ok(())
}
