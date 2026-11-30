//! Contract tests for [`Inspector::check`] against a local HTTP server.
//!
//! The proxy state depends on the host that runs the tests, so it is only
//! checked for being a known state; the endpoint state is fully controlled here.

use std::{future::pending, sync::mpsc, time::Duration};

use cvbbmso_network::{EndpointState, Inspector, ProxyState};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::spawn_blocking,
    time::advance,
};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Parses a URL that the tests below are known to pass.
fn parse(value: &str) -> Url {
    Url::parse(value).expect("test URL must parse")
}

/// Asserts that the proxy state is one of the documented states.
fn assert_known_proxy_state(state: ProxyState) {
    assert!(matches!(
        state,
        ProxyState::Clear | ProxyState::Configured | ProxyState::Unknown
    ));
}

#[tokio::test]
async fn answering_server_is_reachable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(b"{\"status\":\"ok\"}", "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let report = Inspector::new(parse(&server.uri()))
        .check()
        .await
        .expect("check must complete");

    assert_eq!(report.endpoint, EndpointState::Reachable);
    assert_known_proxy_state(report.proxy);
}

#[tokio::test]
async fn reverse_proxy_prefix_is_kept() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/exams/api/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let report = Inspector::new(parse(&format!("{}/exams", server.uri())))
        .check()
        .await
        .expect("check must complete");

    assert_eq!(report.endpoint, EndpointState::Reachable);
}

#[tokio::test]
async fn failing_status_still_means_the_server_answered() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;

    let report = Inspector::new(parse(&server.uri()))
        .check()
        .await
        .expect("check must complete");

    assert_eq!(report.endpoint, EndpointState::Reachable);
}

#[tokio::test(start_paused = true)]
async fn timed_out_health_request_is_retried_with_more_time() {
    // Keep Tokio from auto-advancing while waiting for real loopback I/O.
    let (release_clock, hold_clock) = mpsc::channel::<()>();
    let clock = spawn_blocking(move || hold_clock.recv_timeout(Duration::from_secs(5)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inspector = Inspector::new(parse(&format!("http://{}", listener.local_addr().unwrap())));

    let server = async {
        let (mut first, _) = listener.accept().await.unwrap();
        let mut start = [0; 4];
        first.read_exact(&mut start).await.unwrap();
        assert_eq!(&start, b"GET ");
        advance(Duration::from_secs(5) + Duration::from_millis(1)).await;
        first.read_to_end(&mut Vec::new()).await.unwrap();
        advance(Duration::from_millis(500)).await;

        let (mut second, _) = listener.accept().await.unwrap();
        second.read_exact(&mut start).await.unwrap();
        assert_eq!(&start, b"GET ");
        // The retry can answer after the first attempt's request deadline.
        advance(Duration::from_secs(6)).await;
        second
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        pending::<()>().await;
    };
    let report = tokio::select! {
        report = inspector.check() => report.unwrap(),
        () = server => unreachable!(),
    };
    drop(release_clock);
    assert!(matches!(
        clock.await.unwrap(),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert_eq!(report.endpoint, EndpointState::Reachable);
}

#[tokio::test]
async fn closed_port_is_unreachable() {
    // Binding and dropping a listener leaves a port that nothing listens on, so
    // the connection is refused instead of timing out.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener must bind");
    let address = listener
        .local_addr()
        .expect("listener must have an address");
    drop(listener);

    let report = Inspector::new(parse(&format!("http://{address}")))
        .check()
        .await
        .expect("check must complete");

    assert_eq!(report.endpoint, EndpointState::Unreachable);
    assert_known_proxy_state(report.proxy);
}

#[tokio::test]
async fn non_http_origin_is_unreachable() {
    let report = Inspector::new(parse("file:///tmp/health"))
        .check()
        .await
        .expect("check must complete");

    assert_eq!(report.endpoint, EndpointState::Unreachable);
}
