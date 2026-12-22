//! What every HTTP listener of the agent shares: how many connections it
//! holds, how long it waits for a client, and how large a body it takes.
//! Anything that reaches the port can open connections, so a client that
//! stalls or sends a body that unpacks without end must not cost the agent
//! its memory or its file descriptors.

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Body;
use hyper::StatusCode;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Connections one listener holds at a time; more wait in the kernel's queue.
pub const MAX_CONNECTIONS: usize = 1024;
/// Longer than the 60 seconds a proxy usually keeps an idle connection, so
/// the proxy closes it first and never sends into a closed one.
pub const IDLE: Duration = Duration::from_secs(75);
/// A whole body has to arrive within this.
pub const BODY: Duration = Duration::from_secs(30);

/// The runtime of a listener: sockets and the timers of the limits above.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
}

/// The next connection, once there is room for it. The permit is its place.
pub async fn accept(
    listener: &TcpListener,
    room: &Arc<Semaphore>,
) -> (TcpStream, SocketAddr, Option<OwnedSemaphorePermit>) {
    let permit = Arc::clone(room).acquire_owned().await.ok();
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => return (stream, peer, permit),
            // Out of file descriptors, mostly: it does not pass by itself in
            // the next instant, and trying at once would only burn CPU.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// An HTTP/1 server that closes a connection idle or stalled for `idle`.
pub fn http1(idle: Duration) -> hyper::server::conn::http1::Builder {
    let mut b = hyper::server::conn::http1::Builder::new();
    b.timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(idle);
    b
}

/// An HTTP/2 server that finds peers that are gone.
pub fn http2() -> hyper::server::conn::http2::Builder<hyper_util::rt::TokioExecutor> {
    let mut b = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new());
    b.timer(hyper_util::rt::TokioTimer::new())
        .keep_alive_interval(Duration::from_secs(60))
        .keep_alive_timeout(Duration::from_secs(20));
    b
}

/// The whole body, or the status to refuse it with.
pub async fn body<B>(body: B, limit: usize, within: Duration) -> Result<Bytes, StatusCode>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match tokio::time::timeout(within, http_body_util::Limited::new(body, limit).collect()).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(_)) => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

/// Unpacks gzip up to `limit` bytes; None when it is not gzip or holds more.
pub fn gunzip(b: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(b)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() <= limit).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_body_that_unpacks_past_the_limit_is_refused() {
        let body = crate::export::gzip(&vec![0u8; 1 << 20]);
        assert!(body.len() < 64 << 10);
        assert_eq!(gunzip(&body, 1 << 20).unwrap().len(), 1 << 20);
        assert!(gunzip(&body, (1 << 20) - 1).is_none());
        assert!(gunzip(b"not gzip", 1 << 20).is_none());
    }

    #[test]
    fn a_stalled_client_is_let_go() {
        let rt = runtime().unwrap();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            rt.block_on(async move {
                let room = Arc::new(Semaphore::new(1));
                loop {
                    let (stream, _, permit) = accept(&listener, &room).await;
                    tokio::spawn(async move {
                        let _permit = permit;
                        let svc = hyper::service::service_fn(
                            |req: hyper::Request<hyper::body::Incoming>| async {
                                let status =
                                    match body(req.into_body(), 10, Duration::from_millis(200))
                                        .await
                                    {
                                        Ok(_) => StatusCode::OK,
                                        Err(status) => status,
                                    };
                                Ok::<_, std::convert::Infallible>(
                                    hyper::Response::builder()
                                        .status(status)
                                        .body(http_body_util::Empty::<Bytes>::new())
                                        .unwrap(),
                                )
                            },
                        );
                        let _ = http1(Duration::from_millis(200))
                            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                            .await;
                    });
                }
            })
        });
        let send = |bytes: &[u8]| {
            let mut c = std::net::TcpStream::connect(addr).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            c.write_all(bytes).unwrap();
            let mut answer = String::new();
            // Returns only once the server closes the connection.
            c.read_to_string(&mut answer).unwrap();
            answer
        };
        // Half a header, half a body, one too large; then one that is fine,
        // with room for a single connection, so each before it was let go.
        send(b"POST / HTTP/1.1\r\nHos");
        assert!(
            send(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nab")
                .starts_with("HTTP/1.1 408")
        );
        assert!(
            send(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 11\r\n\r\nabcdefghijk")
                .starts_with("HTTP/1.1 413")
        );
        assert!(
            send(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\n\r\nab")
                .starts_with("HTTP/1.1 200")
        );
    }
}
