use std::{
    io::ErrorKind,
    net::{Ipv6Addr, SocketAddr},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::models::{FinishedAuthorization, PendingAuthorization};

const MAX_REQUEST_HEAD_BYTES: usize = 8 * 1024;
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_CONCURRENT_CONNECTIONS: usize = 32;

#[derive(thiserror::Error, Debug)]
pub enum ProcessAuthorizationError {
    #[error("An I/O error occurred: {0}")]
    IoError(#[from] std::io::Error),
    #[error("Microsoft sign-in did not complete. Please try again.")]
    ProviderRejected,
    #[error("The response did not include an authorization code")]
    MissingCode,
    #[error("Microsoft sign-in timed out. Please try again.")]
    TimedOut,
}

/// Ephemeral loopback OAuth redirect receiver (`http://localhost:<port>/`).
pub struct CallbackServer {
    listener: TcpListener,
    ipv6_listener: Option<TcpListener>,
    port: u16,
}

impl CallbackServer {
    pub async fn bind() -> Result<Self, ProcessAuthorizationError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        // Keep the registered localhost URI and accept browsers that resolve it to ::1 first.
        let ipv6_listener = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(listener) => Some(listener),
            Err(error) if error.kind() == ErrorKind::AddrInUse => return Err(error.into()),
            Err(_) => None,
        };
        log::info!("Started local auth redirect listener on port {port}");
        Ok(Self {
            listener,
            ipv6_listener,
            port,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://localhost:{}/", self.port())
    }

    pub async fn wait_for_authorization(
        self,
        pending: PendingAuthorization,
    ) -> Result<FinishedAuthorization, ProcessAuthorizationError> {
        tokio::time::timeout(SIGN_IN_TIMEOUT, self.wait_loop(pending))
            .await
            .map_err(|_| ProcessAuthorizationError::TimedOut)?
    }

    async fn wait_loop(
        self,
        pending: PendingAuthorization,
    ) -> Result<FinishedAuthorization, ProcessAuthorizationError> {
        // Every connection is read in its own task, so an idle socket (such as a browser's speculative
        // preconnect) cannot hold up the real callback. Dropping the set aborts the remaining readers.
        let (callbacks_tx, mut callbacks_rx) =
            tokio::sync::mpsc::channel::<(String, TcpStream)>(MAX_CONCURRENT_CONNECTIONS);
        let mut connections = tokio::task::JoinSet::new();

        loop {
            let accepted = tokio::select! {
                result = self.listener.accept() => result,
                result = accept_optional(self.ipv6_listener.as_ref()) => result,
                Some((query, mut stream)) = callbacks_rx.recv() => {
                    match handle_callback(&pending, &query, &mut stream).await {
                        Some(Ok(code)) => return Ok(FinishedAuthorization { pending, code }),
                        Some(Err(error)) => return Err(error),
                        None => continue,
                    }
                },
            };

            while connections.try_join_next().is_some() {}

            match accepted {
                Ok((stream, _addr)) => {
                    if connections.len() >= MAX_CONCURRENT_CONNECTIONS {
                        log::warn!("Dropped a sign-in callback connection: too many open connections");
                        continue;
                    }
                    connections.spawn(read_callback(stream, callbacks_tx.clone()));
                },
                // A client that gave up before its connection was accepted does not end the sign-in.
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::Interrupted
                    ) =>
                {
                    log::debug!("Retrying sign-in callback accept after a transient error: {error}");
                },
                Err(error) => return Err(error.into()),
            }
        }
    }
}

async fn accept_optional(listener: Option<&TcpListener>) -> std::io::Result<(TcpStream, SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Reads one request, answers anything that is not `GET /` itself, and forwards the callback's query
/// string to the sign-in loop together with the stream for its response.
async fn read_callback(mut stream: TcpStream, callbacks: tokio::sync::mpsc::Sender<(String, TcpStream)>) {
    let Some(request_bytes) = read_request_head(&mut stream).await else {
        return;
    };

    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    if !matches!(req.parse(&request_bytes), Ok(httparse::Status::Complete(_))) {
        let _ = write_raw(
            &mut stream,
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        return;
    }

    let target = req.path.unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if req.method != Some("GET") || path != "/" {
        let _ =
            write_raw(&mut stream, b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        return;
    }

    let _ = callbacks.send((query.to_owned(), stream)).await;
}

/// Responds to a `GET /` callback. Returns `None` to keep waiting, or the sign-in outcome.
async fn handle_callback(
    pending: &PendingAuthorization,
    query: &str,
    stream: &mut TcpStream,
) -> Option<Result<String, ProcessAuthorizationError>> {
    let mut rejected = false;
    let mut code = None;
    let mut state = None;

    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*key {
            "error" if !value.is_empty() => rejected = true,
            "code" if !value.is_empty() && code.is_none() => code = Some(value.into_owned()),
            "state" if !value.is_empty() && state.is_none() => state = Some(value.into_owned()),
            _ => {},
        }
    }

    // Require an exact state match; ignore stale tabs or stray probes instead of aborting the active sign-in.
    if state.as_deref() != Some(pending.csrf_token.secret().as_str()) {
        log::warn!("Ignored sign-in callback with missing or mismatched state");
        let response = create_response(
            "Sign-in expired",
            "This browser tab does not match the active sign-in request. Return to Aurora Launcher and try again.",
            true,
        );
        let _ = write_raw(stream, response.as_bytes()).await;
        return None;
    }

    if rejected {
        let response = create_response("Sign-in did not complete", "Return to Aurora Launcher and try again.", true);
        let _ = write_raw(stream, response.as_bytes()).await;
        return Some(Err(ProcessAuthorizationError::ProviderRejected));
    }

    let Some(code) = code else {
        let response = create_response(
            "Sign-in incomplete",
            "Microsoft did not return an authorization code. Return to Aurora Launcher and try again.",
            true,
        );
        let _ = write_raw(stream, response.as_bytes()).await;
        return Some(Err(ProcessAuthorizationError::MissingCode));
    };

    let response =
        create_response("Sign-in complete", "You may now close this tab and return to Aurora Launcher.", false);
    let _ = write_raw(stream, response.as_bytes()).await;

    Some(Ok(code))
}

async fn read_request_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 512];
    let result = tokio::time::timeout(CONNECTION_READ_TIMEOUT, async {
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > MAX_REQUEST_HEAD_BYTES {
                return None;
            }
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                return Some(buf);
            }
        }
    })
    .await;
    result.ok().flatten()
}

async fn write_raw(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

fn create_response(main: &'static str, secondary: &'static str, error: bool) -> String {
    let status = if error { "400 Bad Request" } else { "200 OK" };

    let body = format!(include_str!("auth_page.html"), main, secondary);
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=UTF-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticator::Authenticator;

    async fn send_raw(host: &str, port: u16, raw: &str) -> String {
        let mut stream = TcpStream::connect((host, port)).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn ignores_stale_or_missing_state_and_returns_200_on_success() {
        let server = CallbackServer::bind().await.unwrap();
        let port = server.port();
        let host = if server.ipv6_listener.is_some() {
            "::1"
        } else {
            "127.0.0.1"
        };
        let redirect_uri = server.redirect_uri();
        assert_eq!(redirect_uri, format!("http://localhost:{port}/"));

        let mut auth = Authenticator::new(reqwest::Client::new());
        let pending = auth.create_authorization(&redirect_uri);
        let expected_state = pending.csrf_token.secret().clone();

        let waiter = tokio::spawn(async move { server.wait_for_authorization(pending).await });

        // Favicon returns 404 and does not abort sign-in.
        let favicon = send_raw("127.0.0.1", port, "GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(favicon.starts_with("HTTP/1.1 404"));

        // Missing or wrong state returns 400 and does not abort sign-in.
        let no_state = send_raw(host, port, "GET /?code=abc HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(no_state.starts_with("HTTP/1.1 400"));
        let wrong_state =
            send_raw(host, port, "GET /?error=access_denied&state=wrong HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(wrong_state.starts_with("HTTP/1.1 400"));

        // Matching state returns 200 OK and delivers the authorization code.
        let ok = send_raw(
            host,
            port,
            &format!("GET /?code=GOOD_CODE&state={expected_state} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        )
        .await;
        assert!(ok.starts_with("HTTP/1.1 200 OK"));
        assert!(ok.contains("Sign-in complete"));

        let finished = waiter.await.unwrap().unwrap();
        assert_eq!(finished.code, "GOOD_CODE");
    }

    #[tokio::test]
    async fn idle_preconnect_socket_does_not_delay_the_callback() {
        let server = CallbackServer::bind().await.unwrap();
        let port = server.port();
        let mut auth = Authenticator::new(reqwest::Client::new());
        let pending = auth.create_authorization(&server.redirect_uri());
        let expected_state = pending.csrf_token.secret().clone();
        let waiter = tokio::spawn(server.wait_for_authorization(pending));

        // Browsers open speculative connections that send nothing; keep them open on both stacks.
        let _idle_v4 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let _idle_v6 = TcpStream::connect(("::1", port)).await.ok();
        tokio::task::yield_now().await;

        let ok = tokio::time::timeout(
            Duration::from_secs(3),
            send_raw(
                "127.0.0.1",
                port,
                &format!("GET /?code=FAST_CODE&state={expected_state} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
            ),
        )
        .await
        .expect("the callback must not wait behind an idle connection");
        assert!(ok.starts_with("HTTP/1.1 200 OK"));

        let finished = tokio::time::timeout(Duration::from_secs(3), waiter).await.unwrap().unwrap().unwrap();
        assert_eq!(finished.code, "FAST_CODE");
    }

    #[tokio::test]
    async fn matching_provider_error_does_not_expose_callback_details() {
        let server = CallbackServer::bind().await.unwrap();
        let port = server.port();
        let mut auth = Authenticator::new(reqwest::Client::new());
        let pending = auth.create_authorization(&server.redirect_uri());
        let expected_state = pending.csrf_token.secret().clone();
        let waiter = tokio::spawn(server.wait_for_authorization(pending));

        let response = send_raw(
            "localhost",
            port,
            &format!("GET /?error=private-code&error_description=private-description&state={expected_state} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        ).await;
        assert!(response.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(!response.contains("private-"));
        let error = waiter.await.unwrap().unwrap_err();
        assert!(matches!(error, ProcessAuthorizationError::ProviderRejected));
        assert!(!error.to_string().contains("private-"));
    }
}
