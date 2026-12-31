//! One authenticated, full-duplex Noise connection per job. Only the short
//! crypto operations share a lock. No network I/O holds it across an await.
use anyhow::{Result, ensure};
use snow::{Builder, TransportState};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::{Duration, timeout},
};

pub const CHUNK: usize = 60 * 1024;
pub const REQUEST: u8 = 1;
pub const UPLOAD: u8 = 2;
pub const CLAIMED: u8 = 3;
pub const DATA: u8 = 4;
pub const CONTROL: u8 = 5;
pub const SEGMENT: u8 = 6;
pub const PLAYLIST: u8 = 7;
pub const LOG: u8 = 8;
pub const DONE: u8 = 9;
pub const ERROR: u8 = 10;
pub const STRIP_ASS: u8 = 11;

type Cipher = Arc<Mutex<TransportState>>;
pub struct Tx(OwnedWriteHalf, Cipher, Vec<u8>);
pub struct Rx(OwnedReadHalf, Cipher, Vec<u8>);

pub async fn connect(mut sock: TcpStream, key: &[u8; 32], client: bool) -> Result<(Tx, Rx)> {
    sock.set_nodelay(true)?;
    let builder = Builder::new("Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s".parse()?)
        .prologue(b"jrt-v1")?
        .psk(0, key)?;
    let mut noise = if client {
        builder.build_initiator()?
    } else {
        builder.build_responder()?
    };
    timeout(Duration::from_secs(10), async {
        // Both handshake messages contain an ephemeral key and an empty, authenticated payload.
        let mut buf = [0u8; 48];
        for send in [client, !client] {
            if send {
                let size = noise.write_message(&[], &mut buf)?;
                sock.write_all(&buf[..size]).await?;
            } else {
                sock.read_exact(&mut buf).await?;
                noise.read_message(&buf, &mut [])?;
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let state = Arc::new(Mutex::new(noise.into_transport_mode()?));
    let (read, write) = sock.into_split();
    Ok((
        Tx(write, state.clone(), vec![0; CHUNK + 19]),
        Rx(read, state, vec![0; CHUNK + 17]),
    ))
}

impl Tx {
    pub async fn send(&mut self, kind: u8, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= CHUNK, "oversize message");
        let mut plain = Vec::with_capacity(data.len() + 1);
        plain.push(kind);
        plain.extend_from_slice(data);
        let n = self
            .1
            .lock()
            .unwrap()
            .write_message(&plain, &mut self.2[2..])?;
        self.2[..2].copy_from_slice(&(n as u16).to_be_bytes());
        timeout(Duration::from_secs(60), self.0.write_all(&self.2[..n + 2])).await??;
        Ok(())
    }
}

impl Rx {
    pub async fn recv(&mut self) -> Result<(u8, Vec<u8>)> {
        let n = self.0.read_u16().await? as usize;
        ensure!((17..=CHUNK + 17).contains(&n), "invalid message length");
        self.0.read_exact(&mut self.2[..n]).await?;
        let mut plain = vec![0; n - 16];
        self.1
            .lock()
            .unwrap()
            .read_message(&self.2[..n], &mut plain)?;
        let kind = plain.remove(0);
        Ok((kind, plain))
    }
}
