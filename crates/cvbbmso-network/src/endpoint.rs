//! Reachability probe for the monitoring server.

use std::{error::Error, io, time::Duration};

use tokio::time::{sleep, timeout};
use url::Url;

use crate::NetworkError;

/// Reachability of the monitoring server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointState {
    /// The server answered a health request.
    Reachable,
    /// The server did not answer a health request.
    Unreachable,
}

/// Path of the health endpoint used for the probe.
const HEALTH_PATH: &str = "/api/health";

/// Upper bound for establishing a TCP and TLS connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Upper bound for the whole probe, including the connection and the response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

const RETRY_DELAY: Duration = Duration::from_millis(500);
const RETRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const RETRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(16);

/// Probes the health endpoint of `origin`.
/// Retries once after a timeout or a transient socket error.
///
/// # Errors
///
/// Returns [`NetworkError::Io`] when the HTTP client cannot be initialised.
/// Returns [`EndpointState::Unreachable`] when no HTTP response is received
/// within the probe budget or the origin uses an unsupported scheme.
pub(crate) async fn probe(origin: &Url) -> Result<EndpointState, NetworkError> {
    let Some(url) = health_url(origin) else {
        return Ok(EndpointState::Unreachable);
    };

    let attempts = async {
        let response = probe_client(CONNECT_TIMEOUT, REQUEST_TIMEOUT)?
            .get(url.clone())
            .send()
            .await;
        let response = match response {
            Err(error) if should_retry(&error) => {
                sleep(RETRY_DELAY).await;
                probe_client(RETRY_CONNECT_TIMEOUT, RETRY_REQUEST_TIMEOUT)?
                    .get(url)
                    .send()
                    .await
            }
            response => response,
        };

        // Any HTTP response confirms reachability, including a non-2xx status.
        Ok(if response.is_ok() {
            EndpointState::Reachable
        } else {
            EndpointState::Unreachable
        })
    };
    timeout(PROBE_TIMEOUT, attempts)
        .await
        .unwrap_or(Ok(EndpointState::Unreachable))
}

fn probe_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, NetworkError> {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        // A proxied answer says nothing about direct reachability, and the exam
        // forbids proxies; probe the server directly.
        .no_proxy()
        .build()
        .map_err(|_| NetworkError::Io)
}

fn should_retry(error: &reqwest::Error) -> bool {
    // Reqwest also treats TLS validation failures as connection errors.
    error.is_timeout()
        || std::iter::successors(error.source(), |&cause| cause.source()).any(|cause| {
            cause.downcast_ref::<io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::NetworkDown
                        | io::ErrorKind::NetworkUnreachable
                        | io::ErrorKind::HostUnreachable
                )
            })
        })
}

/// Returns the health URL of `origin`, or `None` when the origin is not HTTP(S).
///
/// A path other than `/` is kept as a prefix, so an origin mounted below a
/// reverse-proxy path stays probeable.
fn health_url(origin: &Url) -> Option<Url> {
    if !matches!(origin.scheme(), "http" | "https") {
        return None;
    }

    let mut url = origin.clone();
    url.set_query(None);
    url.set_fragment(None);
    let prefix = url.path().trim_end_matches('/');
    url.set_path(&format!("{prefix}{HEALTH_PATH}"));
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::health_url;
    use url::Url;

    /// Parses a URL that the tests below are known to pass.
    fn parse(value: &str) -> Url {
        Url::parse(value).expect("test URL must parse")
    }

    #[test]
    fn root_origin_uses_the_health_endpoint() {
        let url = health_url(&parse("https://monitor.example.com")).expect("HTTP origin");
        assert_eq!(url.as_str(), "https://monitor.example.com/api/health");
    }

    #[test]
    fn trailing_slash_is_not_duplicated() {
        let url = health_url(&parse("https://monitor.example.com/")).expect("HTTP origin");
        assert_eq!(url.as_str(), "https://monitor.example.com/api/health");
    }

    #[test]
    fn path_prefix_is_preserved() {
        let url = health_url(&parse("https://monitor.example.com/exams/")).expect("HTTP origin");
        assert_eq!(url.as_str(), "https://monitor.example.com/exams/api/health");
    }

    #[test]
    fn query_and_fragment_are_dropped() {
        let url = health_url(&parse("https://monitor.example.com/?a=1#b")).expect("HTTP origin");
        assert_eq!(url.as_str(), "https://monitor.example.com/api/health");
    }

    #[test]
    fn non_http_origin_cannot_be_probed() {
        assert!(health_url(&parse("file:///tmp/health")).is_none());
    }
}
