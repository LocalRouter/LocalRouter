//! Accepting connections, shared by the proxy listeners.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};

/// Pause after an error that the next accept would meet as well.
const PAUSE: Duration = Duration::from_secs(1);

/// The next connection. Without free file descriptors the waiting connection
/// stays in the backlog and every accept fails at once, so the loop pauses
/// instead of spinning. Cancel-safe.
pub(crate) async fn accept(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    retrying(|| listener.accept()).await
}

async fn retrying<T, F>(mut accept: impl FnMut() -> F) -> T
where
    F: Future<Output = io::Result<T>>,
{
    loop {
        match accept().await {
            Ok(accepted) => return accepted,
            // This connection failed; the next one is unaffected.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) => {}
            Err(e) => {
                tracing::warn!("proxy accept error: {e}");
                tokio::time::sleep(PAUSE).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn errors_that_persist_are_retried_after_a_pause() {
        let started = tokio::time::Instant::now();
        // EMFILE twice, a connection aborted by its client, then success.
        let mut results = vec![
            Ok(7),
            Err(io::ErrorKind::ConnectionAborted.into()),
            Err(io::Error::from_raw_os_error(24)),
            Err(io::Error::from_raw_os_error(24)),
        ];
        let accepted = retrying(|| std::future::ready(results.pop().unwrap())).await;
        assert_eq!(accepted, 7);
        assert_eq!(started.elapsed(), 2 * PAUSE);
    }
}
