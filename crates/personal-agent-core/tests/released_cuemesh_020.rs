//! Opt-in SDK acceptance against a separately launched, explicitly disposable,
//! checksum-verified released CueMesh 0.20.0 authority and synthetic ACP agent.
//! The SDK does not launch a daemon and this test is never run by default.
#![cfg(feature = "http-adapter")]

use std::thread;
use std::time::{Duration, Instant};

use personal_agent_core::http_adapter::{
    CueMeshHttpAuthority, HttpAdapterConfig, NotificationMode, ScheduleRequest, UserTaskHint,
    UserTaskIntent,
};
use personal_agent_core::readiness::ReadinessState;
use personal_agent_core::service::ServiceError;

#[test]
#[ignore = "requires a separately launched disposable released 0.20.0 authority"]
fn released_cuemesh_020_two_client_sdk_contract() {
    assert_eq!(
        std::env::var("PERSONAL_AGENT_DISPOSABLE_AUTHORITY").as_deref(),
        Ok("0.20.0"),
        "never run this mutating acceptance against an existing service"
    );
    let origin = std::env::var("PERSONAL_AGENT_FIXTURE_ORIGIN").expect("isolated fixture origin");
    let token = std::env::var("PERSONAL_AGENT_FIXTURE_TOKEN").expect("synthetic fixture token");
    let agent = "sdk-compat-fixture";
    let make = |token: &str| {
        let mut config = HttpAdapterConfig::loopback(&origin, agent, token);
        config.notification = NotificationMode::Silent;
        CueMeshHttpAuthority::new(config).expect("loopback fixture authority")
    };
    let a = make(&token);
    let b = make(&token);
    assert!(matches!(
        make("invalid-fixture-token").list_schedules(),
        Err(ServiceError::Unauthorized { .. } | ServiceError::PermissionDenied { .. })
    ));
    let readiness = a
        .first_run_readiness(false)
        .expect("read-only runtime discovery");
    // A declared runtime fixture is not an automatic first-run discovery
    // host. Released 0.20.0 omits local_discovery for this setup; preserve
    // the fail-closed classification, rather than interpreting it as Ready.
    assert_eq!(readiness.state, ReadinessState::UnsupportedSnapshot);
    eprintln!(
        "released fixture: invalid identity denied; declared-runtime readiness safely unsupported"
    );
    assert!(
        a.list_schedules()
            .expect("disposable schedule list")
            .is_empty()
    );

    let mut goal = ScheduleRequest {
        id: "sdk-compat-disabled-goal".into(),
        name: "Disposable SDK goal".into(),
        schedule_expr: "0 0 * * *".into(),
        prompt: "Synthetic old goal".into(),
        enabled: false,
    };
    let old = a
        .save_schedule_checked(&goal, None)
        .expect("create disabled goal");
    assert_eq!(
        old.prompt, goal.prompt,
        "authority must persist the original goal"
    );
    let old_revision = old.revision.expect("authority-issued revision");
    assert_eq!(
        b.list_schedules().expect("second client read"),
        vec![old.clone()]
    );
    goal.prompt = "Synthetic current goal".into();
    let current = b
        .save_schedule_checked(&goal, Some(old_revision))
        .expect("second-client revision update");
    let revision = current.revision.expect("updated revision");
    assert!(revision > old_revision);
    assert_eq!(
        current.prompt, goal.prompt,
        "authority must persist the edited goal"
    );
    assert_ne!(
        current.prompt, old.prompt,
        "an advancing revision alone is insufficient"
    );
    assert!(matches!(
        a.run_schedule_now(&goal.id, Some(old_revision)),
        Err(ServiceError::RevisionConflict { expected, current: observed, .. })
            if expected == old_revision && observed == revision
    ));
    assert_eq!(
        a.list_schedules().expect("stale refusal readback"),
        vec![current.clone()]
    );
    eprintln!(
        "released fixture: two clients share revised goal; stale trigger rejected without mutation"
    );

    // Only a synthetic, configured fixture may receive this task.
    let inbox_before = a.get_inbox_summary().expect("initial inbox");
    let hint = UserTaskHint {
        intent: UserTaskIntent::New,
        alias: Some("sdk-compat-task".into()),
        target_id: None,
        summary: Some("Synthetic SDK task".into()),
    };
    let first = a
        .submit_personal_run(
            "Synthetic SDK compatibility receipt",
            "sdk-compat-dedup-key",
            Some(NotificationMode::Silent),
            Some(&hint),
        )
        .expect("run submitted to synthetic runtime");
    let replay = b
        .submit_personal_run(
            "Synthetic SDK compatibility receipt",
            "sdk-compat-dedup-key",
            Some(NotificationMode::Silent),
            Some(&hint),
        )
        .expect("same evidence returns same run");
    assert_eq!(first.run_id, replay.run_id);
    assert_eq!(first.user_task_id, replay.user_task_id);
    let deadline = Instant::now() + Duration::from_secs(30);
    let terminal = loop {
        let run = b
            .get_run(&first.run_id)
            .expect("second-client run readback");
        match run.status.as_deref() {
            Some("completed" | "succeeded" | "success") => break run,
            Some("failed" | "cancelled" | "timed_out") => {
                panic!("synthetic run failed: {:?}", run.status)
            }
            _ if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            _ => panic!("synthetic run did not reach terminal state"),
        }
    };
    assert_eq!(terminal.run_id, first.run_id);
    let task_id = terminal
        .user_task_id
        .as_deref()
        .or(first.user_task_id.as_deref())
        .expect("authority-issued user task ID");
    let journal_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = b.get_user_task_status(task_id).expect("task readback");
        if status.as_deref() == Some("done") {
            break;
        }
        assert!(
            Instant::now() < journal_deadline,
            "journal did not confirm completion: {status:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(b.get_inbox_summary().expect("quiet inbox"), inbox_before);
    eprintln!(
        "released fixture: synthetic task receipt shared, replay deduplicated, silent inbox unchanged"
    );
}

/// Requires separately seeded, disabled disposable schedules with a far-future
/// cron, one DCC-bound and one explicitly unbound. Never dispatches a task.
#[test]
#[ignore = "requires separately seeded disposable released 0.20.0 authority"]
fn released_cuemesh_020_schedule_enable_preserves_config() {
    assert_eq!(
        std::env::var("PERSONAL_AGENT_DISPOSABLE_AUTHORITY").as_deref(),
        Ok("0.20.0")
    );
    let origin = std::env::var("PERSONAL_AGENT_FIXTURE_ORIGIN").expect("fixture origin");
    let token = std::env::var("PERSONAL_AGENT_FIXTURE_TOKEN").expect("fixture token");
    let make = |token: &str| {
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
            &origin,
            "sdk-compat-fixture",
            token,
        ))
        .unwrap()
    };
    let a = make(&token);
    let b = make(&token);
    let initial = a.list_schedules().unwrap();
    assert_eq!(initial.len(), 2);
    for (id, target) in [("sdk-targeted", Some("blender")), ("sdk-unbound", None)] {
        let before = initial
            .iter()
            .find(|row| row.id == id)
            .expect("pre-seeded schedule");
        assert!(!before.enabled);
        assert_eq!(before.revision, Some(1));
        let on = a
            .set_schedule_enabled_checked(id, 1, true)
            .expect("checked enable");
        assert_eq!(on.target_dcc.as_deref(), target);
        assert!(on.schedule.enabled);
        assert_eq!(on.schedule.revision, Some(2));
        assert_eq!(on.schedule.name, before.name);
        assert_eq!(on.schedule.prompt, before.prompt);
        assert_eq!(on.schedule.schedule_expr, before.schedule_expr);
        assert_eq!(b.set_schedule_enabled_checked(id, 2, true).unwrap(), on);
        let paused = b
            .set_schedule_enabled_checked(id, 2, false)
            .expect("checked pause");
        assert_eq!(paused.target_dcc.as_deref(), target);
        assert!(!paused.schedule.enabled);
        assert_eq!(paused.schedule.revision, Some(3));
        assert_eq!(paused.schedule.prompt, before.prompt);
        assert!(matches!(
            a.set_schedule_enabled_checked(id, 1, true),
            Err(ServiceError::RevisionConflict {
                expected: 1,
                current: 3,
                ..
            })
        ));
        assert!(matches!(
            make("bad-fixture-token").set_schedule_enabled_checked(id, 3, true),
            Err(ServiceError::Unauthorized { .. } | ServiceError::PermissionDenied { .. })
        ));
        assert_eq!(
            a.list_schedules()
                .unwrap()
                .into_iter()
                .find(|row| row.id == id),
            Some(paused.schedule)
        );
    }
}
