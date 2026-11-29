use std::time::Duration;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use cvbbmso_domain::{DisconnectReason, ExamService};
use cvbbmso_protocol::{
    AccodingUser, ClientHello, ClientIncident, ClientMessage, ClientState, ExamEvent,
    ExecutionState, IncidentCode, Platform, RecordingState,
};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tower::ServiceExt;

use super::*;
use crate::hub::Manager;

const TEST_ADMIN_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const LARGE_ID: i64 = i64::MAX;

fn now() -> OffsetDateTime {
    OffsetDateTime::parse("2033-01-01T00:00:00Z", &Rfc3339).unwrap()
}

struct Fixture {
    app: Router,
    exam: Arc<ExamService>,
    manager: tokio::task::JoinHandle<()>,
    _files: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.manager.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        Self::with_clock(now).await
    }

    async fn with_clock(clock: impl Fn() -> OffsetDateTime + Send + Sync + 'static) -> Self {
        let files = tempfile::tempdir().unwrap();
        let path = files.path().join("admin.sqlite");
        let sqlite_path = path.to_string_lossy().replace('\\', "/");
        let exam = Arc::new(
            ExamService::open_with_clock(&format!("sqlite://{sqlite_path}?mode=rwc"), clock)
                .await
                .unwrap(),
        );
        let (hub, manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
        let manager = tokio::spawn(manager.run());
        Self {
            app: router(hub, Token::parse(TEST_ADMIN_TOKEN).unwrap()),
            exam,
            manager,
            _files: files,
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        data: Option<Value>,
    ) -> (StatusCode, Value) {
        let body = data.map_or_else(Body::empty, |value| Body::from(value.to_string()));
        self.request_body(method, path, body).await
    }

    async fn request_body(&self, method: Method, path: &str, body: Body) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/admin{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json");
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    async fn create(&self) -> Uuid {
        let (status, body) = self.request(Method::POST, "/exams", Some(json!({
            "title": "Final exam", "start_at": "2033-01-01T09:00:00+08:00",
            "end_at": "2033-01-01T10:00:00+08:00", "policy": { "segment_duration_secs": 30, "fps": 10 }
        }))).await;
        assert_eq!(status, StatusCode::CREATED);
        body["exam_id"].as_str().unwrap().parse().unwrap()
    }

    async fn connect(&self, exam_id: Uuid, oj_user_id: i64) {
        self.exam
            .connect(
                exam_id,
                oj_user_id,
                ClientHello {
                    device_id: Uuid::new_v4(),
                    instance_id: Uuid::new_v4(),
                    platform: Platform::Windows,
                    state: ClientState {
                        execution: ExecutionState::Ready,
                        recording: RecordingState::Idle,
                    },
                },
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn roster_csv_import_is_atomic_and_accepts_more_than_a_manual_batch() {
    use std::fmt::Write as _;

    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let roster = format!("/exams/{exam_id}/student-enrollments");
    let upload = format!("{roster}/import/csv");

    let (status, error) = fixture
        .request_body(Method::POST, &upload, Body::from("学号\r\n0007\r\n12A\r\n"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["code"], "ROSTER_FILE_NUMBER");
    assert_eq!(error["row"], 3);
    assert_eq!(
        fixture.request(Method::GET, &roster, None).await,
        (StatusCode::OK, json!([]))
    );

    let mut csv = String::from("\u{feff}备注,学号\r\n");
    let note = "备,注".repeat(10);
    for index in 0..1_639 {
        write!(csv, "\"{note}\",{index:08}\r\n").unwrap();
    }
    for expected in [1_639, 0] {
        assert_eq!(
            fixture
                .request_body(Method::POST, &upload, Body::from(csv.clone()))
                .await,
            (StatusCode::OK, json!({ "count": expected }))
        );
    }
    let (_, rows) = fixture.request(Method::GET, &roster, None).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1_639);
    assert_eq!(rows[0]["student_number"], "00000000");
}

#[tokio::test]
async fn admin_routes_require_bearer_before_reading_or_mutating() {
    let fixture = Fixture::new().await;
    assert!(Token::parse("short").is_err());
    assert!(Token::parse(&"A".repeat(TOKEN_LENGTH)).is_err());
    for authorization in [
        None,
        Some("Bearer bad".into()),
        Some(format!("Bearer {}", "b".repeat(TOKEN_LENGTH))),
    ] {
        for (method, path) in [
            (Method::GET, "/api/admin/exams"),
            (Method::POST, "/api/admin/exams"),
            (
                Method::GET,
                "/api/admin/exams/00000000-0000-0000-0000-000000000001/incidents/page?before=invalid",
            ),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, "connect.sid=student-session");
            if let Some(value) = &authorization {
                request = request.header(header::AUTHORIZATION, value);
            }
            let response = fixture
                .app
                .clone()
                .oneshot(request.body(Body::from("not JSON")).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }
    assert_eq!(
        fixture.request(Method::GET, "/exams", None).await,
        (StatusCode::OK, json!([]))
    );
    let page = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let html = to_bytes(page.into_body(), 16_384).await.unwrap();
    let html = String::from_utf8_lossy(&html);
    assert!(html.contains("id=\"refresh-dashboard\""));
    assert!(!html.contains(TEST_ADMIN_TOKEN));
}

#[tokio::test]
async fn trailing_slash_redirects_to_the_dashboard() {
    let fixture = Fixture::new().await;
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(response.headers()[header::LOCATION], "/admin");
}

#[tokio::test]
async fn school_roster_import_deduplicates_and_preserves_leading_zeros() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let path = format!("/exams/{exam_id}/student-enrollments");
    assert_eq!(
        fixture
            .request(
                Method::POST,
                &path,
                Some(json!({"student_numbers": ["0007", "7", "0007"]}))
            )
            .await,
        (StatusCode::OK, json!({"count": 2}))
    );
    assert_eq!(
        fixture
            .request(
                Method::POST,
                &path,
                Some(json!({"student_numbers": ["0007"]}))
            )
            .await,
        (StatusCode::OK, json!({"count": 0}))
    );
    for bad in [
        json!([17]),
        json!(["17@buaa.edu.cn"]),
        json!(["１２"]),
        json!([]),
    ] {
        let (status, _) = fixture
            .request(Method::POST, &path, Some(json!({"student_numbers": bad})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        fixture.request(Method::GET, &path, None).await,
        (
            StatusCode::OK,
            json!([
                {"student_number":"0007","oj_user_id":null,"enrolled":true},
                {"student_number":"7","oj_user_id":null,"enrolled":true}
            ])
        )
    );
    assert_eq!(
        fixture
            .request(Method::DELETE, &format!("{path}/0007"), None)
            .await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    let (_, roster) = fixture.request(Method::GET, &path, None).await;
    assert_eq!(roster[0]["enrolled"], false);
    assert_eq!(roster[1]["enrolled"], true);
}

#[tokio::test]
async fn labels_historical_evidence_only_on_the_authenticated_identity_route() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let base = format!("/exams/{exam_id}");
    let identities = format!("{base}/student-identities");
    let id = LARGE_ID.to_string();
    let (status, _) = fixture
        .request(
            Method::POST,
            &format!("{base}/participants"),
            Some(json!({"oj_user_ids": [id]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    fixture.connect(exam_id, LARGE_ID).await;
    let (status, _) = fixture
        .request(Method::DELETE, &format!("{base}/participants/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        fixture.request(Method::GET, &identities, None).await,
        (
            StatusCode::OK,
            json!([{"oj_user_id": id, "student_number": null, "nickname": null}])
        )
    );
    let user = AccodingUser::new(LARGE_ID, "0007@buaa.edu.cn".into(), " 示例考生 ".into()).unwrap();
    fixture
        .exam
        .remember_verified_profile(&user, false)
        .await
        .unwrap();
    assert_eq!(
        fixture.request(Method::GET, &identities, None).await,
        (
            StatusCode::OK,
            json!([{"oj_user_id": id, "student_number": "0007", "nickname": "示例考生"}])
        )
    );
    let anonymous = fixture
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/admin{identities}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn exam_roster_keeps_never_connected_offline_and_revoked_students_distinct() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let base = format!("/exams/{exam_id}");
    let (status, detail) = fixture.request(Method::GET, &base, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["summary"]["start_at"], "2033-01-01T01:00:00Z");
    let import = Some(json!({"oj_user_ids": ["12", "13", "14", LARGE_ID.to_string(), "12"]}));
    let import_path = format!("{base}/participants");
    assert_eq!(
        fixture
            .request(Method::POST, &import_path, import.clone())
            .await,
        (StatusCode::OK, json!({"count": 4}))
    );
    assert_eq!(
        fixture.request(Method::POST, &import_path, import).await,
        (StatusCode::OK, json!({"count": 0}))
    );
    let (status, _) = fixture
        .request(
            Method::POST,
            &import_path,
            Some(json!({"oj_user_ids": ["21", "9223372036854775808"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for id in [12, 13, 14] {
        fixture.connect(exam_id, id).await;
    }
    fixture
        .exam
        .disconnect(exam_id, 13, DisconnectReason::Closed)
        .await
        .unwrap();
    let (status, _) = fixture
        .request(Method::DELETE, &format!("{import_path}/14"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, roster) = fixture
        .request(Method::GET, &format!("{base}/roster"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let runtime = |connected| json!({"connected": connected, "execution": "ready", "last_seen_at": "2033-01-01T00:00:00Z"});
    assert_eq!(
        roster,
        json!([
            {"oj_user_id": "12", "enrolled": true, "runtime": runtime(true)},
            {"oj_user_id": "13", "enrolled": true, "runtime": runtime(false)},
            {"oj_user_id": "14", "enrolled": false, "runtime": runtime(false)},
            {"oj_user_id": LARGE_ID.to_string(), "enrolled": true, "runtime": null}
        ])
    );
}

#[tokio::test]
async fn exposes_incident_and_event_evidence_but_no_recording_when_missing() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let base = format!("/exams/{exam_id}");
    fixture
        .request(
            Method::POST,
            &format!("{base}/participants"),
            Some(json!({"oj_user_ids": ["12", "13"]})),
        )
        .await;
    fixture.connect(exam_id, 12).await;
    fixture
        .exam
        .receive(
            exam_id,
            12,
            ClientMessage::Event {
                seq: 1,
                event: ExamEvent::Incident(ClientIncident {
                    code: IncidentCode::NavigationDenied,
                    occurred_at: now(),
                    detail: Some("test evidence".into()),
                }),
            },
        )
        .await
        .unwrap();
    let (status, incidents) = fixture
        .request(
            Method::GET,
            &format!("{base}/incidents?oj_user_id=12"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(incidents.as_array().unwrap().len(), 1);
    assert_eq!(incidents[0]["source"], "client");
    assert_eq!(incidents[0]["oj_user_id"], "12");
    assert_eq!(
        fixture
            .request(
                Method::GET,
                &format!("{base}/incidents?oj_user_id=13"),
                None
            )
            .await,
        (StatusCode::OK, json!([]))
    );
    let student = format!("{base}/students/12");
    let (status, events) = fixture
        .request(Method::GET, &format!("{student}/events"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events["items"][0]["seq"], "1");
    assert_eq!(
        events["items"][0]["event"]["data"]["detail"],
        "test evidence"
    );
    assert!(events["next_before"].is_null());
    assert_eq!(
        fixture
            .request(Method::GET, &format!("{student}/recording"), None)
            .await,
        (StatusCode::NOT_FOUND, json!({"code": "NOT_FOUND"}))
    );
}

async fn append_incident(
    fixture: &Fixture,
    exam_id: Uuid,
    oj_user_id: i64,
    seq: i64,
    seconds: i64,
) {
    fixture
        .exam
        .receive(
            exam_id,
            oj_user_id,
            ClientMessage::Event {
                seq,
                event: ExamEvent::Incident(ClientIncident {
                    code: IncidentCode::NavigationDenied,
                    occurred_at: now() + time::Duration::seconds(seconds),
                    detail: Some(seq.to_string()),
                }),
            },
        )
        .await
        .unwrap();
}

async fn get_incident_page(fixture: &Fixture, path: &str) -> Value {
    let (status, page) = fixture.request(Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK);
    page
}

#[tokio::test]
async fn incident_pages_use_occurrence_order_and_a_stable_insert_snapshot() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let list = format!("/exams/{exam_id}/incidents");
    let path = format!("{list}/page");
    assert_eq!(
        get_incident_page(&fixture, &path).await,
        json!({"items": [], "next_before": null, "snapshot": "0"})
    );

    let (status, _) = fixture
        .request(
            Method::POST,
            &format!("/exams/{exam_id}/participants"),
            Some(json!({"oj_user_ids": ["12"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    fixture.connect(exam_id, 12).await;
    // The boundary of the first page falls inside the 24-row timestamp tie.
    for seq in 1..=42 {
        let seconds = if seq <= 18 { 1 } else { 2 };
        append_incident(&fixture, exam_id, 12, seq, seconds).await;
    }

    let (status, legacy) = fixture.request(Method::GET, &list, None).await;
    assert_eq!(status, StatusCode::OK);
    let snapshot_rows = legacy.as_array().unwrap();
    assert_eq!(snapshot_rows.len(), 42);
    let display_order = |row: &Value| {
        (
            OffsetDateTime::parse(row["occurred_at"].as_str().unwrap(), &Rfc3339).unwrap(),
            row["id"].as_str().unwrap().parse::<Uuid>().unwrap(),
        )
    };
    assert!(
        snapshot_rows
            .windows(2)
            .all(|rows| display_order(&rows[0]) < display_order(&rows[1]))
    );
    let expected: Vec<_> = snapshot_rows.iter().rev().cloned().collect();

    let mut page = get_incident_page(&fixture, &path).await;
    let snapshot = page["snapshot"].as_str().unwrap().to_owned();
    assert_eq!(page["items"], json!(expected[..20]));
    let mut all = page["items"].as_array().unwrap().clone();

    // Later inserts can sort before, inside, or after the current snapshot.
    append_incident(&fixture, exam_id, 12, 43, 4).await;
    append_incident(&fixture, exam_id, 12, 44, -3).await;
    append_incident(&fixture, exam_id, 12, 45, 2).await;
    for expected_size in [20, 2] {
        let before = page["next_before"].as_str().unwrap();
        assert_eq!(
            *page["items"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .get("id")
                .unwrap(),
            json!(before)
        );
        page = get_incident_page(
            &fixture,
            &format!("{path}?before={before}&snapshot={snapshot}"),
        )
        .await;
        assert_eq!(page["snapshot"], snapshot);
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), expected_size);
        all.extend_from_slice(items);
    }
    assert!(page["next_before"].is_null());
    assert_eq!(all, expected);

    let first_again = get_incident_page(&fixture, &format!("{path}?snapshot={snapshot}")).await;
    assert_eq!(first_again["items"], json!(expected[..20]));
    let latest = get_incident_page(&fixture, &path).await;
    assert_ne!(latest["snapshot"], snapshot);
    assert_eq!(latest["items"][0]["detail"], "43");
}

#[tokio::test]
async fn incident_page_cursors_are_validated_within_the_requested_filter() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let path = format!("/exams/{exam_id}/incidents/page");
    let (status, _) = fixture
        .request(
            Method::POST,
            &format!("/exams/{exam_id}/participants"),
            Some(json!({"oj_user_ids": ["12", "13"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    fixture.connect(exam_id, 12).await;
    fixture.connect(exam_id, 13).await;
    append_incident(&fixture, exam_id, 12, 1, 1).await;
    append_incident(&fixture, exam_id, 13, 1, 2).await;
    let page = get_incident_page(&fixture, &format!("{path}?oj_user_id=13")).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["oj_user_id"], "13");
    assert!(page["next_before"].is_null());
    let id = page["items"][0]["id"].as_str().unwrap();
    let snapshot = page["snapshot"].as_str().unwrap();
    let empty = get_incident_page(&fixture, &format!("{path}?snapshot=0")).await;
    assert!(empty["items"].as_array().unwrap().is_empty());

    for query in [
        format!("before={id}"),
        format!("before={id}&snapshot=0"),
        format!("oj_user_id=12&before={id}&snapshot={snapshot}"),
        "before=invalid&snapshot=1".into(),
        "snapshot=-1".into(),
        format!("snapshot={}", i64::MAX),
    ] {
        assert_eq!(
            fixture
                .request(Method::GET, &format!("{path}?{query}"), None)
                .await,
            (StatusCode::BAD_REQUEST, json!({"code": "INVALID_INPUT"}))
        );
    }
}

#[tokio::test]
async fn event_pages_hide_late_arrivals_until_a_new_snapshot() {
    let fixture = Fixture::new().await;
    let exam_id = fixture.create().await;
    let base = format!("/exams/{exam_id}");
    let (status, _) = fixture
        .request(
            Method::POST,
            &format!("{base}/participants"),
            Some(json!({"oj_user_ids": ["12"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    fixture.connect(exam_id, 12).await;
    let append = |seq| {
        fixture.exam.receive(
            exam_id,
            12,
            ClientMessage::Event {
                seq,
                event: ExamEvent::Incident(ClientIncident {
                    code: IncidentCode::NavigationDenied,
                    occurred_at: now(),
                    detail: None,
                }),
            },
        )
    };
    let path = format!("{base}/students/12/events");
    let (status, empty) = fixture.request(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        empty,
        json!({"items": [], "next_before": null, "snapshot": "0"})
    );
    for seq in (1..=61).filter(|seq| *seq != 41) {
        append(seq).await.unwrap();
    }
    let (status, latest) = fixture.request(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&latest, 42..=61);
    assert_eq!(latest["next_before"], "42");
    let snapshot = latest["snapshot"].as_str().unwrap();
    let second = format!("{path}?before=42&snapshot={snapshot}");
    let (status, older) = fixture.request(Method::GET, &second, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&older, 21..=40);
    assert_eq!(older["next_before"], "21");

    append(41).await.unwrap();
    assert_eq!(
        fixture.request(Method::GET, &second, None).await,
        (StatusCode::OK, older)
    );
    let (status, older) = fixture
        .request(
            Method::GET,
            &format!("{path}?before=21&snapshot={snapshot}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&older, 1..=20);
    assert!(older["next_before"].is_null());

    let (status, refreshed) = fixture.request(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    let refreshed_snapshot = refreshed["snapshot"].as_str().unwrap();
    assert_ne!(snapshot, refreshed_snapshot);
    let (status, refreshed) = fixture
        .request(
            Method::GET,
            &format!("{path}?before=42&snapshot={refreshed_snapshot}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&refreshed, 22..=41);
    assert_eq!(refreshed["next_before"], "22");

    for invalid in [
        "before=0&snapshot=1",
        "before=-1&snapshot=1",
        "before=9223372036854775808&snapshot=1",
        "before=1",
        "snapshot=1",
        "before=1&snapshot=0",
    ] {
        let (status, _) = fixture
            .request(Method::GET, &format!("{path}?{invalid}"), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

fn assert_event_order(page: &Value, expected: std::ops::RangeInclusive<i64>) {
    assert_eq!(event_sequences(page), expected.rev().collect::<Vec<_>>());
}

fn event_sequences(page: &Value) -> Vec<i64> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["seq"].as_str().unwrap().parse::<i64>().unwrap())
        .collect()
}

#[tokio::test]
async fn receive_time_order_pages_across_timestamp_ties_and_late_sequences() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let advanced = Arc::new(AtomicBool::new(false));
    let clock = Arc::clone(&advanced);
    let fixture = Fixture::with_clock(move || {
        now() + time::Duration::seconds(i64::from(clock.load(Ordering::Relaxed)))
    })
    .await;
    let exam_id = fixture.create().await;
    let (status, _) = fixture
        .request(
            Method::POST,
            &format!("/exams/{exam_id}/participants"),
            Some(json!({"oj_user_ids": ["12"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    fixture.connect(exam_id, 12).await;
    let append = |seq| {
        fixture.exam.receive(
            exam_id,
            12,
            ClientMessage::Event {
                seq,
                event: ExamEvent::Incident(ClientIncident {
                    code: IncidentCode::NavigationDenied,
                    occurred_at: now(),
                    detail: None,
                }),
            },
        )
    };
    for seq in 2..=22 {
        append(seq).await.unwrap();
    }
    advanced.store(true, Ordering::Relaxed);
    append(1).await.unwrap();

    let path = format!("/exams/{exam_id}/students/12/events");
    let (status, latest) = fixture.request(Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    let mut expected = vec![1];
    expected.extend((4..=22).rev());
    assert_eq!(event_sequences(&latest), expected);
    assert_eq!(latest["next_before"], "4");
    let snapshot = latest["snapshot"].as_str().unwrap();
    let (status, older) = fixture
        .request(
            Method::GET,
            &format!("{path}?before=4&snapshot={snapshot}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(event_sequences(&older), [3, 2]);
    assert!(older["next_before"].is_null());

    let (status, sequence) = fixture
        .request(Method::GET, &format!("{path}?sort=sequence"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&sequence, 3..=22);
    let (status, sequence_older) = fixture
        .request(
            Method::GET,
            &format!("{path}?sort=sequence&before=3&snapshot={snapshot}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_event_order(&sequence_older, 1..=2);
    let (status, _) = fixture
        .request(Method::GET, &format!("{path}?sort=unsupported"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
