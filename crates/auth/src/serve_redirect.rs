use std::{error::Error, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;

use crate::models::{FinishedAuthorization, PendingAuthorization};

const MAX_REQUEST_HEAD_BYTES: usize = 8 * 1024;
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(10);
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(thiserror::Error, Debug)]
pub enum ProcessAuthorizationError {
    #[error("Unable to start local sign-in listener: {0}")]
    StartServer(Box<dyn Error + Send + Sync + 'static>),
    #[error("An I/O error occurred: {0}")]
    IoError(#[from] std::io::Error),
    #[error("Microsoft sign-in failed: {0}")]
    ServersideError(String),
    #[error("Unable to parse HTTP request: {0}")]
    HttpParseError(#[from] httparse::Error),
    #[error("The response did not include an authorization code")]
    MissingCode,
    #[error("Microsoft sign-in timed out. Please try again.")]
    TimedOut,
    #[error("Cancelled by user")]
    CancelledByUser,
}

/// Ephemeral loopback OAuth redirect receiver (`http://localhost:<port>/`).
pub struct CallbackServer {
    listener: TcpListener,
    port: u16,
}

impl CallbackServer {
    pub async fn bind() -> Result<Self, ProcessAuthorizationError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        log::info!("Started local auth redirect listener on 127.0.0.1:{port}");
        Ok(Self { listener, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://localhost:{}/", self.port)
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
        let base_url = format!("http://localhost:{}", self.port);
        loop {
            let (mut stream, _addr) = self.listener.accept().await?;

            let Some(request_bytes) = read_request_head(&mut stream).await else {
                continue;
            };

            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut req = httparse::Request::new(&mut headers);
            if !matches!(req.parse(&request_bytes), Ok(httparse::Status::Complete(_))) {
                let _ = write_raw(
                    &mut stream,
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
                continue;
            }

            let Some(path) = req.path else {
                let _ =
                    write_raw(&mut stream, b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                continue;
            };
            if req.method != Some("GET") {
                let _ =
                    write_raw(&mut stream, b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                continue;
            }

            let Ok(url) = Url::parse(&format!("{base_url}{path}")) else {
                let _ = write_raw(
                    &mut stream,
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
                continue;
            };

            if url.path() != "/" {
                let _ =
                    write_raw(&mut stream, b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                continue;
            }

            let mut error = None;
            let mut error_description = None;
            let mut code = None;
            let mut state = None;

            for (key, value) in url.query_pairs() {
                match &*key {
                    "error" if !value.is_empty() && error.is_none() => error = Some(value.into_owned()),
                    "error_description" if !value.is_empty() && error_description.is_none() => {
                        error_description = Some(value.into_owned())
                    },
                    "code" if !value.is_empty() && code.is_none() => code = Some(value.into_owned()),
                    "state" if !value.is_empty() && state.is_none() => state = Some(value.into_owned()),
                    _ => {},
                }
            }

            if let Some(error) = error {
                let detail = error_description.as_deref().unwrap_or("");
                let response = create_response("Sign-in did not complete", detail, true);
                let _ = write_raw(&mut stream, response.as_bytes()).await;
                let full_error = if detail.is_empty() {
                    error
                } else {
                    format!("{error}: {detail}")
                };
                return Err(ProcessAuthorizationError::ServersideError(full_error));
            }

            // Require an exact state match; ignore stale tabs or stray probes instead of aborting the active sign-in.
            if state.as_deref() != Some(pending.csrf_token.secret().as_str()) {
                log::warn!("Ignored sign-in callback with missing or mismatched state");
                let response = create_response(
                    "Sign-in expired",
                    "This browser tab does not match the active sign-in request. Return to Aurora Launcher and try again.",
                    true,
                );
                let _ = write_raw(&mut stream, response.as_bytes()).await;
                continue;
            }

            let Some(code) = code else {
                let response = create_response(
                    "Sign-in incomplete",
                    "Microsoft did not return an authorization code. Return to Aurora Launcher and try again.",
                    true,
                );
                let _ = write_raw(&mut stream, response.as_bytes()).await;
                return Err(ProcessAuthorizationError::MissingCode);
            };

            let response =
                create_response("Sign-in complete", "You may now close this tab and return to Aurora Launcher.", false);
            let _ = write_raw(&mut stream, response.as_bytes()).await;

            return Ok(FinishedAuthorization { pending, code });
        }
    }
}

async fn read_request_head(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 512];
    let result = tokio::time::timeout(CONNECTION_READ_TIMEOUT, async {
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                return Some(buf);
            }
            if buf.len() > MAX_REQUEST_HEAD_BYTES {
                return None;
            }
        }
    })
    .await;
    result.ok().flatten()
}

async fn write_raw(stream: &mut tokio::net::TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars().take(300) {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn create_response(main: &str, secondary: &str, error: bool) -> String {
    let status = if error { "400 Bad Request" } else { "200 OK" };

    let body = format!(include_str!("auth_page.html"), escape_html(main), escape_html(secondary));
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticator::Authenticator;

    async fn send_raw(port: u16, raw: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn ignores_stale_or_missing_state_and_returns_200_on_success() {
        let server = CallbackServer::bind().await.unwrap();
        let port = server.port();
        let redirect_uri = server.redirect_uri();
        assert_eq!(redirect_uri, format!("http://localhost:{port}/"));

        let mut auth = Authenticator::new(reqwest::Client::new());
        let pending = auth.create_authorization(&redirect_uri);
        let expected_state = pending.csrf_token.secret().clone();

        let waiter = tokio::spawn(async move { server.wait_for_authorization(pending).await });

        // Favicon returns 404 and does not abort sign-in.
        let favicon = send_raw(port, "GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(favicon.starts_with("HTTP/1.1 404"));

        // Missing or wrong state returns 400 and does not abort sign-in.
        let no_state = send_raw(port, "GET /?code=abc HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(no_state.starts_with("HTTP/1.1 400"));
        let wrong_state = send_raw(port, "GET /?code=abc&state=wrong HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
        assert!(wrong_state.starts_with("HTTP/1.1 400"));

        // Matching state returns 200 OK and delivers the authorization code.
        let ok = send_raw(
            port,
            &format!("GET /?code=GOOD_CODE&state={expected_state} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        )
        .await;
        assert!(ok.starts_with("HTTP/1.1 200 OK"));
        assert!(ok.contains("Sign-in complete"));

        let finished = waiter.await.unwrap().unwrap();
        assert_eq!(finished.code, "GOOD_CODE");
    }

    #[test]
    fn escapes_html_in_error_responses() {
        let response = create_response("Err", "<script>alert(1)</script>", true);
        assert!(response.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(!response.contains("<script>"));
        assert!(response.contains("&lt;script&gt;"));
    }
}
