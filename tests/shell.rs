//! M7 standalone backend coverage; exports intentionally remain unchanged.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use gitcode::perm::{Engine, Mode, Rule};
use gitcode::tools::shell;
use shell::{Session, OUTPUT_LIMIT};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
static NEXT: AtomicU64 = AtomicU64::new(1);
const LIMIT: Duration = Duration::from_secs(5);

struct Fixture {
    root: PathBuf,
    engine: Engine,
    session: Session,
}
impl Fixture {
    fn new(mode: Mode) -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "m7-shell-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let engine = Engine::new(&root, mode).unwrap();
        let session = Session::new(&engine, &root.join("home")).unwrap();
        Self {
            root,
            engine,
            session,
        }
    }
    async fn run(&self, command: &str) -> shell::Output {
        self.session
            .execute(&self.engine, command, LIMIT)
            .await
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn splitter_is_conservative_and_quote_aware() {
    assert_eq!(
        shell::split_commands("printf 'a; b|c && d' && pwd || false; printf \"x|y\" | wc -c")
            .unwrap(),
        [
            "printf 'a; b|c && d'",
            "pwd",
            "false",
            "printf \"x|y\"",
            "wc -c"
        ]
    );
    assert_eq!(
        shell::split_commands("printf a\\;b;").unwrap(),
        ["printf a\\;b"]
    );
    assert_eq!(
        shell::split_commands(
            "ls -la /root 2>/dev/null | head -50; echo \"---\"; find / -maxdepth 4 -iname \"*dotdotagent*\" -not -path \"*/proc/*\" 2>/dev/null | head -50"
        )
        .unwrap(),
        [
            "ls -la /root 2>/dev/null",
            "head -50",
            "echo \"---\"",
            "find / -maxdepth 4 -iname \"*dotdotagent*\" -not -path \"*/proc/*\" 2>/dev/null",
            "head -50"
        ]
    );
    assert_eq!(
        shell::split_commands("ls /root 2>/dev/null | head -5; find / -maxdepth 2 2>&1 | head")
            .unwrap(),
        [
            "ls /root 2>/dev/null",
            "head -5",
            "find / -maxdepth 2 2>&1",
            "head"
        ]
    );
    for command in [
        "",
        " ",
        "pwd &&",
        "pwd |",
        "; pwd",
        "pwd;;pwd",
        "pwd & pwd",
        "pwd |& cat",
        "(pwd)",
        "echo $(pwd)",
        "echo `pwd`",
        "echo \"$HOME\"",
        "A=x pwd",
        "echo hi > file",
        "echo hi 2>/dev/null/file",
        "echo hi 2>&1 > file",
        "cat <<EOF",
        "cat <<<x",
        "echo *",
        "echo # comment",
        "if true; then pwd; fi",
        "'eval' x",
        "eval pwd",
        "source x",
        "set -e",
        "trap x EXIT",
        "exec pwd",
        "echo 'unfinished",
        "echo x\\",
        "pwd\npwd",
        "echo a\0b",
    ] {
        assert!(
            shell::split_commands(command).is_err(),
            "unexpectedly accepted: {command:?}"
        );
    }
}

#[tokio::test]
async fn permissions_fail_closed_before_any_side_effect() {
    let mut f = Fixture::new(Mode::Default);
    assert!(f
        .session
        .execute(&f.engine, "touch forbidden", LIMIT)
        .await
        .unwrap_err()
        .contains("approval"));
    f.engine.allow.push(Rule::parse("Bash(touch *)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "touch forbidden; pwd", LIMIT)
        .await
        .is_err());
    assert!(!f.root.join("forbidden").exists());
    f.engine.allow.push(Rule::parse("Bash(pwd)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "touch allowed; pwd", LIMIT)
        .await
        .is_ok());
    f.engine.ask.push(Rule::parse("Bash(touch *)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "touch asked", LIMIT)
        .await
        .unwrap_err()
        .contains("approval"));
    f.engine.set_mode(Mode::Plan);
    assert!(f.session.execute(&f.engine, "pwd", LIMIT).await.is_err());
    f.engine.set_mode(Mode::Bypass);
    f.engine.deny.push(Rule::parse("Bash(touch *)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "pwd && touch denied", LIMIT)
        .await
        .is_ok());
    assert!(f
        .session
        .execute(&f.engine, "touch complex > out", LIMIT)
        .await
        .is_ok());
    f.engine.deny.clear();
    f.engine.deny.push(Rule::parse("Bash(pwd; pwd)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "pwd; pwd", LIMIT)
        .await
        .is_ok());
    assert!(!f.root.join("asked").exists());
    assert!(f.root.join("denied").exists());
    f.session.close().await;
}

#[tokio::test]
async fn ordinary_bash_syntax_works_and_complex_rules_fail_closed() {
    let mut f = Fixture::new(Mode::Bypass);
    let result = f.run("name=world\nprintf '%s\\n' \"hello $(printf '%s' \"$name\")\" > result\ncat <<'EOF' >> result\nquoted 'text' and \"text\"\nEOF\ncat result").await;
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.output, "hello world\nquoted 'text' and \"text\"\n");
    let result = f.run("for f in result; do cat \"$f\"; done").await;
    assert_eq!(result.exit_code, Some(0));
    assert!(result.output.contains("hello world"));
    f.engine.set_mode(Mode::Default);
    f.engine
        .deny
        .push(Rule::parse("Bash(touch blocked)").unwrap());
    assert!(f
        .session
        .execute(&f.engine, "echo $(touch blocked)", LIMIT)
        .await
        .is_err());
    assert!(!f.root.join("blocked").exists());
    f.engine.deny.clear();
    f.engine.set_mode(Mode::Default);
    assert!(f
        .session
        .execute(&f.engine, "echo $(printf test)", LIMIT)
        .await
        .unwrap_err()
        .contains("approval"));
    f.session.close().await;
}

#[tokio::test]
async fn subprocess_output_cannot_forge_completion_and_path_is_inherited() {
    let f = Fixture::new(Mode::Bypass);
    let result = f
        .run("printf '\\036M71:0\\037'; sleep 0.1; printf finished; false")
        .await;
    assert_eq!(result.exit_code, Some(1));
    assert!(result.output.contains("finished"));
    assert!(result.output.contains("M71:0"));
    let result = f.run("printf '%s' \"$PATH\"").await;
    assert_eq!(result.output, std::env::var("PATH").unwrap_or_default());
    f.session.close().await;
}

#[tokio::test]
async fn persistent_cwd_env_status_and_noninteractive_stdin() {
    let f = Fixture::new(Mode::Bypass);
    assert_eq!(
        f.run("cd sub; export M7_VALUE='persisted value'")
            .await
            .exit_code,
        Some(0)
    );
    assert_eq!(
        f.run("pwd").await.output.trim(),
        f.root.join("sub").to_str().unwrap()
    );
    let env = f.run("printenv").await.output;
    assert!(env.contains("M7_VALUE=persisted value\n"));
    assert!(env.contains(&format!("HOME={}\n", f.root.join("home").display())));
    assert!(env.contains("GIT_TERMINAL_PROMPT=0\n"));
    assert!(!env.contains("BASH_ENV="));
    f.run("unset M7_VALUE").await;
    assert_eq!(f.run("printenv M7_VALUE").await.exit_code, Some(1));
    assert_eq!(f.run("false").await.exit_code, Some(1));
    assert_eq!(
        f.run("printf 'without newline'").await.output,
        "without newline"
    );
    assert_eq!(f.run("cat").await.output, "");
    assert_eq!(f.run("printf abc | wc -c").await.output.trim(), "3");
    // Script emits stdout, stderr, stdout, and a failing status without relying on parser redirection.
    std::fs::write(
        f.root.join("merged.sh"),
        "printf first; printf second >&2; printf third; exit 7\n",
    )
    .unwrap();
    let merged = f.run("bash ../merged.sh").await;
    assert_eq!(merged.output, "firstsecondthird");
    assert_eq!(merged.exit_code, Some(7));
    f.session.close().await;
}

#[tokio::test]
async fn bounded_output_drains_and_session_survives() {
    let f = Fixture::new(Mode::Bypass);
    let output = f.run("head -c 200000 /dev/zero").await;
    assert_eq!(output.output.len(), OUTPUT_LIMIT);
    assert!(output.truncated);
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(f.run("printf next").await.output, "next");
    f.session.close().await;
}

#[tokio::test]
async fn timeout_resets_session_and_validates_bounds() {
    let f = Fixture::new(Mode::Bypass);
    assert!(f
        .session
        .execute(&f.engine, "touch invalid", Duration::ZERO)
        .await
        .is_err());
    assert_eq!(
        f.session
            .execute(&f.engine, "printf long", Duration::from_secs(601))
            .await
            .unwrap()
            .output,
        "long"
    );
    assert_eq!(
        f.session
            .execute(&f.engine, "printf no-deadline", Duration::MAX)
            .await
            .unwrap()
            .output,
        "no-deadline"
    );
    assert!(!f.root.join("invalid").exists());
    f.run("cd sub; export M7_RESET=yes").await;
    let output = f
        .session
        .execute(&f.engine, "sleep 30", Duration::from_millis(80))
        .await
        .unwrap();
    assert!(output.timed_out);
    assert_eq!(output.exit_code, None);
    assert_eq!(f.run("pwd").await.output.trim(), f.root.to_str().unwrap());
    assert_eq!(f.run("printenv M7_RESET").await.exit_code, Some(1));
    f.session.close().await;
}

#[tokio::test]
async fn background_incremental_poll_wait_and_kill() {
    let f = Fixture::new(Mode::Bypass);
    let mut job = f
        .session
        .background(
            &f.engine,
            "printf 'incremental-output-before-sleep'; sleep 0.25; printf done",
            LIMIT,
        )
        .await
        .unwrap();
    let mut incremental = String::new();
    tokio::time::timeout(LIMIT, async {
        while incremental.is_empty() {
            incremental.push_str(&job.poll().unwrap());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!job.is_finished());
    assert!(job.poll().unwrap().is_empty());
    let output = job.wait().await.unwrap();
    assert_eq!(output.output, "incremental-output-before-sleepdone");
    let mut job = f
        .session
        .background(
            &f.engine,
            "printf 'kill-ready-marker-long-enough'; sleep 30; touch survived",
            LIMIT,
        )
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, async {
        while job.poll().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    job.kill().await.unwrap();
    assert_eq!(f.run("printf alive").await.output, "alive");
    assert!(!f.root.join("survived").exists());
    f.session.close().await;
}

#[tokio::test]
async fn cancellation_kills_descendants_and_resets_session() {
    let f = Fixture::new(Mode::Bypass);
    std::fs::write(f.root.join("descendant.sh"), "sleep 0.6; touch escaped\n").unwrap();
    let mut job = f
        .session
        .background(
            &f.engine,
            "printf 'descendant-start-marker-long'; bash descendant.sh",
            LIMIT,
        )
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, async {
        while job.poll().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Let Bash start its child before cancellation.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(job);
    assert_eq!(f.run("printf reset").await.output, "reset");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!f.root.join("escaped").exists());
    f.session.close().await;
}

#[tokio::test]
async fn foreground_future_drop_and_independent_sessions() {
    let f = Fixture::new(Mode::Bypass);
    let other = Session::new(&f.engine, &f.root.join("home")).unwrap();
    f.run("cd sub").await;
    assert_eq!(
        other
            .execute(&f.engine, "pwd", LIMIT)
            .await
            .unwrap()
            .output
            .trim(),
        f.root.to_str().unwrap()
    );
    assert!(tokio::time::timeout(
        Duration::from_millis(80),
        f.session.execute(&f.engine, "sleep 30", LIMIT)
    )
    .await
    .is_err());
    assert_eq!(f.run("pwd").await.output.trim(), f.root.to_str().unwrap());
    let different = Engine::new(&f.root.join("sub"), Mode::Bypass).unwrap();
    assert!(other.execute(&different, "pwd", LIMIT).await.is_err());
    f.session.close().await;
    other.close().await;
}

#[tokio::test]
async fn explicit_background_has_bounded_status_wait_and_retains_failure_output() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let control = tools.foreground_shell_control();
    let notify = tools.completion_notify();
    let started = tools
        .execute(
            "Bash",
            &serde_json::json!({
                "command": "printf 'early-output-before-wait\\n'; sleep 0.5; printf late-output; sh -c 'exit 7'",
                "run_in_background": true
            }),
        )
        .await
        .unwrap();
    assert!(
        started.starts_with("Background task printf-1 started (running)."),
        "{started}"
    );
    assert!(!control.is_running());
    assert_eq!(control.running_background_count(), 1);
    let running = tools
        .execute(
            "Bash",
            &serde_json::json!({"job_id":"printf-1","wait_ms":10}),
        )
        .await
        .unwrap();
    assert!(
        running.starts_with("Background task printf-1: running."),
        "{running}"
    );
    let result = tools
        .execute(
            "Bash",
            &serde_json::json!({"job_id":"printf-1","wait_ms":3000}),
        )
        .await
        .unwrap_err();
    assert!(
        result.starts_with("Background task printf-1: failed (exit 7)."),
        "{result}"
    );
    assert!(
        result.contains("early-output-before-wait\nlate-output"),
        "{result}"
    );
    assert_eq!(control.running_background_count(), 0);
    tokio::time::timeout(LIMIT, notify.notified())
        .await
        .unwrap();
    let completion = tools.take_completed();
    assert_eq!(completion.len(), 1);
    assert_eq!(completion[0].exit_code, Some(7));
    assert!(completion[0].is_error);
    assert!(tools.take_completed().is_empty());
    assert_eq!(
        tools
            .execute("Bash", &serde_json::json!({"job_id":"printf-1"}))
            .await
            .unwrap_err(),
        result,
    );
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_command_stays_attached_past_the_old_default_yield() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let output = tokio::time::timeout(
        Duration::from_secs(17),
        tools.execute(
            "Bash",
            &serde_json::json!({"command":"sleep 10.1; printf default-finished"}),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(output, "default-finished");
    assert!(tools.take_completed().is_empty());
    assert!(tools.background_handles().lock().unwrap().is_empty());
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_yield_hint_no_longer_detaches_and_shell_calls_remain_independent() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let result = tools
        .execute(
            "Bash",
            &serde_json::json!({
                "command": "export GITCODE_YIELD_TEST=works; printf early; sleep 0.5; printf late",
                "yield_time_ms": 250
            }),
        )
        .await
        .unwrap();
    assert_eq!(result, "earlylate");
    let missing = tools
        .execute(
            "Bash",
            &serde_json::json!({"command":"printenv GITCODE_YIELD_TEST"}),
        )
        .await
        .unwrap_err();
    assert!(missing.contains("[exit code: 1]"), "{missing}");
    assert!(tools.take_completed().is_empty());
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn foreground_background_handoff_does_not_restart_the_process() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let control = tools.foreground_shell_control();
    let input = serde_json::json!({
        "command": "printf 'once\\n' >> launch-counter; printf initial; sleep 0.8; printf final",
        "timeout_seconds": 4
    });
    let (result, ()) = tokio::join!(tools.execute("Bash", &input), async {
        tokio::time::timeout(LIMIT, async {
            while !control.is_running() || !f.root.join("launch-counter").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(control.send_to_background());
        assert!(!control.send_to_background());
    });
    let started = result.unwrap();
    assert!(
        started.starts_with("Background task printf-1 moved to background (running)."),
        "{started}"
    );
    assert!(!control.is_running());
    let finished = tools
        .execute(
            "Bash",
            &serde_json::json!({"job_id":"printf-1","wait_ms":3000}),
        )
        .await
        .unwrap();
    assert!(
        finished.starts_with("Background task printf-1: succeeded (exit 0)."),
        "{finished}"
    );
    assert!(finished.ends_with("initialfinal"), "{finished}");
    assert_eq!(
        std::fs::read_to_string(f.root.join("launch-counter")).unwrap(),
        "once\n"
    );
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_retains_its_status_and_stops_the_process() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let control = tools.foreground_shell_control();
    tools
        .execute(
            "Bash",
            &serde_json::json!({
                "command": "printf 'cancelled-output-before-long-sleep'; sleep 0.8; touch leaked",
                "run_in_background": true
            }),
        )
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, async {
        loop {
            let status = tools
                .execute("Bash", &serde_json::json!({"job_id":"printf-1"}))
                .await
                .unwrap();
            if status.contains("cancelled-output") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let cancelled = tools
        .execute("KillShell", &serde_json::json!({"job_id":"printf-1"}))
        .await
        .unwrap();
    assert_eq!(cancelled, "Background task printf-1: cancelled.");
    let status = tools
        .execute("Bash", &serde_json::json!({"job_id":"printf-1"}))
        .await
        .unwrap_err();
    assert!(status.starts_with(&cancelled), "{status}");
    assert!(
        status.contains("cancelled-output-before-long-sleep"),
        "{status}"
    );
    assert_eq!(control.running_background_count(), 0);
    tokio::time::sleep(Duration::from_millis(850)).await;
    assert!(!f.root.join("leaked").exists());
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn promoted_command_keeps_its_original_deadline() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let control = tools.foreground_shell_control();
    let input = serde_json::json!({"command":"sleep 4; touch after-deadline","timeout_seconds":1});
    let (result, ()) = tokio::join!(tools.execute("Bash", &input), async {
        tokio::time::timeout(LIMIT, async {
            while !control.is_running() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(control.send_to_background());
    });
    let started = result.unwrap();
    assert!(
        started.starts_with("Background task sleep-1 moved to background (running)."),
        "{started}"
    );
    let status = tools
        .execute(
            "Bash",
            &serde_json::json!({"job_id":"sleep-1","wait_ms":3000}),
        )
        .await
        .unwrap_err();
    assert_eq!(status, "Background task sleep-1: timed out.");
    assert!(!f.root.join("after-deadline").exists());
    tools.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejected_background_does_not_run_or_offer_promotion() {
    let f = Fixture::new(Mode::Plan);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let control = tools.foreground_shell_control();
    let refused = tools
        .execute(
            "Bash",
            &serde_json::json!({
                "command": "touch never-created",
                "run_in_background": true
            }),
        )
        .await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(!f.root.join("never-created").exists());
    assert!(!control.is_running());
    assert!(!control.send_to_background());
    assert_eq!(control.running_background_count(), 0);
}

#[tokio::test]
async fn foreground_shell_retains_failure_status_after_truncation() {
    let f = Fixture::new(Mode::Bypass);
    let mut tools = gitcode::tools::Tools::new(f.engine.clone());
    let failure = tools
        .execute(
            "Bash",
            &serde_json::json!({"command":"printf '%0102000d' 0; sh -c 'exit 7'"}),
        )
        .await
        .unwrap_err();
    assert!(failure.contains("[output truncated]"));
    assert!(failure.ends_with("[exit code: 7]"));
    assert!(failure.len() <= gitcode::tools::shell::OUTPUT_LIMIT);

    let timeout = tools
        .execute(
            "Bash",
            &serde_json::json!({
                "command":"printf '%0102000d' 0; sleep 5",
                "timeout_seconds": 1,
            }),
        )
        .await
        .unwrap_err();
    assert!(timeout.contains("[output truncated]"));
    assert!(timeout.ends_with("[command timed out]"));
    assert!(timeout.len() <= gitcode::tools::shell::OUTPUT_LIMIT);
}
