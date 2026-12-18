//! Process Doctor: what `analyze` offers (made-up processes, so no machine state matters),
//! that protected processes are never offered, and that `quit` only ends the listed process.

use oc_engine::hogs::{Machine, Proc, Reason, State, Verdict, analyze};
use std::collections::HashMap;

const GIB: u64 = 1 << 30;
const NOW: u64 = 1_000_000;
const ME: i32 = 100;

fn proc(pid: i32, name: &str) -> Proc {
    Proc {
        pid,
        ppid: 1,
        name: name.into(),
        command: name.into(),
        app: None,
        mine: true,
        state: State::Sleeping,
        started: NOW - 60,
        rss: 50 << 20,
        cpu_ns: 0,
    }
}

fn machine() -> Machine {
    Machine {
        total_ram: 16 * GIB,
        ..Default::default()
    }
}

fn run(procs: &[Proc], cpu: &[(i32, f64)]) -> oc_engine::hogs::Report {
    let cpu: HashMap<i32, f64> = cpu.iter().copied().collect();
    analyze(procs, &cpu, NOW, &machine(), ME)
}

fn reasons(procs: &[Proc], cpu: &[(i32, f64)], pid: i32) -> Vec<Reason> {
    run(procs, cpu)
        .findings
        .into_iter()
        .find(|f| f.pid == pid)
        .map(|f| f.reasons)
        .unwrap_or_default()
}

#[test]
fn ordinary_processes_are_not_offered() {
    let procs = [proc(ME, "oce"), proc(200, "Notes"), proc(201, "Mail")];
    assert!(run(&procs, &[(200, 3.0)]).findings.is_empty());
}

#[test]
fn a_long_busy_loop_is_worth_quitting() {
    let mut p = proc(200, "worker");
    p.started = NOW - 3600;
    p.cpu_ns = 3500 * 1_000_000_000; // ~97 % of one core for the hour
    let report = run(&[p], &[(200, 99.0)]);
    let f = &report.findings[0];
    assert_eq!(f.verdict, Verdict::Quit);
    assert_eq!(f.reasons, [Reason::Spinning]);
}

#[test]
fn a_busy_spell_alone_is_not_a_loop() {
    // busy now, but only for the last minute of an hour-old process (a build, a render)
    let mut p = proc(200, "worker");
    p.started = NOW - 3600;
    p.cpu_ns = 60 * 1_000_000_000;
    assert!(run(&[p], &[(200, 99.0)]).findings.is_empty());
    // busy all its life but young: give it time
    let mut p = proc(201, "worker");
    p.started = NOW - 120;
    p.cpu_ns = 118 * 1_000_000_000;
    assert!(run(&[p], &[(201, 99.0)]).findings.is_empty());
}

#[test]
fn heavy_memory_is_left_to_the_user() {
    let mut p = proc(200, "Chrome Helper");
    p.rss = 3 * GIB;
    let report = run(&[p], &[]);
    assert_eq!(report.findings[0].verdict, Verdict::Review);
    assert_eq!(report.findings[0].reasons, [Reason::HeavyMemory]);
    assert_eq!(report.reclaimable, 3 * GIB);
}

#[test]
fn the_heavy_mark_drops_under_memory_pressure() {
    let mut p = proc(200, "Slack");
    p.rss = GIB / 2 + (100 << 20);
    let cpu = HashMap::new();
    let calm = analyze(&[p.clone()], &cpu, NOW, &machine(), ME);
    assert!(calm.findings.is_empty());
    let tight = Machine {
        under_pressure: true,
        ..machine()
    };
    assert_eq!(analyze(&[p], &cpu, NOW, &tight, ME).findings.len(), 1);
}

#[test]
fn a_dev_tool_left_behind_is_quit_but_a_daemon_by_design_is_only_reviewed() {
    let mut next = proc(200, "node");
    next.command = "node next dev --turbopack".into();
    next.started = NOW - 2 * 3600;
    let mut gradle = proc(201, "java");
    gradle.command = "java -Xmx4g org.gradle.launcher.daemon.bootstrap.GradleDaemon 8.9".into();
    gradle.started = NOW - 2 * 3600;
    let procs = [next, gradle.clone()];

    assert_eq!(reasons(&procs, &[], 200), [Reason::LeftBehind]);
    assert_eq!(run(&procs, &[]).findings.len(), 1);

    // the same daemon after a day idle is worth a look
    gradle.started = NOW - 30 * 3600;
    gradle.rss = 800 << 20;
    assert_eq!(reasons(&[gradle.clone()], &[], 201), [Reason::IdleDevTool]);

    // a tiny one is not worth the user's attention
    gradle.rss = 5 << 20;
    assert!(reasons(&[gradle], &[], 201).is_empty());
}

#[test]
fn a_dev_tool_with_a_living_parent_is_not_left_behind() {
    let mut parent = proc(300, "zsh");
    parent.ppid = 1;
    let mut next = proc(200, "node");
    next.command = "node next dev".into();
    next.ppid = 300;
    next.started = NOW - 2 * 3600;
    assert!(reasons(&[parent, next], &[], 200).is_empty());
}

#[test]
fn zombies_and_stopped_processes_are_reported() {
    let mut z = proc(200, "defunct");
    z.state = State::Zombie;
    let mut s = proc(201, "paused");
    s.state = State::Stopped;
    let report = run(&[z, s], &[]);
    let z = report.findings.iter().find(|f| f.pid == 200).unwrap();
    assert_eq!(z.reasons, [Reason::Zombie]);
    assert!(!z.can_quit);
    assert_eq!(
        report
            .findings
            .iter()
            .find(|f| f.pid == 201)
            .unwrap()
            .reasons,
        [Reason::Stopped]
    );
}

#[test]
fn never_offers_other_users_protected_or_parent_processes() {
    let heavy = |pid, name: &str| {
        let mut p = proc(pid, name);
        p.rss = 5 * GIB;
        p
    };
    let mut theirs = heavy(200, "postgres");
    theirs.mine = false;
    let mut terminal = heavy(300, "Terminal");
    terminal.ppid = 1;
    let mut shell = heavy(400, "zsh");
    shell.ppid = 300;
    let mut me = heavy(ME, "oce");
    me.ppid = 400;
    let procs = [
        theirs,
        terminal,
        shell,
        me,
        heavy(500, "Finder"),
        heavy(501, "WindowServer"),
        heavy(502, "explorer.exe"),
        heavy(1, "init"),
        heavy(600, "Photos"),
    ];
    let pids: Vec<i32> = run(&procs, &[]).findings.iter().map(|f| f.pid).collect();
    assert_eq!(pids, [600]);
}

#[test]
fn groups_sum_an_apps_processes() {
    let mut procs = Vec::new();
    for i in 0..5 {
        let mut p = proc(200 + i, "Google Chrome Helper");
        p.app = Some("Google Chrome".into());
        p.rss = 300 << 20;
        procs.push(p);
    }
    procs.push(proc(300, "Notes"));
    let report = run(&procs, &[]);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].app, "Google Chrome");
    assert_eq!(report.groups[0].count, 5);
    assert_eq!(report.groups[0].memory_bytes, 5 * (300 << 20));
}

#[test]
fn quit_users_first_then_biggest() {
    let mut big = proc(200, "big");
    big.rss = 4 * GIB;
    let mut spin = proc(201, "spin");
    spin.started = NOW - 3600;
    spin.cpu_ns = 3500 * 1_000_000_000;
    let report = run(&[big, spin], &[(201, 100.0)]);
    let order: Vec<i32> = report.findings.iter().map(|f| f.pid).collect();
    assert_eq!(order, [201, 200]);
}

/// Pure scoped-dashboard cases: never send a signal or inspect host processes.
mod dashboard {
    use super::*;
    use oc_engine::hogs::{Report, Scope, analyze_scoped};
    use serde_json::json;

    fn scoped(procs: &[Proc], cpu: &[(i32, f64)], app: &str, pid: Option<i32>) -> Report {
        analyze_scoped(
            procs,
            &cpu.iter().copied().collect(),
            NOW,
            &machine(),
            ME,
            Some(Scope { app, pid }),
        )
    }

    #[test]
    fn group_includes_ordinary_helpers_without_recommending_quit_or_exposing_private_args() {
        let mut a = proc(200, "Editor Helper");
        a.app = Some("Editor".into());
        a.command = "private-file-or-token".into();
        let mut b = proc(201, "Editor GPU");
        b.app = a.app.clone();
        let other = proc(202, "Editor Beta");
        let procs = [a, b, other];
        let r = scoped(
            &procs,
            &[(200, 81.5), (201, 50.0), (202, 99.0)],
            "Editor",
            None,
        );
        let totals = r.scope.as_ref().unwrap();
        assert_eq!(totals.count, 2);
        assert_eq!(totals.cpu, Some(131.5)); // percent of one core, must not clamp
        assert_eq!(totals.memory_bytes, 2 * (50 << 20));
        assert_eq!(r.reclaimable, 0);
        assert_eq!(r.findings.len(), 2);
        assert!(r.findings.iter().all(|f| f.reasons.is_empty()
            && f.verdict == Verdict::Review
            && f.started == NOW - 60));
        assert!(
            !serde_json::to_string(&r)
                .unwrap()
                .contains("private-file-or-token")
        );
        assert!(r.groups.is_empty());
        let old = run(&procs, &[]);
        assert!(old.findings.is_empty());
        assert!(serde_json::to_value(old).unwrap().get("scope").is_none());
    }

    #[test]
    fn missing_second_sample_is_unknown_not_zero_or_an_imaginary_gain() {
        let procs = [proc(200, "helper"), proc(201, "helper")];
        let r = serde_json::to_value(scoped(&procs, &[(200, 3.0)], "helper", None)).unwrap();
        assert!(r["scope"]["cpu"].is_null());
        assert_eq!(r["scope"]["count"], 2);
        assert!(r["scope"]["memory_bytes"].as_u64().unwrap() > 0);
    }

    #[test]
    fn pid_requires_the_current_process_name_and_never_falls_back_to_app_or_another_pid() {
        let mut p = proc(200, "Editor Helper");
        p.app = Some("Editor".into());
        let sibling = Proc {
            pid: 201,
            ..p.clone()
        };
        let unrelated = proc(202, "Other");
        let procs = [p, sibling, unrelated];
        let eligible = scoped(&procs, &[], "Editor Helper", Some(200));
        assert_eq!(eligible.findings.len(), 1);
        assert_eq!(eligible.findings[0].pid, 200);
        for (label, pid) in [
            ("Editor", 200),
            ("Editor Helper", 202),
            ("Editor Helper", 999),
            ("editor helper", 200),
        ] {
            let report = serde_json::to_value(scoped(&procs, &[], label, Some(pid))).unwrap();
            assert_eq!(
                report["scope"],
                json!({"count":0,"cpu":0.0,"memory_bytes":0})
            );
            assert_eq!(report["findings"], json!([]));
        }
    }

    #[test]
    fn scope_cannot_expose_foreign_ancestor_protected_zombie_or_unknown_identity() {
        let p = |pid| Proc {
            app: Some("Editor".into()),
            ..proc(pid, "worker")
        };
        let procs = [
            p(1),
            Proc { ppid: 210, ..p(ME) },
            p(210),
            Proc {
                mine: false,
                ..p(201)
            },
            Proc {
                state: State::Zombie,
                ..p(202)
            },
            Proc {
                started: 0,
                ..p(203)
            },
            Proc {
                name: "WindowServer".into(),
                ..p(204)
            },
            Proc {
                app: Some("Finder".into()),
                ..p(205)
            },
            p(299),
        ];
        let r = scoped(&procs, &[], "Editor", None);
        assert_eq!(r.findings.iter().map(|f| f.pid).collect::<Vec<_>>(), [299]);
        assert_eq!(r.scope.unwrap().count, 1);
        assert!(scoped(&procs, &[], "worker", Some(205)).findings.is_empty());
    }

    #[test]
    fn filters_before_sorting_and_totals_all_matching_rows_before_the_display_limit() {
        let mut procs = Vec::new();
        for i in 0..100 {
            procs.push(Proc {
                rss: 5 * GIB,
                ..proc(300 + i, "Other")
            });
        }
        for i in 0..55 {
            procs.push(Proc {
                rss: 10,
                app: Some("Editor".into()),
                ..proc(500 + i, "helper")
            });
        }
        let r = scoped(
            &procs,
            &(500..555).map(|p| (p, 1.5)).collect::<Vec<_>>(),
            "Editor",
            None,
        );
        let t = r.scope.unwrap();
        assert_eq!(r.findings.len(), 40);
        assert!(r.findings.iter().all(|f| f.app == "Editor"));
        assert_eq!((t.count, t.cpu, t.memory_bytes), (55, Some(82.5), 550));
    }
}

#[cfg(unix)]
mod real {
    use oc_engine::hogs::{self, Outcome};
    use std::process::{Command, Stdio};

    #[test]
    fn quit_ends_only_the_listed_process() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let started = hogs::start_of(pid).expect("child is running");

        // a different start time means a reused pid: refused, and the process lives on
        assert!(hogs::quit(pid, started + 5, false).is_err());
        assert!(child.try_wait().unwrap().is_none());

        assert_eq!(hogs::quit(pid, started, false).unwrap(), Outcome::Exited);
        assert!(child.wait().is_ok());
    }

    #[test]
    fn quit_refuses_this_process_its_parents_and_init() {
        let me = std::process::id() as i32;
        let started = hogs::start_of(me).unwrap();
        assert!(hogs::quit(me, started, true).is_err());
        assert!(hogs::quit(1, 0, true).is_err());
    }
}
