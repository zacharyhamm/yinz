use super::*;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;

#[cfg(unix)]
#[test]
fn hook_report_has_one_final_outcome_even_if_the_deadline_wins() {
    let dir = tempfile::tempdir().unwrap();
    for observer_first in [true, false] {
        let file = dir.path().join(format!("observer-first-{observer_first}"));
        let log = ReportLog {
            dir: dir.path().to_owned(),
            file: file.clone(),
            ensure_secure_dir: |_| Ok(()),
        };
        let mut trace = ReportTrace::new(Instant::now(), Some(log));
        trace.enabled = true;
        if observer_first {
            // The observer reserves the outcome under the lock and logs outside it.
            assert!(trace.claim_finish());
            let observer = trace.clone();
            trace.finish(true);
            observer.record_outcome(false);
        } else {
            trace.finish(true);
            assert!(!trace.claim_finish());
        }
        trace.finish(false);
        let log = std::fs::read_to_string(file).unwrap();
        let totals: Vec<_> = log
            .lines()
            .filter(|line| line.contains(" stage=total "))
            .collect();
        assert_eq!(totals.len(), 1, "{log}");
        let expected = if observer_first { "error" } else { "ok" };
        assert!(
            totals[0].ends_with(&format!(" outcome={expected}")),
            "{log}"
        );
    }
}

#[test]
fn report_diagnostics_uses_the_supplied_session_identity() {
    let report = AgentReport {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        state: AgentReportState::Clear,
        event: None,
        trace: false,
        process_id: ProcessId::new(42),
        kind: "claude".into(),
    };
    for session in ["original", "renamed"] {
        assert_eq!(
            report_diagnostics(&report, &session.into(), None).session,
            session
        );
    }
}

#[test]
fn forwarding_uses_only_the_bound_routing_environment() {
    for (token, remote) in [
        (None, false),
        (Some(""), false),
        (Some("bound-token"), true),
    ] {
        let mut env = HashMap::from([("YINZ_PANE_REF".into(), "bound-pane".into())]);
        env.insert("LD_PRELOAD".into(), "/untrusted.so".into());
        if let Some(token) = token {
            env.insert("YINZ_REMOTE_PANE_TOKEN".into(), token.into());
        }
        let command = forwarding_command(Path::new("yinz"), "codex", &env);
        let args: Vec<_> = command.get_args().collect();
        let expected: &[&str] = if remote {
            &["--pty-broker", "report", "codex"]
        } else {
            &["action", "agent-report", "--hook-json", "--kind", "codex"]
        };
        assert_eq!(args, expected.iter().map(OsStr::new).collect::<Vec<_>>());
        let changes: HashMap<_, _> = command.get_envs().collect();
        assert!(!changes.contains_key(OsStr::new("LD_PRELOAD")));
        for key in ROUTE_ENV {
            assert_eq!(
                changes.get(OsStr::new(key)).copied(),
                Some(env.get(*key).map(OsStr::new))
            );
        }
    }
}
