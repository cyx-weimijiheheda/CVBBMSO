use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use axum::extract::ws::Message;
use cvbbmso_protocol::{ClientIncident, ClientMessage, ExamEvent, IncidentCode};
use futures_util::{StreamExt, stream};
use tokio::time;

use super::*;
use crate::socket::{drive_session, read_frames};

#[tokio::test]
async fn heartbeats_bypass_blocked_reliable_writes_and_renew_deadline() {
    let (requests, mut pending) = mpsc::channel(4);
    let (heartbeats, mut pending_hb) = mpsc::channel(4);
    let budget = WriteBudget::new(8, 1024 * 1024);
    let exam = Arc::new(ExamService::open("sqlite::memory:").await.unwrap());
    time::pause();
    let hub = Hub {
        requests,
        heartbeats,
        budget,
        exam,
        config: HubConfig::default(),
    };
    let connection = Connection {
        student: StudentKey {
            exam_id: Uuid::new_v4(),
            oj_user_id: 1,
        },
        id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let start = Instant::now();
    let old_deadline = start + Duration::from_secs(1);
    let renewed_deadline = start + Duration::from_secs(25);
    let event = ClientMessage::Event {
        seq: 1,
        event: ExamEvent::Incident(ClientIncident {
            code: IncidentCode::NavigationDenied,
            occurred_at: OffsetDateTime::UNIX_EPOCH,
            detail: None,
        }),
    };
    let event_text = serde_json::to_string(&event).unwrap();
    let heartbeat = serde_json::to_string(&ClientMessage::Heartbeat).unwrap();
    let reader = stream::iter([
        Ok(Message::Text(event_text.into())),
        Ok(Message::Text(heartbeat.into())),
    ])
    .chain(stream::pending());
    tokio::pin!(reader);

    let simulate_hub = async {
        // Receive the reliable event first, holding its completion pending.
        let Some(Request::Reliable {
            message, processed, ..
        }) = pending.recv().await
        else {
            panic!("expected reliable event");
        };
        assert_eq!(message, event);

        // Heartbeat arrives immediately on the fast path while the reliable write is in flight.
        let Some(HeartbeatMsg { ack, .. }) = pending_hb.recv().await else {
            panic!("expected fast-path heartbeat");
        };
        assert!(ack.send(SessionAck::Deadline(renewed_deadline)).is_ok());

        // Advance past old_deadline to verify heartbeat renewed the deadline even while event #1
        // had not finished committing.
        time::advance(Duration::from_secs(2)).await;
        assert!(!processed.is_closed());
        drop(processed);
    };

    time::timeout(Duration::from_secs(10), async {
        let (end, ()) = tokio::join!(
            read_frames(&mut reader, &hub, connection, old_deadline),
            simulate_hub
        );
        assert!(end.is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn per_connection_backpressure_pauses_reading_without_heartbeat_timeout() {
    let (requests, mut pending) = mpsc::channel(8);
    let (heartbeats, _pending_hb) = mpsc::channel(4);
    let budget = WriteBudget::new(8, 1024 * 1024);
    let exam = Arc::new(ExamService::open("sqlite::memory:").await.unwrap());
    time::pause();
    let timeout = Duration::from_secs(5);
    let config = HubConfig {
        heartbeat_timeout: timeout,
        max_per_conn_pending: 2,
        ..HubConfig::default()
    };
    let hub = Hub {
        requests,
        heartbeats,
        budget,
        exam,
        config,
    };
    let connection = Connection {
        student: StudentKey {
            exam_id: Uuid::new_v4(),
            oj_user_id: 2,
        },
        id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let event = |seq| {
        serde_json::to_string(&ClientMessage::Event {
            seq,
            event: ExamEvent::Incident(ClientIncident {
                code: IncidentCode::NavigationDenied,
                occurred_at: OffsetDateTime::UNIX_EPOCH,
                detail: None,
            }),
        })
        .unwrap()
    };
    let reader = stream::iter([
        Ok(Message::Text(event(1).into())),
        Ok(Message::Text(event(2).into())),
        Ok(Message::Text(event(3).into())),
    ])
    .chain(stream::pending());
    tokio::pin!(reader);

    let simulate_hub = async {
        let mut completions = Vec::new();
        for _ in 0..2 {
            let Some(Request::Reliable { processed, .. }) = pending.recv().await else {
                panic!("expected reliable event");
            };
            completions.push(processed);
        }
        // Wait longer than the heartbeat timeout while the connection is backpressured at cap=2.
        let Some(Request::Backpressure {
            paused: true, ack, ..
        }) = pending.recv().await
        else {
            panic!("expected backpressure pause request");
        };
        let _ = ack.send(SessionAck::Paused);
        time::advance(timeout + Duration::from_secs(2)).await;
        assert!(pending.try_recv().is_err());

        // Complete the first request; backpressure clears and refreshes deadline, allowing #3 in.
        completions
            .remove(0)
            .send(SessionAck::Deadline(Instant::now()))
            .unwrap();
        let Some(Request::Backpressure {
            paused: false, ack, ..
        }) = pending.recv().await
        else {
            panic!("expected backpressure resume request");
        };
        let _ = ack.send(SessionAck::Deadline(Instant::now() + timeout));
        let Some(Request::Reliable {
            message: ClientMessage::Event { seq: 3, .. },
            processed,
            ..
        }) = pending.recv().await
        else {
            panic!("expected third event after backpressure relief");
        };
        drop(completions.pop().unwrap());
        drop(processed);
        drop(pending);
    };

    time::timeout(Duration::from_secs(20), async {
        let (end, ()) = tokio::join!(
            read_frames(&mut reader, &hub, connection, Instant::now() + timeout),
            simulate_hub
        );
        assert!(end.is_none());
    })
    .await
    .unwrap();
}

async fn setup_test_exam(exam: &ExamService, oj_user_id: i64, start: OffsetDateTime) -> Uuid {
    use cvbbmso_domain::{AdminOperation, AdminOutput};
    use cvbbmso_protocol::RecordingPolicy;

    let AdminOutput::ExamCreated { exam_id } = exam
        .admin()
        .execute(
            "staff".into(),
            AdminOperation::ExamsCreate {
                title: "Hub test exam".into(),
                start_at: start,
                end_at: start + Duration::from_secs(3600),
                policy: RecordingPolicy::new(30, 15).unwrap(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected exam");
    };
    exam.admin()
        .execute(
            "staff".into(),
            AdminOperation::ParticipantsAdd {
                exam_id,
                oj_user_id,
            },
        )
        .await
        .unwrap();
    exam_id
}

async fn connect_test_student(
    hub: &Hub,
    student: StudentKey,
) -> (
    Connection,
    mpsc::Receiver<cvbbmso_protocol::ServerMessage>,
    oneshot::Receiver<Option<SocketError>>,
    oneshot::Receiver<Instant>,
) {
    use cvbbmso_protocol::{ClientHello, ClientState, ExecutionState, Platform, RecordingState};

    let connection = Connection {
        student,
        id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let (frames_tx, frames_rx) = mpsc::channel(16);
    let (close_tx, close_rx) = oneshot::channel();
    let (admitted_tx, admitted_rx) = oneshot::channel();
    let hello = ClientHello {
        device_id: Uuid::new_v4(),
        instance_id: Uuid::new_v4(),
        platform: Platform::Windows,
        state: ClientState {
            execution: ExecutionState::Ready,
            recording: RecordingState::Idle,
        },
    };
    let peer = Peer {
        frames: frames_tx,
        close: close_tx,
        admitted: admitted_tx,
        transport_end: TransportEnd::default(),
    };
    assert!(
        hub.connect(connection, hello, "test@example.test".into(), peer)
            .await
    );
    (connection, frames_rx, close_rx, admitted_rx)
}

async fn open_test_storage_at(now: OffsetDateTime) -> (Arc<ExamService>, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(now.unix_timestamp()));
    let injected_clock = Arc::clone(&clock);
    let exam = ExamService::open_with_clock("sqlite::memory:", move || {
        OffsetDateTime::from_unix_timestamp(injected_clock.load(Ordering::Relaxed)).unwrap()
    })
    .await
    .unwrap();
    (Arc::new(exam), clock)
}

#[tokio::test]
async fn admission_refreshes_sync_and_leaves_phase_transitions_to_scheduler() {
    use cvbbmso_protocol::{ExamPhase, RecordingState};

    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let end = start + Duration::from_secs(3600);
    let ready = ClientState {
        execution: ExecutionState::Ready,
        recording: RecordingState::Idle,
    };
    let recording = ClientState {
        execution: ExecutionState::Recording,
        recording: RecordingState::Capturing,
    };

    for (observed, published, state, expected_phase, expected_command) in [
        (
            start - Duration::from_secs(1),
            start,
            ready,
            ExamPhase::Running,
            Some((CommandName::StartExam, start)),
        ),
        (start, end, ready, ExamPhase::Ended, None),
        (
            start,
            end,
            recording,
            ExamPhase::Ended,
            Some((CommandName::EndExam, end)),
        ),
    ] {
        let (exam, clock) = open_test_storage_at(observed).await;
        let student = StudentKey {
            exam_id: setup_test_exam(&exam, 1, start).await,
            oj_user_id: 1,
        };
        let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
        let (_, mut frames, _close, admitted) = connect_test_student(&hub, student).await;
        let mut request = manager.requests.recv().await.unwrap();
        let Request::Connect { hello, .. } = &mut request else {
            panic!("expected an admission request");
        };
        hello.state = state;
        manager.handle_request(request);
        manager.pump_writer();
        let completion = manager.completions.recv().await.unwrap();

        // Keep the committed admission and any pending scheduler result from the old phase.
        let stale_candidates = exam.due_command_candidates().await.unwrap();
        assert_eq!(
            stale_candidates.len(),
            usize::from(state == ready && observed == start)
        );
        clock.store(published.unix_timestamp(), Ordering::Relaxed);
        manager.handle_batch_completion(completion);
        admitted.await.unwrap();

        let ServerMessage::Sync {
            server_time, phase, ..
        } = frames.try_recv().unwrap()
        else {
            panic!("expected sync as the first frame");
        };
        assert_eq!((server_time, phase), (published, expected_phase));
        let stored = exam
            .admin()
            .execute(
                "staff".into(),
                AdminOperation::StudentsShow {
                    exam_id: student.exam_id,
                    oj_user_id: student.oj_user_id,
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            stored,
            AdminOutput::Student(row) if row.last_seen_at == Some(observed)
        ));

        assert_eq!(frames.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        manager.handle_scheduled_commands(stale_candidates);
        assert_eq!(frames.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        manager.handle_scheduled_commands(exam.due_command_candidates().await.unwrap());
        if let Some((expected_name, expected_at)) = expected_command {
            assert!(matches!(
                frames.try_recv().unwrap(),
                ServerMessage::Command { name, effective_at, .. }
                    if (name, effective_at) == (expected_name, expected_at)
            ));
        }
        manager.handle_scheduled_commands(exam.due_command_candidates().await.unwrap());
        assert_eq!(frames.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    }
}

#[tokio::test]
async fn writer_failure_keeps_the_earlier_read_close_when_the_hub_mailbox_is_full() {
    use std::cell::Cell;

    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let before_start = start - Duration::from_secs(1);
    let (exam, clock) = open_test_storage_at(before_start).await;
    let (mut hub, mut manager) = Manager::new(exam, Duration::from_secs(25));
    (hub.requests, manager.requests) = mpsc::channel(1);
    assert!(hub.requests.try_send(Request::ScheduleTick).is_ok());
    let connection = Connection {
        student: StudentKey {
            exam_id: Uuid::new_v4(),
            oj_user_id: 1,
        },
        id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };

    let read_closed = Cell::new(false);
    let mut reader = stream::iter(std::iter::once_with(|| {
        read_closed.set(true);
        Ok(Message::Close(None))
    }));
    let read = read_frames(
        &mut reader,
        &hub,
        connection,
        Instant::now() + Duration::from_secs(25),
    );
    let (fail_write, failure) = oneshot::channel();
    let writer_finished = Cell::new(false);
    let write = async {
        failure.await.unwrap();
        writer_finished.set(true);
    };
    let transport_end = TransportEnd::default();
    let session = drive_session(&hub, connection, &transport_end, read, write);
    tokio::pin!(session);

    tokio::select! {
        biased;
        () = &mut session => panic!("the Hub mailbox should still be full"),
        () = std::future::ready(()) => {}
    }
    assert!(read_closed.get());

    clock.store(start.unix_timestamp(), Ordering::Relaxed);
    fail_write.send(()).unwrap();
    tokio::select! {
        biased;
        () = &mut session => panic!("the Hub mailbox should still be full"),
        () = std::future::ready(()) => {}
    }
    assert!(writer_finished.get());

    assert!(matches!(
        manager.requests.try_recv(),
        Ok(Request::ScheduleTick)
    ));
    session.await;
    let Ok(Request::End {
        connection: ended,
        end,
    }) = manager.requests.try_recv()
    else {
        panic!("expected the socket's disconnect notification");
    };
    assert_eq!(ended.id, connection.id);
    assert_eq!(end.observation.reason, DisconnectReason::Closed);
    assert!(end.error.is_none());
    assert_eq!(end.observation.observed_at, before_start);
    assert!(manager.requests.is_empty());
}

#[tokio::test]
async fn retry_timeout_uses_the_socket_close_observed_before_start() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let before_start = start - Duration::from_secs(1);
    let (exam, clock) = open_test_storage_at(before_start).await;
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 1, start).await,
        oj_user_id: 1,
    };
    let (mut hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    (hub.requests, manager.requests) = mpsc::channel(1);
    let (connection, _frames, closed, admitted) = connect_test_student(&hub, student).await;
    let request = manager.requests.recv().await.unwrap();
    manager.handle_request(request);
    finish_next_student_write(&mut manager).await;
    admitted.await.unwrap();

    time::pause();
    let slot = manager.students.get_mut(&student).unwrap();
    let current = slot.current.as_mut().unwrap();
    let until_deadline = Duration::from_secs(1);
    let deadline = Instant::now() + until_deadline;
    current.deadline = deadline;
    let transport_end = current.transport_end.clone();
    let timer_id = Uuid::new_v4();
    let (processed, _ack) = oneshot::channel();
    slot.waiting_retry = Some((
        timer_id,
        WaitingRetry {
            connection,
            op: ReliableOp::Status(current.state),
            received_at: before_start,
            attempt: 2,
            permit: hub.budget().try_acquire(64).unwrap(),
            processed,
        },
    ));
    let state = current.state;
    manager.retry_timers.insert((deadline, timer_id), student);

    let mut queued = hub
        .enqueue_reliable(
            connection,
            ClientMessage::Status { state },
            Instant::now(),
            hub.budget().try_acquire(64).unwrap(),
        )
        .await
        .unwrap();
    let mut reader = stream::iter([Ok(Message::Close(None))]);
    let read = read_frames(&mut reader, &hub, connection, deadline);
    let write = async { assert!(closed.await.unwrap().is_none()) };
    let session = drive_session(&hub, connection, &transport_end, read, write);
    tokio::pin!(session);
    tokio::select! {
        biased;
        () = &mut session => panic!("the Hub mailbox should still be full"),
        () = std::future::ready(()) => {}
    }

    time::advance(until_deadline).await;
    time::resume();
    clock.store(start.unix_timestamp(), Ordering::Relaxed);
    manager.fire_due_retries();
    manager.pump_writer();
    assert!(manager.in_flight_ops.is_empty());
    assert!(!manager.students[&student].closing);
    assert!(manager.students[&student].waiting_retry.is_some());
    assert!(manager.retry_timers.is_empty());

    let earlier_request = manager.requests.try_recv().unwrap();
    manager.handle_request(earlier_request);
    manager.pump_writer();
    assert!(manager.in_flight_ops.is_empty());
    assert!(matches!(
        manager.students[&student].pending.front(),
        Some(PendingOp::Reliable { .. })
    ));
    let request = tokio::select! {
        request = manager.requests.recv() => request.unwrap(),
        () = &mut session => panic!("the socket should wait for the Hub to close it"),
    };
    manager.handle_request(request);
    assert_eq!(queued.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    assert!(matches!(
        manager.students[&student].pending.front(),
        Some(PendingOp::Disconnect(_))
    ));
    finish_next_student_write(&mut manager).await;
    session.await;
    let admin = exam.admin();
    let stored = admin
        .execute(
            "staff".into(),
            AdminOperation::StudentsShow {
                exam_id: student.exam_id,
                oj_user_id: student.oj_user_id,
            },
        )
        .await
        .unwrap();
    assert!(matches!(stored, AdminOutput::Student(row) if !row.connected));
    let rows = student_incidents(&exam, student).await;
    assert!(rows.is_empty(), "{rows:?}");
}

async fn finish_next_student_write(manager: &mut Manager) {
    manager.pump_writer();
    assert_eq!(manager.in_flight_ops.len(), 1, "expected one student write");
    let completion = manager.completions.recv().await.unwrap();
    manager.handle_batch_completion(completion);
}

async fn student_incidents(
    exam: &ExamService,
    student: StudentKey,
) -> Vec<cvbbmso_domain::IncidentRecord> {
    let incidents = exam
        .admin()
        .execute(
            "staff".into(),
            AdminOperation::IncidentsList {
                exam_id: student.exam_id,
                oj_user_id: Some(student.oj_user_id),
                kind: None,
                since: None,
                until: None,
            },
        )
        .await
        .unwrap();
    let AdminOutput::Incidents(rows) = incidents else {
        panic!("expected incidents");
    };
    rows
}

fn schedule_due_status_retry(
    manager: &mut Manager,
    connection: Connection,
) -> oneshot::Receiver<SessionAck> {
    let (processed, ack) = oneshot::channel();
    let permit = manager.writer.budget().try_acquire(64).unwrap();
    let slot = manager.students.get_mut(&connection.student).unwrap();
    let timer_id = Uuid::new_v4();
    slot.waiting_retry = Some((
        timer_id,
        WaitingRetry {
            connection,
            op: ReliableOp::Status(slot.current.as_ref().unwrap().state),
            received_at: manager.exam.now(),
            attempt: 2,
            permit,
            processed,
        },
    ));
    manager
        .retry_timers
        .insert((Instant::now(), timer_id), connection.student);
    ack
}

#[tokio::test]
async fn clean_close_cancels_a_retry_requeued_by_a_full_writer() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    for pump_before_end in [false, true] {
        let (exam, _clock) = open_test_storage_at(start - Duration::from_secs(1)).await;
        let student = StudentKey {
            exam_id: setup_test_exam(&exam, 1, start).await,
            oj_user_id: 1,
        };
        let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
        let (connection, _frames, closed, admitted) = connect_test_student(&hub, student).await;
        let request = manager.requests.try_recv().unwrap();
        manager.handle_request(request);
        finish_next_student_write(&mut manager).await;
        admitted.await.unwrap();

        // Keep the one-slot writer queue full until the disconnect has been selected.
        let (handle, completions, writer) = DatabaseWriter::new(
            Arc::clone(&exam),
            WriterConfig {
                queue_capacity: 1,
                ..WriterConfig::default()
            },
        );
        manager.writer = handle;
        manager.completions = completions;
        assert!(manager.writer.try_send(WriterRequest::StorageProbe).is_ok());

        let mut retry_ack = schedule_due_status_retry(&mut manager, connection);
        let state = manager.students[&student].current.as_ref().unwrap().state;
        let (processed, mut queued_ack) = oneshot::channel();
        let permit = manager.writer.budget().try_acquire(64).unwrap();
        manager.handle_reliable(
            connection,
            ClientMessage::Status { state },
            Instant::now(),
            permit,
            processed,
        );
        manager.fire_due_retries();
        manager.pump_writer();
        assert!(manager.writer_backpressured);
        assert!(manager.students[&student].waiting_retry.is_none());

        let current = manager.students[&student].current.as_ref().unwrap();
        let end = hub.observe_end(DisconnectReason::Closed, None);
        current.transport_end.record(&end);
        if pump_before_end {
            manager.pump_writer();
            assert!(!manager.students[&student].closing);
            assert!(manager.ready_students.is_empty());
            assert!(matches!(
                manager.students[&student].pending.front(),
                Some(PendingOp::Reliable { attempt: 2, .. })
            ));
        }
        manager.handle_request(Request::End { connection, end });
        assert_eq!(
            retry_ack.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(
            queued_ack.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert!(matches!(
            manager.students[&student].pending.front(),
            Some(PendingOp::Disconnect(_))
        ));

        let writer_task = tokio::spawn(writer.run());
        let probe = manager.completions.recv().await.unwrap();
        manager.handle_batch_completion(probe);
        finish_next_student_write(&mut manager).await;
        assert!(closed.await.unwrap().is_none());
        assert!(student_incidents(&exam, student).await.is_empty());
        writer_task.abort();
    }
}

#[tokio::test]
async fn clean_close_lets_a_retry_already_sent_to_the_writer_finish() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let (exam, _clock) = open_test_storage_at(start - Duration::from_secs(1)).await;
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 1, start).await,
        oj_user_id: 1,
    };
    let (hub, mut manager) = Manager::new(exam, Duration::from_secs(25));
    let (connection, _frames, closed, admitted) = connect_test_student(&hub, student).await;
    let request = manager.requests.try_recv().unwrap();
    manager.handle_request(request);
    finish_next_student_write(&mut manager).await;
    admitted.await.unwrap();

    let retry_ack = schedule_due_status_retry(&mut manager, connection);
    manager.fire_due_retries();
    manager.pump_writer();
    let executing = manager.students[&student].executing.unwrap();

    let current = manager.students[&student].current.as_ref().unwrap();
    let end = hub.observe_end(DisconnectReason::Closed, None);
    current.transport_end.record(&end);
    manager.handle_request(Request::End { connection, end });
    assert_eq!(manager.students[&student].executing, Some(executing));
    finish_next_student_write(&mut manager).await;
    assert!(matches!(retry_ack.await.unwrap(), SessionAck::Deadline(_)));
    finish_next_student_write(&mut manager).await;
    assert!(closed.await.unwrap().is_none());
}

#[tokio::test]
async fn replacement_settles_the_earlier_socket_close_and_preserves_queued_events() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let before_start = start - Duration::from_secs(1);
    for end_already_consumed in [false, true] {
        let (exam, clock) = open_test_storage_at(before_start).await;
        let student = StudentKey {
            exam_id: setup_test_exam(&exam, 1, start).await,
            oj_user_id: 1,
        };
        let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
        let (previous, _frames, closed, admitted) = connect_test_student(&hub, student).await;
        let request = manager.requests.try_recv().unwrap();
        manager.handle_request(request);
        finish_next_student_write(&mut manager).await;
        admitted.await.unwrap();

        let (replacement, mut frames, _close, mut admitted) =
            connect_test_student(&hub, student).await;
        let permit = hub.budget().try_acquire(64).unwrap();
        let processed = hub
            .enqueue_reliable(
                previous,
                ClientMessage::Event {
                    seq: 1,
                    event: ExamEvent::Incident(ClientIncident {
                        code: IncidentCode::NavigationDenied,
                        occurred_at: before_start,
                        detail: None,
                    }),
                },
                Instant::now() - Duration::from_secs(1),
                permit,
            )
            .await
            .unwrap();
        let current = manager
            .students
            .get_mut(&student)
            .unwrap()
            .current
            .as_mut()
            .unwrap();
        let end = hub.observe_end(DisconnectReason::Closed, None);
        current.transport_end.record(&end);
        // The reliable frame arrived before the deadline that has now expired.
        current.deadline = Instant::now();
        hub.end_observed(previous, end.clone()).await;

        clock.store(start.unix_timestamp(), Ordering::Relaxed);
        for _ in 0..2 {
            let request = manager.requests.try_recv().unwrap();
            manager.handle_request(request);
            if !end_already_consumed {
                manager.pump_writer();
                assert!(
                    manager.in_flight_ops.is_empty(),
                    "wait for the socket's End"
                );
                assert!(!manager.students[&student].closing);
            }
        }
        let request = manager.requests.try_recv().unwrap();
        manager.handle_request(request);
        // The old event and disconnect both commit before the replacement.
        for _ in 0..3 {
            finish_next_student_write(&mut manager).await;
        }
        assert!(processed.await.is_ok());
        assert!(closed.await.unwrap().is_none());
        admitted.try_recv().expect("replacement should be admitted");
        assert!(matches!(
            frames.try_recv().unwrap(),
            ServerMessage::Sync {
                phase: ExamPhase::Running,
                ack_event_through: 1,
                ..
            },
        ));

        manager.handle_request(Request::End {
            connection: previous,
            end,
        });
        manager.pump_writer();
        assert!(manager.in_flight_ops.is_empty());
        assert_eq!(
            manager.students[&student]
                .current
                .as_ref()
                .unwrap()
                .connection
                .id,
            replacement.id,
        );
        let rows = student_incidents(&exam, student).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0].source,
            cvbbmso_protocol::admin::IncidentSource::Client
        );
    }
}

async fn queue_test_incident(
    hub: &Hub,
    connection: Connection,
    seq: i64,
    occurred_at: OffsetDateTime,
) -> oneshot::Receiver<SessionAck> {
    hub.enqueue_reliable(
        connection,
        ClientMessage::Event {
            seq,
            event: ExamEvent::Incident(ClientIncident {
                code: IncidentCode::NavigationDenied,
                occurred_at,
                detail: Some(format!("event {seq}")),
            }),
        },
        Instant::now(),
        hub.budget().try_acquire(64).unwrap(),
    )
    .await
    .unwrap()
}

async fn assert_revoked_runtime(
    exam: &ExamService,
    student: StudentKey,
    heartbeat: OffsetDateTime,
    old_closed: oneshot::Receiver<Option<SocketError>>,
) {
    assert_eq!(
        old_closed.await.unwrap().unwrap().code,
        error_code::NOT_ENROLLED
    );
    let output = exam
        .admin()
        .execute(
            "staff".into(),
            AdminOperation::StudentsShow {
                exam_id: student.exam_id,
                oj_user_id: student.oj_user_id,
            },
        )
        .await
        .unwrap();
    let AdminOutput::Student(runtime) = output else {
        panic!("expected the revoked student's runtime");
    };
    assert!(!runtime.connected);
    assert_eq!(runtime.last_seen_at, Some(heartbeat));
}

fn queue_test_removal(
    hub: &Hub,
    student: StudentKey,
) -> oneshot::Receiver<Result<AdminOutput, DomainError>> {
    let (reply, removal) = oneshot::channel();
    assert!(
        hub.requests
            .try_send(Request::Admin {
                actor: "staff".into(),
                op: AdminOperation::ParticipantsRemove {
                    exam_id: student.exam_id,
                    oj_user_id: student.oj_user_id,
                },
                reply,
            })
            .is_ok()
    );
    removal
}

async fn finish_queued_admissions(
    manager: &mut Manager,
    first: (mpsc::Receiver<ServerMessage>, oneshot::Receiver<Instant>),
    second: (mpsc::Receiver<ServerMessage>, oneshot::Receiver<Instant>),
) {
    for (mut frames, mut admitted) in [first, second] {
        assert_eq!(
            admitted.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        finish_next_student_write(manager).await;
        assert!(admitted.try_recv().is_ok());
        assert!(matches!(
            frames.try_recv().unwrap(),
            ServerMessage::Sync {
                ack_event_through: 2,
                ..
            }
        ));
    }
}

async fn fill_writer_before_removal(manager: &mut Manager, student: StudentKey) {
    let (handle, completions, writer) = DatabaseWriter::new(
        Arc::clone(&manager.exam),
        WriterConfig {
            queue_capacity: 1,
            ..WriterConfig::default()
        },
    );
    manager.writer = handle;
    manager.completions = completions;
    assert!(manager.writer.try_send(WriterRequest::StorageProbe).is_ok());
    manager.pump_writer();
    assert!(manager.writer_backpressured);
    assert!(matches!(
        manager.students[&student].pending.front(),
        Some(PendingOp::AdminRemove { .. })
    ));
    manager.writer_task = Some(tokio::spawn(writer.run()));
    let probe = manager.completions.recv().await.unwrap();
    manager.handle_batch_completion(probe);
}

async fn exercise_removal_between_queued_admissions(remove_before_start: bool) {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let heartbeat = start - Duration::from_secs(1);
    let (exam, clock) = open_test_storage_at(heartbeat - Duration::from_secs(1)).await;
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 1, start).await,
        oj_user_id: 1,
    };
    let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    let (old, _frames, old_closed, admitted) = connect_test_student(&hub, student).await;
    let request = manager.requests.try_recv().unwrap();
    manager.handle_request(request);
    finish_next_student_write(&mut manager).await;
    admitted.await.unwrap();

    clock.store(heartbeat.unix_timestamp(), Ordering::Relaxed);
    manager.heartbeats.record(student, old.id, heartbeat);
    let (_, mut first_frames, first_closed, mut first_admitted) =
        connect_test_student(&hub, student).await;
    let before_removal = queue_test_incident(&hub, old, 1, heartbeat).await;
    let mut removal = queue_test_removal(&hub, student);
    let (second, mut second_frames, _second_closed, mut second_admitted) =
        connect_test_student(&hub, student).await;
    let mut after_removal = queue_test_incident(&hub, old, 2, heartbeat).await;
    let end = hub.observe_end(DisconnectReason::Closed, None);
    manager.students[&student]
        .current
        .as_ref()
        .unwrap()
        .transport_end
        .record(&end);
    hub.end_observed(old, end).await;

    if !remove_before_start {
        clock.store(start.unix_timestamp(), Ordering::Relaxed);
    }
    for _ in 0..5 {
        let request = manager.requests.try_recv().unwrap();
        manager.handle_request(request);
        manager.pump_writer();
        assert!(manager.in_flight_ops.is_empty());
    }
    let request = manager.requests.try_recv().unwrap();
    manager.handle_request(request);
    finish_next_student_write(&mut manager).await;
    assert!(before_removal.await.is_ok());
    if remove_before_start {
        fill_writer_before_removal(&mut manager, student).await;
    }
    finish_next_student_write(&mut manager).await;
    let removal = removal
        .try_recv()
        .expect("removal should run before disconnect");

    if remove_before_start {
        assert!(matches!(removal, Ok(AdminOutput::ParticipantRemoved)));
        assert_eq!(
            after_removal.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(
            first_admitted.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(
            second_admitted.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert!(first_frames.try_recv().is_err());
        assert!(second_frames.try_recv().is_err());
        assert_revoked_runtime(&exam, student, heartbeat, old_closed).await;
    } else {
        assert!(matches!(removal, Err(DomainError::Conflict)));
        finish_next_student_write(&mut manager).await;
        assert!(after_removal.try_recv().is_ok());
        finish_next_student_write(&mut manager).await;
        assert!(old_closed.await.unwrap().is_none());
    }
    let rows = student_incidents(&exam, student).await;
    let expected = if remove_before_start { 1 } else { 2 };
    assert_eq!(rows.len(), expected, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| row.source == cvbbmso_protocol::admin::IncidentSource::Client)
    );
    if !remove_before_start {
        finish_queued_admissions(
            &mut manager,
            (first_frames, first_admitted),
            (second_frames, second_admitted),
        )
        .await;
        assert!(first_closed.await.unwrap().is_none());
        let current = manager.students[&student].current.as_ref().unwrap();
        assert_eq!(current.connection.id, second.id);
    }
}

#[tokio::test]
async fn failed_removal_keeps_events_on_each_side_of_the_barrier_before_replacement() {
    exercise_removal_between_queued_admissions(false).await;
}

#[tokio::test]
async fn successful_removal_rejects_waiting_admissions_and_later_events() {
    exercise_removal_between_queued_admissions(true).await;
}

#[tokio::test]
async fn pending_replacement_cannot_bypass_lost_recovery_after_failed_admin_removal() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let (exam, clock) = open_test_storage_at(start - Duration::from_secs(1)).await;
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 1, start).await,
        oj_user_id: 1,
    };
    let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    let (previous, _frames, closed, admitted) = connect_test_student(&hub, student).await;
    let request = manager.requests.try_recv().unwrap();
    manager.handle_request(request);
    finish_next_student_write(&mut manager).await;
    admitted.await.unwrap();

    manager.begin_end(previous, DisconnectReason::Closed, None);
    let queued = manager
        .students
        .get_mut(&student)
        .unwrap()
        .pending
        .pop_front()
        .unwrap();
    let (_, _, disconnect) = manager.prepare_dispatch(student, queued).unwrap();
    clock.store(start.unix_timestamp(), Ordering::Relaxed);
    let (reply, mut removal) = oneshot::channel();
    manager.handle_request(Request::Admin {
        actor: "staff".into(),
        op: AdminOperation::ParticipantsRemove {
            exam_id: student.exam_id,
            oj_user_id: student.oj_user_id,
        },
        reply,
    });
    let (replacement, _frames, _close, mut admitted) = connect_test_student(&hub, student).await;
    let request = manager.requests.try_recv().unwrap();
    manager.handle_request(request);

    // Fail the first disconnect while both the removal and the replacement are already queued.
    let failure = Arc::new(DomainError::from(sea_orm::DbErr::ConnectionAcquire(
        sea_orm::ConnAcquireErr::Timeout,
    )));
    manager.complete_student_op(student, disconnect.kind, None, Some(&failure));
    assert!(closed.await.unwrap().is_none());

    finish_next_student_write(&mut manager).await;
    assert!(matches!(removal.try_recv(), Ok(Err(DomainError::Conflict))));
    for _ in 0..2 {
        finish_next_student_write(&mut manager).await;
    }
    admitted.try_recv().expect("replacement should be admitted");
    assert_eq!(
        manager.students[&student]
            .current
            .as_ref()
            .unwrap()
            .connection
            .id,
        replacement.id,
    );
    let rows = student_incidents(&exam, student).await;
    assert!(rows.is_empty(), "{rows:?}");
}

#[tokio::test]
async fn socket_end_keeps_the_observation_time_while_the_hub_mailbox_is_full() {
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    for reason in [DisconnectReason::Closed, DisconnectReason::HeartbeatTimeout] {
        let (exam, clock) = open_test_storage_at(start - Duration::from_secs(1)).await;
        let student = StudentKey {
            exam_id: setup_test_exam(&exam, 1, start).await,
            oj_user_id: 1,
        };
        let (mut hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
        (hub.requests, manager.requests) = mpsc::channel(1);
        let (connection, _frames, _close, admitted) = connect_test_student(&hub, student).await;
        let request = manager.requests.recv().await.unwrap();
        manager.handle_request(request);
        manager.pump_writer();
        let completion = manager.completions.recv().await.unwrap();
        manager.handle_batch_completion(completion);
        admitted.await.unwrap();

        let current = manager
            .students
            .get_mut(&student)
            .unwrap()
            .current
            .as_mut()
            .unwrap();
        current.deadline = Instant::now();

        // The socket observes the disconnect before start; the mailbox opens after start.
        assert!(hub.requests.try_send(Request::ScheduleTick).is_ok());
        let end = hub.end(connection, reason, None);
        tokio::pin!(end);
        tokio::select! {
            biased;
            () = &mut end => panic!("the Hub mailbox should still be full"),
            () = std::future::ready(()) => {}
        }
        clock.store(start.unix_timestamp(), Ordering::Relaxed);
        assert!(matches!(
            manager.requests.recv().await,
            Some(Request::ScheduleTick)
        ));
        end.await;

        let request = manager.requests.recv().await.unwrap();
        manager.handle_request(request);
        manager.pump_writer();
        let completion = manager.completions.recv().await.unwrap();
        manager.handle_batch_completion(completion);

        let stored = exam
            .admin()
            .execute(
                "staff".into(),
                AdminOperation::StudentsShow {
                    exam_id: student.exam_id,
                    oj_user_id: student.oj_user_id,
                },
            )
            .await
            .unwrap();
        assert!(matches!(stored, AdminOutput::Student(row) if !row.connected));
        let recorded = exam
            .admin()
            .execute(
                "staff".into(),
                AdminOperation::IncidentsList {
                    exam_id: student.exam_id,
                    oj_user_id: Some(student.oj_user_id),
                    kind: None,
                    since: None,
                    until: None,
                },
            )
            .await
            .unwrap();
        let AdminOutput::Incidents(rows) = recorded else {
            panic!("expected incidents");
        };
        assert!(rows.is_empty(), "{reason:?}: {rows:?}");
    }
}

#[tokio::test]
async fn backpressure_resume_updates_real_hub_deadline_for_queued_heartbeat() {
    use cvbbmso_domain::{AdminOperation, AdminOutput};
    use cvbbmso_protocol::ServerMessage;
    use tokio::sync::mpsc::unbounded_channel;

    let files = tempfile::tempdir().unwrap();
    let db_path = files.path().join("backpressure.sqlite");
    let exam = Arc::new(
        ExamService::open(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap(),
    );
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 7, start).await,
        oj_user_id: 7,
    };

    let timeout = Duration::from_millis(300);
    let config = HubConfig {
        heartbeat_timeout: timeout,
        max_per_conn_pending: 2,
        writer: WriterConfig {
            group_commit_delay: Duration::from_millis(450),
            ..WriterConfig::default()
        },
        ..HubConfig::default()
    };
    let (hub, manager) = Manager::with_config(Arc::clone(&exam), config);
    let batch_waiting = Arc::clone(&manager.batch_waiting);
    let manager_task = tokio::spawn(manager.run());

    let (connection, mut frames_rx, mut close_rx, admitted_rx) =
        connect_test_student(&hub, student).await;
    let initial_deadline = admitted_rx.await.unwrap();
    assert!(matches!(
        frames_rx.recv().await,
        Some(ServerMessage::Sync { .. })
    ));

    let (ws_tx, ws_rx) = unbounded_channel::<Result<Message, axum::Error>>();
    let mut reader = Box::pin(futures_util::stream::unfold(ws_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let event = |seq| {
        Message::Text(
            serde_json::to_string(&ClientMessage::Event {
                seq,
                event: ExamEvent::Incident(ClientIncident {
                    code: IncidentCode::NavigationDenied,
                    occurred_at: start,
                    detail: None,
                }),
            })
            .unwrap()
            .into(),
        )
    };
    let heartbeat = Message::Text(
        serde_json::to_string(&ClientMessage::Heartbeat)
            .unwrap()
            .into(),
    );
    let reader_hub = hub.clone();
    let reader_task = tokio::spawn(async move {
        let end = read_frames(&mut reader, &reader_hub, connection, initial_deadline)
            .await
            .expect("expected the reader to observe the close");
        reader_hub.end_observed(connection, end).await;
    });

    // Event #1 enters DatabaseWriter (450ms > 300ms timeout); event #2 fills max_per_conn_pending=2.
    let wait1 = batch_waiting.notified();
    tokio::pin!(wait1);
    wait1.as_mut().enable();
    ws_tx.send(Ok(event(1))).unwrap();
    ws_tx.send(Ok(event(2))).unwrap();
    wait1.await;

    // Wait until event #1 commits (>300ms) and event #2 enters DatabaseWriter.
    batch_waiting.notified().await;

    // Backpressure cleared and deadline refreshed; queued heartbeat and event #3 must succeed.
    assert!(ws_tx.send(Ok(heartbeat)).is_ok());
    assert!(ws_tx.send(Ok(event(3))).is_ok());
    hub.barrier().await;

    assert!(close_rx.try_recv().is_err());
    let op = AdminOperation::EventsList {
        exam_id: student.exam_id,
        oj_user_id: student.oj_user_id,
    };
    let AdminOutput::Events(events) = exam.admin().execute("staff".into(), op).await.unwrap()
    else {
        panic!("expected events");
    };
    assert_eq!(
        events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    ws_tx.send(Ok(Message::Close(None))).unwrap();
    reader_task.await.unwrap();
    manager_task.abort();
}

#[tokio::test]
async fn idle_storage_fault_recovers_on_schedule_tick_and_admits_next_connect() {
    use cvbbmso_protocol::{ClientHello, ClientState, ExecutionState, Platform, RecordingState};

    let files = tempfile::tempdir().unwrap();
    let db_path = files.path().join("backpressure.sqlite");
    let exam = Arc::new(
        ExamService::open(&format!("sqlite://{}?mode=rwc", db_path.display()))
            .await
            .unwrap(),
    );
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let exam_id = setup_test_exam(&exam, 1, start).await;

    let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    let recovered = Arc::clone(&manager.storage_recovered);
    let storage_err = DomainError::from(sea_orm::DbErr::ConnectionAcquire(
        sea_orm::ConnAcquireErr::Timeout,
    ));
    assert!(storage_err.is_storage_fault());
    manager.handle_batch_completion(WriteCompletion::Batch {
        ops: Vec::new(),
        heartbeat_batches: Vec::new(),
        probed: false,
        batch_error: Some(Arc::new(storage_err)),
    });
    assert_eq!(manager.storage, StorageHealth::Faulted);
    let manager_task = tokio::spawn(manager.run());

    let student = StudentKey {
        exam_id,
        oj_user_id: 1,
    };
    let hello = || ClientHello {
        device_id: Uuid::new_v4(),
        instance_id: Uuid::new_v4(),
        platform: Platform::Windows,
        state: ClientState {
            execution: ExecutionState::Ready,
            recording: RecordingState::Idle,
        },
    };

    // First admission while storage_fault is active is rejected.
    let (frames_tx, _frames_rx) = mpsc::channel(4);
    let (close_tx, close_rx) = oneshot::channel();
    let (admitted_tx, _admitted_rx) = oneshot::channel();
    assert!(
        hub.connect(
            Connection {
                student,
                id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
            hello(),
            "test@example.test".into(),
            Peer {
                frames: frames_tx,
                close: close_tx,
                admitted: admitted_tx,
                transport_end: TransportEnd::default(),
            },
        )
        .await
    );
    assert!(close_rx.await.unwrap().is_some());

    // An idle schedule tick probes storage and clears storage_fault.
    let notified = recovered.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    hub.trigger_schedule().await;
    notified.await;

    let (frames_tx, mut frames_rx) = mpsc::channel(4);
    let (close_tx, _close_rx) = oneshot::channel();
    let (admitted_tx, admitted_rx) = oneshot::channel();
    assert!(
        hub.connect(
            Connection {
                student,
                id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
            hello(),
            "test@example.test".into(),
            Peer {
                frames: frames_tx,
                close: close_tx,
                admitted: admitted_tx,
                transport_end: TransportEnd::default(),
            },
        )
        .await
    );
    admitted_rx.await.unwrap();
    assert!(matches!(
        frames_rx.recv().await,
        Some(ServerMessage::Sync { .. })
    ));

    manager_task.abort();
}

#[tokio::test]
async fn unrelated_batch_completion_preserves_in_flight_heartbeat_snapshot() {
    let exam = Arc::new(ExamService::open("sqlite::memory:").await.unwrap());
    let (_hub, mut manager) = Manager::new(exam, Duration::from_secs(25));
    let student = StudentKey {
        exam_id: Uuid::new_v4(),
        oj_user_id: 9,
    };
    let conn_id = Uuid::new_v4();
    let (frames_tx, _frames_rx) = mpsc::channel(4);
    let (close_tx, _close_rx) = oneshot::channel();
    manager.students.insert(
        student,
        StudentSlot {
            current: Some(Current {
                connection: Connection {
                    student,
                    id: conn_id,
                    request_id: Uuid::new_v4(),
                },
                deadline: Instant::now() + Duration::from_secs(25),
                backpressure_paused: false,
                frames: frames_tx,
                close: close_tx,
                transport_end: TransportEnd::default(),
                state: cvbbmso_protocol::ClientState {
                    execution: cvbbmso_protocol::ExecutionState::Ready,
                    recording: cvbbmso_protocol::RecordingState::Idle,
                },
                exam_times: None,
                start: None,
                end: None,
            }),
            ..StudentSlot::default()
        },
    );

    let active_batch_id = Uuid::new_v4();
    let mut snapshot = HashMap::new();
    snapshot.insert(
        student,
        HeartbeatEntry {
            connection_id: conn_id,
            last_seen_at: OffsetDateTime::UNIX_EPOCH,
        },
    );
    manager.heartbeats.in_flight = Some((active_batch_id, snapshot));

    // Unrelated batch completion must leave in_flight intact.
    manager.handle_batch_completion(WriteCompletion::Batch {
        ops: Vec::new(),
        heartbeat_batches: vec![Uuid::new_v4()],
        probed: false,
        batch_error: None,
    });
    assert!(manager.heartbeats.in_flight.is_some());

    // Actual heartbeat batch failure must recover the snapshot back into dirty.
    manager.handle_batch_completion(WriteCompletion::Batch {
        ops: Vec::new(),
        heartbeat_batches: vec![active_batch_id],
        probed: false,
        batch_error: Some(Arc::new(DomainError::InvalidInput)),
    });
    assert!(manager.heartbeats.in_flight.is_none());
    assert!(manager.heartbeats.dirty.contains_key(&student));
}

#[tokio::test]
async fn busy_storage_probe_requeues_and_recovers_after_unlock() {
    use sea_orm::{
        ConnectionTrait, Database, SqliteTransactionMode, TransactionOptions, TransactionTrait,
    };

    let files = tempfile::tempdir().unwrap();
    let db_path = files.path().join("probe_busy.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let exam = Arc::new(ExamService::open(&url).await.unwrap());
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 1, start).await,
        oj_user_id: 1,
    };

    let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    let recovered = Arc::clone(&manager.storage_recovered);
    manager.storage = StorageHealth::Faulted;
    let manager_task = tokio::spawn(manager.run());

    // Hold an exclusive SQLite write lock so the first storage probe fails with SQLITE_BUSY.
    let locker = Database::connect(&url).await.unwrap();
    let lock_tx = locker
        .begin_with_options(TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = lock_tx.execute_unprepared("SELECT 1").await.unwrap();

    hub.trigger_schedule().await;
    time::sleep(Duration::from_millis(350)).await;
    hub.barrier().await;

    // Admission must still be rejected while locked.
    let (_, _, close_rx, _) = connect_test_student(&hub, student).await;
    assert!(close_rx.await.unwrap().is_some());

    // Release the lock and verify the next schedule tick probes again and recovers admissions.
    lock_tx.rollback().await.unwrap();
    let notified = recovered.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    hub.trigger_schedule().await;
    notified.await;

    let (_, mut frames_rx, _, admitted_rx) = connect_test_student(&hub, student).await;
    admitted_rx.await.unwrap();
    assert!(matches!(
        frames_rx.recv().await,
        Some(cvbbmso_protocol::ServerMessage::Sync { .. })
    ));

    manager_task.abort();
}

fn make_test_current(
    connection: Connection,
    deadline: Instant,
    backpressure_paused: bool,
) -> (
    Current,
    mpsc::Receiver<cvbbmso_protocol::ServerMessage>,
    oneshot::Receiver<Option<SocketError>>,
) {
    let (frames_tx, frames_rx) = mpsc::channel(4);
    let (close_tx, close_rx) = oneshot::channel();
    let current = Current {
        connection,
        deadline,
        backpressure_paused,
        frames: frames_tx,
        close: close_tx,
        transport_end: TransportEnd::default(),
        state: cvbbmso_protocol::ClientState {
            execution: cvbbmso_protocol::ExecutionState::Ready,
            recording: cvbbmso_protocol::RecordingState::Idle,
        },
        exam_times: None,
        start: None,
        end: None,
    };
    (current, frames_rx, close_rx)
}

#[tokio::test]
async fn deferred_command_ack_rechecks_and_delivers_after_failed_removal() {
    use cvbbmso_protocol::{
        ClientHello, ClientState, ExecutionState, Platform, RecordingState, ServerMessage,
    };

    let files = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}?mode=rwc",
        files.path().join("deferred_ack.sqlite").display()
    );
    let exam = Arc::new(ExamService::open(&url).await.unwrap());
    let start = OffsetDateTime::from_unix_timestamp(2_000_000_000).unwrap();
    let student = StudentKey {
        exam_id: setup_test_exam(&exam, 11, start).await,
        oj_user_id: 11,
    };
    let conn_id = Uuid::new_v4();
    let connection = Connection {
        student,
        id: conn_id,
        request_id: Uuid::new_v4(),
    };
    let state = ClientState {
        execution: ExecutionState::Ready,
        recording: RecordingState::Idle,
    };
    let hello = ClientHello {
        device_id: Uuid::new_v4(),
        instance_id: Uuid::new_v4(),
        platform: Platform::Windows,
        state,
    };
    exam.execute_batch(
        vec![BatchWrite::Connect {
            exam_id: student.exam_id,
            oj_user_id: student.oj_user_id,
            connection_id: conn_id,
            hello,
            observed_at: start,
        }],
        Vec::new(),
    )
    .await
    .unwrap();

    let (hub, mut manager) = Manager::new(Arc::clone(&exam), Duration::from_secs(25));
    let op_id = Uuid::new_v4();
    let (current, mut frames_rx, _close_rx) =
        make_test_current(connection, Instant::now() + Duration::from_secs(25), false);
    manager.students.insert(
        student,
        StudentSlot {
            current: Some(current),
            executing: Some(op_id),
            barrier: true,
            ..StudentSlot::default()
        },
    );
    let (reply_tx, reply_rx) = oneshot::channel();
    let kind = InFlightKind::AdminRemove { reply: reply_tx };
    manager.in_flight_ops.insert(
        op_id,
        InFlightOp {
            operation_id: op_id,
            student,
            kind,
        },
    );

    let command_id = Uuid::new_v4();
    let permit = hub.budget().try_acquire(64).unwrap();
    let (processed_tx, mut processed_rx) = oneshot::channel();
    manager.handle_read_check(ReadCheckCompletion {
        connection,
        command_id,
        result: Ok(()),
        permit,
        processed: processed_tx,
    });
    assert!(frames_rx.try_recv().is_err());
    assert!(processed_rx.try_recv().is_err());

    manager.handle_batch_completion(WriteCompletion::Batch {
        ops: vec![(op_id, Some(Err(DomainError::Conflict)))],
        heartbeat_batches: Vec::new(),
        probed: false,
        batch_error: None,
    });
    assert!(matches!(
        reply_rx.await.unwrap(),
        Err(DomainError::Conflict)
    ));

    let rechecked = manager.read_checks_rx.recv().await.unwrap();
    manager.handle_read_check(rechecked);
    assert_eq!(
        frames_rx.try_recv().unwrap(),
        ServerMessage::CommandAck { command_id }
    );
    assert!(matches!(
        processed_rx.try_recv().unwrap(),
        SessionAck::Deadline(_)
    ));
}

#[tokio::test]
async fn backpressure_pause_preserves_busy_retry_delay_past_old_deadline() {
    use sea_orm::{
        ConnectionTrait, Database, SqliteTransactionMode, TransactionOptions, TransactionTrait,
    };

    let files = tempfile::tempdir().unwrap();
    let db_path = files.path().join("retry_delay.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let exam = Arc::new(ExamService::open(&url).await.unwrap());

    // Capture a real SQLITE_BUSY DomainError.
    let locker = Database::connect(&url).await.unwrap();
    let lock_tx = locker
        .begin_with_options(TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..Default::default()
        })
        .await
        .unwrap();
    let _ = lock_tx.execute_unprepared("SELECT 1").await.unwrap();
    let busy_err = exam.probe_storage().await.unwrap_err();
    assert!(busy_err.is_storage_busy());
    lock_tx.rollback().await.unwrap();

    time::pause();
    let (hub, mut manager) = Manager::new(exam, Duration::from_secs(25));
    let student = StudentKey {
        exam_id: Uuid::new_v4(),
        oj_user_id: 21,
    };
    let connection = Connection {
        student,
        id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let old_deadline = Instant::now();
    time::advance(Duration::from_secs(2)).await;
    let now = Instant::now();
    assert!(now > old_deadline);

    let (frames_tx, _frames_rx) = mpsc::channel(4);
    let (close_tx, _close_rx) = oneshot::channel();
    manager.students.insert(
        student,
        StudentSlot {
            current: Some(Current {
                connection,
                deadline: old_deadline,
                backpressure_paused: true,
                frames: frames_tx,
                close: close_tx,
                transport_end: TransportEnd::default(),
                state: cvbbmso_protocol::ClientState {
                    execution: cvbbmso_protocol::ExecutionState::Ready,
                    recording: cvbbmso_protocol::RecordingState::Idle,
                },
                exam_times: None,
                start: None,
                end: None,
            }),
            ..StudentSlot::default()
        },
    );

    let permit = hub.budget().try_acquire(64).unwrap();
    let (processed_tx, _processed_rx) = oneshot::channel();
    manager.handle_reliable_error(
        student,
        connection,
        ReliableOp::Status(cvbbmso_protocol::ClientState {
            execution: cvbbmso_protocol::ExecutionState::Ready,
            recording: cvbbmso_protocol::RecordingState::Idle,
        }),
        OffsetDateTime::UNIX_EPOCH,
        1,
        permit,
        processed_tx,
        &busy_err,
    );

    let (&(retry_at, _), _) = manager
        .retry_timers
        .first_key_value()
        .expect("expected scheduled busy retry");
    assert!(retry_at >= now + WRITE_RETRY_DELAY);
}
