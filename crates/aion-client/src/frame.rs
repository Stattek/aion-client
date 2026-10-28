//! u16-length framing shared by all three servers (the length includes its own two bytes).

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{ClientError, Result};

/// Reads one frame and returns its body (without the length field).
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut len = [0u8; 2];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(ClientError::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u16::from_le_bytes(len) as usize;
    if len < 2 {
        return Err(ClientError::Unexpected(format!("frame length {len}")));
    }
    let mut body = vec![0u8; len - 2];
    r.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            ClientError::Closed
        } else {
            e.into()
        }
    })?;
    Ok(body)
}

/// Writes one frame: u16 length (body + 2) followed by the body.
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> Result<()> {
    let mut out = Vec::with_capacity(body.len() + 2);
    out.extend_from_slice(&((body.len() + 2) as u16).to_le_bytes());
    out.extend_from_slice(body);
    w.write_all(&out).await?;
    Ok(())
}
