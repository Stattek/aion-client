use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Proto(#[from] aion_proto::ProtoError),
    #[error("connection closed by the server")]
    Closed,
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("login failed: {0}")]
    LoginFailed(String),
    #[error("unexpected packet: {0}")]
    Unexpected(String),
}

pub type Result<T> = std::result::Result<T, ClientError>;
