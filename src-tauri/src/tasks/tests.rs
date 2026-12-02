use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pompom-tasks-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self { root }
    }
    fn scheduler(&self, script: &str) -> Arc<Scheduler> {
        let executable = self.root.join("fake-agent");
        fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        Scheduler::load(
            self.root.join("store"),
            Runners {
                claude: Some(executable.clone()),
                pi: Some(executable),
                path: "/usr/bin:/bin".into(),
            },
        )
        .unwrap()
    }
    fn input(&self) -> TaskInput {
        TaskInput {
            id: None,
            definition: Definition {
                name: "Morning review".into(),
                provider: Provider::Pi,
                cwd: self.root.to_str().unwrap().into(),
                prompt: "Review the changes".into(),
                schedule: Schedule::Interval { minutes: 5 },
                enabled: false,
            },
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn calendar(time: &str, days: Vec<u32>) -> Schedule {
    Schedule::Calendar {
        time: time.into(),
        days,
    }
}
fn utc(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}
fn wait_for_run(scheduler: &Scheduler) -> LastRun {
    for _ in 0..400 {
        scheduler.tick(Local::now()).unwrap();
        if scheduler.lock().unwrap().running.is_empty() {
            return scheduler.lock().unwrap().tasks[0].last_run.clone().unwrap();
        }
        thread::sleep(Sleep::from_millis(10));
    }
    panic!("Fake agent did not finish in time");
}

#[test]
fn interval_daily_and_weekly_next_times() {
    let monday = utc("2026-12-07T08:00:00Z");
    assert_eq!(
        next_after(&Schedule::Interval { minutes: 90 }, monday).unwrap(),
        utc("2026-12-07T09:30:00Z")
    );
    assert_eq!(
        next_after(&calendar("09:00", (1..=7).collect()), monday).unwrap(),
        utc("2026-12-07T09:00:00Z")
    );
    assert_eq!(
        next_after(
            &calendar("09:00", (1..=7).collect()),
            utc("2026-12-07T09:00:00Z")
        )
        .unwrap(),
        utc("2026-12-08T09:00:00Z")
    );
    assert_eq!(
        next_after(
            &calendar("09:00", vec![1, 3, 5]),
            utc("2026-12-11T10:00:00Z")
        )
        .unwrap(),
        utc("2026-12-14T09:00:00Z")
    );
    assert_eq!(
        next_after(&calendar("23:00", vec![7]), monday).unwrap(),
        utc("2026-12-13T23:00:00Z")
    );
}

#[test]
fn rejects_invalid_schedules_and_task_inputs() {
    for schedule in [
        Schedule::Interval { minutes: 0 },
        Schedule::Interval { minutes: 525_601 },
        calendar("24:00", vec![1]),
        calendar("9:00", vec![1]),
        calendar("09:00", vec![]),
        calendar("09:00", vec![0]),
        calendar("09:00", vec![1, 1]),
    ] {
        assert!(schedule.validate().is_err());
    }
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat");
    for field in ["name", "prompt", "cwd"] {
        let mut input = fixture.input();
        match field {
            "name" => input.definition.name = " ".into(),
            "prompt" => input.definition.prompt.clear(),
            _ => input.definition.cwd = "relative".into(),
        }
        assert!(scheduler.save(input).is_err());
    }
    let mut input = fixture.input();
    input.id = Some(Uuid::new_v4().to_string());
    assert!(scheduler.save(input).is_err());
    assert!(scheduler.snapshot().unwrap().tasks.is_empty());
}

#[test]
fn dst_skips_spring_gap_and_fall_repeated_occurrence() {
    // Fresh process gives chrono's Local timezone cache a deterministic TZ without mutating parallel tests.
    if std::env::var_os("POMPOM_TEST_DST").is_none() {
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tasks::tests::dst_skips_spring_gap_and_fall_repeated_occurrence"
            ])
            .env("TZ", "America/New_York")
            .env("POMPOM_TEST_DST", "1")
            .status()
            .unwrap()
            .success());
        return;
    }
    let before_gap = Local.with_ymd_and_hms(2027, 3, 13, 12, 0, 0).unwrap();
    let next = next_after(&calendar("02:30", (1..=7).collect()), before_gap).unwrap();
    assert_eq!(next.with_timezone(&Utc), utc("2027-03-15T06:30:00Z"));
    let before_repeat = Local.with_ymd_and_hms(2027, 11, 6, 12, 0, 0).unwrap();
    let schedule = calendar("01:30", (1..=7).collect());
    let first = next_after(&schedule, before_repeat).unwrap();
    assert_eq!(first.with_timezone(&Utc), utc("2027-11-07T05:30:00Z"));
    assert_eq!(
        next_after(&schedule, first + Duration::minutes(20))
            .unwrap()
            .with_timezone(&Utc),
        utc("2027-11-08T06:30:00Z")
    );
}

#[test]
fn saves_private_tasks_and_preserves_data_on_invalid_store() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat");
    scheduler.save(fixture.input()).unwrap();
    let file = fixture.root.join("store/tasks.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(fixture.root.join("store"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.set_enabled(&id, true).unwrap();
    assert!(scheduler.snapshot().unwrap().tasks[0].next_run.is_some());
    scheduler.set_enabled(&id, false).unwrap();
    assert!(scheduler.snapshot().unwrap().tasks[0].next_run.is_none());
    drop(scheduler);
    fs::write(&file, "{broken").unwrap();
    let runners = Runners::discover(&fixture.root);
    assert!(Scheduler::load(fixture.root.join("store"), runners).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "{broken");
}

#[test]
fn refuses_task_stores_writable_by_other_users() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat");
    scheduler.save(fixture.input()).unwrap();
    drop(scheduler);
    let directory = fixture.root.join("store");
    let file = directory.join("tasks.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(Scheduler::load(directory.clone(), Runners::discover(&fixture.root)).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(Scheduler::load(directory.clone(), Runners::discover(&fixture.root)).is_err());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(Scheduler::load(directory, Runners::discover(&fixture.root)).is_ok());
}

#[test]
fn prevents_second_instance_and_never_executes_when_save_fails() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("touch executed; cat");
    assert!(Scheduler::load(fixture.root.join("store"), Runners::discover(&fixture.root)).is_err());
    scheduler.save(fixture.input()).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    let file = fixture.root.join("store/tasks.json");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(scheduler.run_now(&id).is_err());
    assert!(!fixture.root.join("executed").exists());
    assert!(scheduler.snapshot().unwrap().tasks[0].last_run.is_none());
}

#[test]
fn runs_literal_prompt_in_correct_directory_and_captures_output() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("printf 'cwd=%s\\n' \"$PWD\"; printf 'arg=%s\\n' \"$@\"; cat; printf '\\nerror-stream\\n' >&2");
    let mut input = fixture.input();
    input.definition.provider = Provider::Claude;
    input.definition.prompt =
        "@private.txt\n--dangerously-skip-permissions\n$(touch injected)".into();
    let prompt = input.definition.prompt.clone();
    scheduler.save(input).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    let last = wait_for_run(&scheduler);
    assert_eq!(last.status, RunStatus::Succeeded);
    assert_eq!(last.exit_code, Some(0));
    assert!(last.output.contains(&prompt));
    assert!(last.output.contains("arg=dontAsk"));
    assert!(last.output.contains("error-stream"));
    assert!(last
        .output
        .contains(fixture.root.canonicalize().unwrap().to_str().unwrap()));
    assert!(!fixture.root.join("injected").exists());
    let stored: Document =
        serde_json::from_slice(&fs::read(fixture.root.join("store/tasks.json")).unwrap()).unwrap();
    assert_eq!(
        stored.tasks[0].last_run.as_ref().unwrap().status,
        RunStatus::Succeeded
    );
}

#[test]
fn running_tasks_cannot_overlap_edit_or_delete_and_can_be_cancelled() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat >/dev/null; echo Started; sleep 30");
    scheduler.save(fixture.input()).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    assert!(scheduler.run_now(&id).is_err());
    assert!(scheduler.remove(&id).is_err());
    let mut input = fixture.input();
    input.id = Some(id.clone());
    assert!(scheduler.save(input).is_err());
    scheduler.stop_run(&id).unwrap();
    assert_eq!(wait_for_run(&scheduler).status, RunStatus::Cancelled);
    scheduler.remove(&id).unwrap();
    assert!(scheduler.snapshot().unwrap().tasks.is_empty());
}

#[test]
fn captures_failures_and_bounds_large_output() {
    let fixture = Fixture::new();
    let scheduler = fixture
        .scheduler("cat >/dev/null; head -c 100000 /dev/zero | tr '\\000' x; printf END; exit 7");
    scheduler.save(fixture.input()).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    let last = wait_for_run(&scheduler);
    assert_eq!(last.status, RunStatus::Failed);
    assert_eq!(last.exit_code, Some(7));
    assert!(last.output.len() < 66_000);
    assert!(last.output.contains("truncated"));
    assert!(last.output.ends_with("END"));
}

#[test]
fn missed_runs_are_skipped_due_runs_start_once_and_pause_stops_future_runs() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat; touch executed");
    let mut input = fixture.input();
    input.definition.enabled = true;
    scheduler.save(input).unwrap();
    let now = Local::now();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.lock().unwrap().tasks[0].next_run =
        Some((now - Duration::minutes(10)).with_timezone(&Utc));
    scheduler.tick(now).unwrap();
    assert!(!fixture.root.join("executed").exists());
    assert!(scheduler.snapshot().unwrap().tasks[0].last_run.is_none());
    scheduler.lock().unwrap().tasks[0].next_run = Some(now.with_timezone(&Utc));
    scheduler.tick(now).unwrap();
    scheduler.tick(now).unwrap();
    assert_eq!(wait_for_run(&scheduler).status, RunStatus::Succeeded);
    assert!(fixture.root.join("executed").exists());
    scheduler.set_enabled(&id, false).unwrap();
    fs::remove_file(fixture.root.join("executed")).unwrap();
    scheduler.tick(now + Duration::days(1)).unwrap();
    assert!(!fixture.root.join("executed").exists());
}

#[test]
fn restart_resets_schedule_and_marks_unfinished_runs_interrupted() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat");
    let mut input = fixture.input();
    input.definition.enabled = true;
    scheduler.save(input).unwrap();
    {
        let mut state = scheduler.lock().unwrap();
        state.tasks[0].next_run = Some(utc("2020-01-01T00:00:00Z"));
        state.tasks[0].last_run = Some(LastRun {
            status: RunStatus::Running,
            started_at: Utc::now(),
            finished_at: None,
            exit_code: None,
            output: "partial".into(),
        });
        scheduler.persist(&state.tasks).unwrap();
    }
    drop(scheduler);
    let scheduler = fixture.scheduler("cat");
    let task = &scheduler.snapshot().unwrap().tasks[0];
    assert!(task.next_run.unwrap() > Utc::now());
    assert_eq!(
        task.last_run.as_ref().unwrap().status,
        RunStatus::Interrupted
    );
    assert!(task.last_run.as_ref().unwrap().output.contains("partial"));
}

#[test]
fn long_utf8_prompts_are_delivered_without_blocking_scheduler() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("sleep 0.1; cat");
    let mut input = fixture.input();
    input.definition.prompt = "ż".repeat(16_384);
    let prompt = input.definition.prompt.clone();
    scheduler.save(input).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    let last = wait_for_run(&scheduler);
    assert_eq!(last.status, RunStatus::Succeeded);
    assert_eq!(last.output, prompt);
}

#[test]
fn spawn_errors_are_recorded_instead_of_leaving_task_running() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("touch executed; cat");
    scheduler.save(fixture.input()).unwrap();
    fs::remove_file(fixture.root.join("fake-agent")).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    assert!(scheduler.run_now(&id).is_err());
    let snapshot = scheduler.snapshot().unwrap();
    let last = snapshot.tasks[0].last_run.as_ref().unwrap();
    assert_eq!(last.status, RunStatus::Failed);
    assert!(last.output.contains("Could not start agent"));
    assert!(!fixture.root.join("executed").exists());
    assert!(scheduler.lock().unwrap().running.is_empty());
}

#[test]
fn automatic_occurrences_are_skipped_while_previous_run_is_active() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat >/dev/null; sleep 30");
    let mut input = fixture.input();
    input.definition.enabled = true;
    scheduler.save(input).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    let started = scheduler.snapshot().unwrap().tasks[0]
        .last_run
        .as_ref()
        .unwrap()
        .started_at;
    let now = Local::now();
    scheduler.lock().unwrap().tasks[0].next_run = Some(now.with_timezone(&Utc));
    scheduler.tick(now).unwrap();
    assert_eq!(scheduler.lock().unwrap().running.len(), 1);
    let snapshot = scheduler.snapshot().unwrap();
    assert_eq!(
        snapshot.tasks[0].last_run.as_ref().unwrap().started_at,
        started
    );
    assert!(snapshot.tasks[0].next_run.unwrap() > now.with_timezone(&Utc));
    scheduler.stop_run(&id).unwrap();
    assert_eq!(wait_for_run(&scheduler).status, RunStatus::Cancelled);
}

#[test]
fn stop_escalates_when_agent_ignores_sigterm() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("trap '' TERM; cat >/dev/null; echo READY; sleep 30");
    scheduler.save(fixture.input()).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    for _ in 0..500 {
        if scheduler.snapshot().unwrap().tasks[0]
            .last_run
            .as_ref()
            .unwrap()
            .output
            .contains("READY")
        {
            break;
        }
        thread::sleep(Sleep::from_millis(10));
    }
    let snapshot = scheduler.snapshot().unwrap();
    let last = snapshot.tasks[0].last_run.as_ref().unwrap();
    assert!(
        last.output.contains("READY"),
        "Agent never became ready: {last:?}"
    );
    scheduler.stop_run(&id).unwrap();
    assert_eq!(wait_for_run(&scheduler).status, RunStatus::Cancelled);
}

#[test]
fn normal_shutdown_stops_agents_and_preserves_cancelled_result() {
    let fixture = Fixture::new();
    let scheduler = fixture.scheduler("cat >/dev/null; sleep 30");
    scheduler.save(fixture.input()).unwrap();
    let id = scheduler.snapshot().unwrap().tasks[0].id.clone();
    scheduler.run_now(&id).unwrap();
    scheduler.shutdown();
    assert!(scheduler.lock().unwrap().running.is_empty());
    assert_eq!(
        scheduler.snapshot().unwrap().tasks[0]
            .last_run
            .as_ref()
            .unwrap()
            .status,
        RunStatus::Cancelled
    );
    assert!(scheduler.run_now(&id).is_err());
}
