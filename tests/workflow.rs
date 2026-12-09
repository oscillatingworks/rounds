//! The day-to-day commands: a wait without a limit, status times, open, the checks lock, and the
//! context a new reviewer gets on a thread with earlier rounds.

mod common;

use std::time::{Duration, Instant};

use common::Env;
use serde_json::json;

#[test]
fn a_wait_with_timeout_0_has_no_limit_and_ends_on_the_verdict() {
    let env = Env::new();
    env.request("alpha", "x");
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| env.run(&["wait", "alpha", "--timeout", "0"]));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(
            !waiting.is_finished(),
            "timeout 0 is no limit, not an immediate timeout"
        );
        env.respond("alpha", "changes", "fix it");
        let out = waiting.join().unwrap();
        assert_eq!(out.code, 10, "{}", out.text);
    });
}

#[test]
fn a_wait_sleeps_while_it_waits() {
    // The wait reads the store it watches; those reads must not wake it. Bash's `times` gives the
    // CPU time of the wait, a child of the shell.
    let env = Env::new();
    env.request("alpha", "x");
    let script = format!("{} wait alpha --timeout 3; times", env.tool().display());
    let out = std::process::Command::new("bash")
        .args(["-c", &script])
        .current_dir(&env.project)
        .env("HOME", &env.home)
        .env_remove("ROUNDS_POLL")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let children = text.lines().last().unwrap_or_default();
    let seconds: f64 = children
        .split_whitespace()
        .map(|t| {
            let (m, s) = t.trim_end_matches('s').split_once('m').unwrap();
            m.parse::<f64>().unwrap() * 60.0 + s.parse::<f64>().unwrap()
        })
        .sum();
    assert!(
        seconds < 0.5,
        "a 3-second wait used {seconds}s of CPU: {text}"
    );
}

#[test]
fn status_lists_the_newest_activity_first_with_its_time_and_the_review_time() {
    let env = Env::new();
    env.request("older", "x");
    env.respond("older", "accept", "fine");
    std::thread::sleep(Duration::from_millis(1100));
    env.request("newer", "x");
    let out = env.run(&["status"]);
    assert_eq!(out.code, 0, "{}", out.text);
    let lines: Vec<&str> = out.text.lines().collect();
    assert!(lines[0].starts_with("newer"), "{}", out.text);
    assert!(lines[1].starts_with("older"), "{}", out.text);
    assert!(
        lines[0].contains("ago)") && lines[0].contains("review ") && lines[0].contains(", open"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("review ") && !lines[1].contains(", open"),
        "{}",
        lines[1]
    );
    assert!(lines[0].contains('Z'), "the time is UTC: {}", lines[0]);
}

#[test]
fn the_review_time_leaves_out_the_suspends_the_waits_noted() {
    let env = Env::new();
    env.request("alpha", "x");
    env.respond("alpha", "accept", "fine");
    let threads = env.project.join(".review/rounds");
    let dir = std::fs::read_dir(&threads)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with("-alpha"))
        .unwrap();
    let now = std::time::SystemTime::now();
    let at = |hours_ago: u64| now - Duration::from_secs(hours_ago * 3600);
    let touch = |file: &str, time| {
        std::fs::File::options()
            .write(true)
            .open(dir.join(file))
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    touch("01-request.md", at(3));
    touch("01-response.md", at(1));
    let review_time = || {
        let out = env.run(&["status"]);
        assert_eq!(out.code, 0, "{}", out.text);
        out.text
            .split("review ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap()
            .to_string()
    };
    assert_eq!(review_time(), "2h00m");
    let unix =
        |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    // Lines are `<from> <to> <gap>`: a suspend of `gap` seconds between two wakes of a wait. A
    // suspend before the round; a 50-minute one inside it, seen by the writer's wait and by the
    // reviewer's, which woke at different times; and one that runs past the round's end.
    let (start, end) = (unix(at(3)) + 600, unix(at(2)));
    std::fs::write(
        threads.join(".suspends"),
        format!(
            "{} {} 3600\n{} {} 3000\n",
            unix(at(5)),
            unix(at(4)),
            start - 10,
            end + 1
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join(".suspends"),
        format!(
            "{} {} 3000\n{} {} 4200\n",
            start - 5,
            end + 50,
            unix(at(1)) - 620,
            unix(at(0)) + 1
        ),
    )
    .unwrap();
    assert_eq!(review_time(), "1h00m");
    let out = env.run(&["open", "alpha"]);
    assert!(!out.text.contains(".suspends"), "{}", out.text);
}

#[test]
fn open_prints_the_thread_folder_and_its_newest_file() {
    let env = Env::new();
    env.request("alpha", "x");
    env.respond("alpha", "changes", "fix it");
    let out = env.run(&["open", "alpha"]);
    assert_eq!(out.code, 0, "{}", out.text);
    let lines: Vec<&str> = out.text.lines().collect();
    assert_eq!(lines[0], env.thread_path("alpha").to_str().unwrap());
    assert!(lines[1].ends_with("01-response.md"), "{}", out.text);
}

#[test]
fn checks_run_the_configured_commands_and_exit_with_the_first_failure() {
    let env = Env::new();
    env.config(|c| c["checks"] = json!(["echo first-check", "exit 3", "echo still-runs"]));
    let out = env.run(&["checks"]);
    assert_eq!(out.code, 3, "{}", out.text);
    assert!(out.text.contains("checks lock: waited"), "{}", out.text);
    assert!(
        out.text.contains("$ echo first-check\nfirst-check\nexit 0"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("still-runs"),
        "every check runs: {}",
        out.text
    );
    let out = env.run(&["checks", "--", "echo", "given command"]);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(out.text.contains("given command"), "{}", out.text);
}

#[test]
fn checks_run_one_at_a_time_across_callers() {
    let env = Env::new();
    let started = Instant::now();
    std::thread::scope(|scope| {
        let a = scope.spawn(|| env.run(&["checks", "--", "sleep", "1"]));
        let b = scope.spawn(|| env.run(&["checks", "--", "sleep", "1"]));
        assert_eq!(a.join().unwrap().code, 0);
        assert_eq!(b.join().unwrap().code, 0);
    });
    assert!(
        started.elapsed() >= Duration::from_millis(1900),
        "the two runs overlapped: {:?}",
        started.elapsed()
    );
}

#[test]
fn checks_slots_lets_that_many_runs_work_at_once() {
    let env = Env::new();
    env.config(|c| c["checks_slots"] = json!(2));
    let started = Instant::now();
    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| env.run(&["checks", "--", "sleep", "1"])))
            .collect();
        for run in runs {
            assert_eq!(run.join().unwrap().code, 0);
        }
    });
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(1900),
        "three runs fit in two slots: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(2900),
        "the two slots did not overlap: {elapsed:?}"
    );
}

#[test]
fn checks_slots_go_to_the_waiting_runs_in_the_order_they_asked() {
    // Two runs hold both slots; three more ask, one after another. Each slot that frees goes to
    // the oldest waiting run.
    let env = Env::new();
    env.config(|c| c["checks_slots"] = json!(2));
    let order = env.project.join("order.txt");
    let log = |name: &str, secs: &str| format!("echo {name} >> {}; sleep {secs}", order.display());
    std::thread::scope(|scope| {
        let mut runs = Vec::new();
        for (name, secs, after) in [
            ("a", "1.5", 0),
            ("b", "3", 0),
            ("w1", "1", 400),
            ("w2", "0", 300),
            ("w3", "0", 300),
        ] {
            std::thread::sleep(Duration::from_millis(after));
            let command = log(name, secs);
            let env = &env;
            runs.push(scope.spawn(move || env.run(&["checks", "--", "sh", "-c", &command])));
        }
        for run in runs {
            let out = run.join().unwrap();
            assert_eq!(out.code, 0, "{}", out.text);
        }
    });
    let text = std::fs::read_to_string(&order).unwrap();
    let names: Vec<&str> = text.lines().collect();
    assert_eq!(names[2..], ["w1", "w2", "w3"], "{text}");
}

/// The kit's checks log in /tmp, the fallback for a caller that cannot write the kit.
fn tmp_checks_log(env: &Env) -> std::path::PathBuf {
    let kit = env.project.join(".review").canonicalize().unwrap();
    let hash = kit
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
    std::path::PathBuf::from(format!("/tmp/rounds-checks-{hash:016x}.log"))
}

#[test]
fn a_checks_run_adds_one_line_to_the_checks_log() {
    let env = Env::new();
    env.config(|c| c["checks"] = json!(["echo one", "exit 4"]));
    let out = env.run(&["checks"]);
    assert_eq!(out.code, 4, "{}", out.text);
    let text = std::fs::read_to_string(env.project.join(".review").join("checks.log")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let record: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(record["exit"], 4, "{text}");
    assert_eq!(record["command"], "echo one && exit 4", "{text}");
    assert_eq!(record["cwd"], env.project.to_str().unwrap(), "{text}");
    assert!(record["waited_s"].is_number(), "{text}");
    assert!(record["ran_s"].is_number(), "{text}");
    let asked = record["asked"].as_str().unwrap();
    assert!(asked.len() == 20 && asked.ends_with('Z'), "{text}");
}

#[test]
fn a_checks_run_that_cannot_write_the_kit_logs_in_tmp() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let kit = env.project.join(".review");
    let tmp_log = tmp_checks_log(&env);
    let _ = std::fs::remove_file(&tmp_log);
    std::fs::set_permissions(&kit, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = env.run(&["checks", "--", "true"]);
    std::fs::set_permissions(&kit, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = std::fs::read_to_string(&tmp_log).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp_log);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(!out.text.contains("warning"), "{}", out.text);
    assert!(!kit.join("checks.log").exists());
    assert_eq!(text.lines().count(), 1, "{text}");
}

#[test]
fn checks_stats_sums_up_the_runs_per_folder() {
    let env = Env::new();
    let sub = env.project.join("HumanScale-qa");
    std::fs::create_dir_all(&sub).unwrap();
    for command in ["true", "exit 2"] {
        let out = env.run_with(&["checks", "--", "sh", "-c", command], None, &[], &sub);
        assert!(out.text.contains("checks lock"), "{}", out.text);
    }
    // An old run is outside the default 7 days, and a line in both logs counts once.
    let kit_log = env.project.join(".review").join("checks.log");
    let old = r#"{"asked":"2020-01-01T00:00:00Z","waited_s":1,"ran_s":1,"exit":0,"cwd":"/x/old","command":"x"}"#;
    let shared = format!(
        r#"{{"asked":"{}","waited_s":60,"ran_s":600,"exit":0,"cwd":"/x/other","command":"x"}}"#,
        "2999-01-01T00:00:00Z"
    );
    let mut text = std::fs::read_to_string(&kit_log).unwrap();
    text += &format!("{old}\n{shared}\n");
    std::fs::write(&kit_log, text).unwrap();
    let tmp_log = tmp_checks_log(&env);
    std::fs::write(&tmp_log, format!("{shared}\n")).unwrap();
    let out = env.run(&["checks", "stats"]);
    let _ = std::fs::remove_file(&tmp_log);
    assert_eq!(out.code, 0, "{}", out.text);
    let row = |name: &str| {
        out.text
            .lines()
            .find(|l| l.starts_with(name))
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .unwrap_or_else(|| panic!("no {name} row: {}", out.text))
    };
    let qa = row("HumanScale-qa");
    assert_eq!((qa[1], qa[5]), ("2", "1"), "{}", out.text);
    assert_eq!(row("other"), ["other", "1", "1m", "10m", "10m", "0"]);
    assert_eq!(row("total")[1], "3", "{}", out.text);
    assert!(!out.text.contains("\nold "), "{}", out.text);
    let out = env.run(&["checks", "stats", "--days", "100000"]);
    assert!(out.text.contains("\nold "), "{}", out.text);
}

#[test]
fn checks_stats_and_help_do_not_wait_for_the_lock() {
    let env = Env::new();
    std::thread::scope(|scope| {
        let holder = scope.spawn(|| env.run(&["checks", "--", "sleep", "3"]));
        std::thread::sleep(Duration::from_millis(700));
        for args in [
            &["checks", "stats"][..],
            &["checks", "--help"],
            &["checks", "-h"],
        ] {
            let started = Instant::now();
            let out = env.run(args);
            assert_eq!(out.code, 0, "{}", out.text);
            assert!(!out.text.contains("checks lock"), "{}", out.text);
            assert!(
                started.elapsed() < Duration::from_millis(1500),
                "{args:?} waited for the lock"
            );
        }
        assert!(!holder.is_finished(), "the lock was not held");
        assert_eq!(holder.join().unwrap().code, 0);
    });
    let out = env.run(&["checks", "--help"]);
    assert!(out.text.contains("review checks stats"), "{}", out.text);
}

#[test]
fn a_new_reviewer_on_a_thread_with_earlier_rounds_is_told_to_read_them() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    env.start("delta", app);
    env.run(&["next", "--thread", "delta"]);
    env.respond("delta", "accept", "fine");
    let out = env.run_with(
        &["request", "delta"],
        Some("round two after the owner's decision"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    let runs: Vec<Vec<String>> = env
        .calls()
        .into_iter()
        .filter(|c| c[..2] == ["hc", "run"])
        .collect();
    assert_eq!(
        runs.len(),
        2,
        "the accepted thread's next round starts a new reviewer"
    );
    assert!(!runs[0].last().unwrap().contains("earlier round"));
    assert!(
        runs[1].last().unwrap().contains("1 earlier round(s)"),
        "{:?}",
        runs[1].last()
    );
}

#[test]
fn start_and_doctor_note_that_codex_will_ask_to_trust_a_new_project() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    let out = env.start("alpha", app);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(
        out.text.contains("note: Codex has not trusted"),
        "{}",
        out.text
    );
    let doctor = env.run(&["doctor"]);
    assert!(
        doctor.text.contains("warn  Codex has not trusted"),
        "{}",
        doctor.text
    );
    let headless = env.start("beta", &[("ROUNDS_LAUNCHER", "headless")]);
    assert!(
        !headless.text.contains("trust"),
        "codex exec does not ask: {}",
        headless.text
    );

    std::fs::create_dir_all(env.home.join(".codex")).unwrap();
    std::fs::write(
        env.home.join(".codex/config.toml"),
        format!(
            "model = \"x\"\n\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
            env.project.canonicalize().unwrap().display()
        ),
    )
    .unwrap();
    let out = env.start("gamma", app);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(!out.text.contains("trust"), "{}", out.text);
    assert!(!env.run(&["doctor"]).text.contains("trust"));
}

fn reviewer_prompts(env: &Env) -> Vec<String> {
    env.calls()
        .into_iter()
        .filter(|c| c[..2] == ["hc", "run"])
        .map(|c| c.last().unwrap().clone())
        .collect()
}

#[test]
fn the_stance_is_independent_unless_the_config_or_the_thread_asks_for_adversarial() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    let out = env.start("plain", app);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(!out.text.contains("adversarial"), "{}", out.text);

    let out = env.run_with(
        &["start", "skeptic", "--stance", "adversarial"],
        Some("please review"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(out.text.contains("(adversarial review)"), "{}", out.text);

    env.config(|c| c["stance"] = json!("adversarial"));
    env.start("configured", app);

    let prompts = reviewer_prompts(&env);
    assert_eq!(prompts.len(), 3);
    assert!(!prompts[0].contains("adversarial"), "{}", prompts[0]);
    assert!(
        prompts[1].contains("An adversarial review"),
        "{}",
        prompts[1]
    );
    assert!(
        prompts[2].contains("An adversarial review"),
        "{}",
        prompts[2]
    );
    assert!(
        env.run(&["doctor"]).text.contains("stance: adversarial"),
        "the doctor shows the configured stance"
    );

    let out = env.run_with(
        &["start", "odd", "--stance", "hostile"],
        Some("please review"),
        app,
        &env.project,
    );
    assert_ne!(out.code, 0);
    assert!(out.text.contains("unknown stance"), "{}", out.text);
}

#[test]
fn the_focus_is_general_unless_the_config_or_the_thread_asks_for_security() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    let out = env.start("plain", app);
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(!out.text.contains("security"), "{}", out.text);

    let out = env.run_with(
        &["start", "guarded", "--focus", "security"],
        Some("please review"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(out.text.contains("(security review)"), "{}", out.text);

    let out = env.run_with(
        &[
            "start",
            "both",
            "--focus",
            "security",
            "--stance",
            "adversarial",
        ],
        Some("please review"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    assert!(
        out.text.contains("(adversarial security review)"),
        "{}",
        out.text
    );

    env.config(|c| c["focus"] = json!("security"));
    env.start("configured", app);

    let prompts = reviewer_prompts(&env);
    assert_eq!(prompts.len(), 4);
    assert!(!prompts[0].contains("security"), "{}", prompts[0]);
    assert!(prompts[1].contains("A security review"), "{}", prompts[1]);
    assert!(prompts[2].contains("A security review"), "{}", prompts[2]);
    assert!(
        prompts[2].contains("An adversarial review"),
        "{}",
        prompts[2]
    );
    assert!(prompts[3].contains("A security review"), "{}", prompts[3]);

    let status = env.run(&["status"]).text;
    let line = |id: &str| {
        status
            .lines()
            .find(|l| l.starts_with(&format!("{id} ")))
            .unwrap_or_default()
            .to_string()
    };
    assert!(!line("plain").contains("security]"), "{status}");
    assert!(line("guarded").contains("[security]"), "{status}");
    assert!(line("both").contains("[adversarial security]"), "{status}");
    assert!(
        env.run(&["doctor"]).text.contains("focus: security"),
        "the doctor shows the configured focus"
    );

    let out = env.run_with(
        &["start", "odd", "--focus", "speed"],
        Some("please review"),
        app,
        &env.project,
    );
    assert_ne!(out.code, 0);
    assert!(out.text.contains("unknown focus"), "{}", out.text);
}

#[test]
fn a_thread_keeps_its_focus_for_every_reviewer() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    env.run_with(
        &["start", "guarded", "--focus", "security"],
        Some("please review"),
        app,
        &env.project,
    );
    env.run(&["next", "--thread", "guarded"]);
    env.respond("guarded", "accept", "fine");
    let out = env.run_with(
        &["request", "guarded"],
        Some("round two"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    let prompts = reviewer_prompts(&env);
    assert_eq!(
        prompts.len(),
        2,
        "the accepted thread starts a new reviewer"
    );
    assert!(prompts[1].contains("A security review"), "{}", prompts[1]);
}

#[test]
fn a_thread_keeps_its_stance_for_every_reviewer() {
    let env = Env::new();
    let app = &[("HC_TERMINAL_ID", "t99")];
    env.run_with(
        &["start", "skeptic", "--stance", "adversarial"],
        Some("please review"),
        app,
        &env.project,
    );
    env.run(&["next", "--thread", "skeptic"]);
    env.respond("skeptic", "accept", "fine");
    let out = env.run_with(
        &["request", "skeptic"],
        Some("round two"),
        app,
        &env.project,
    );
    assert_eq!(out.code, 0, "{}", out.text);
    let prompts = reviewer_prompts(&env);
    assert_eq!(
        prompts.len(),
        2,
        "the accepted thread starts a new reviewer"
    );
    assert!(
        prompts[1].contains("An adversarial review"),
        "{}",
        prompts[1]
    );
}
