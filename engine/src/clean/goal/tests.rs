use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

#[path = "../../../tests/common/mod.rs"]
mod common;

fn home() -> (common::TempDir, Context) {
    let t = common::TempDir::new();
    let ctx = Context {
        home: t.path().into(),
        data_dir: t.path().join("engine-data"),
        vars: Default::default(),
    };
    (t, ctx)
}

fn plan(ctx: &Context, target: u64, running: &Running) -> PlanSummary {
    scan(
        ctx,
        &RuleSet::builtin(),
        running,
        target,
        &AtomicBool::new(false),
    )
    .unwrap()
}

fn paths(p: &PlanSummary) -> Vec<PathBuf> {
    p.groups
        .iter()
        .flat_map(|g| &g.rules)
        .flat_map(|r| r.paths.iter().flatten())
        .map(|(p, _)| p.clone())
        .collect()
}

#[test]
fn only_enough_verified_caches_are_in_plan_and_nothing_is_touched() {
    let (_t, c) = home();
    let npm = c.home.join(".npm/_cacache");
    let go = c.home.join("Library/Caches/go-build");
    common::write(&npm.join("small"), 16 * 1024);
    common::write(&go.join("a/large"), 128 * 1024);
    common::write(&c.home.join("Documents/keep"), 256 * 1024);
    common::write(
        &c.home
            .join("Library/Developer/Xcode/DerivedData/SourcePackages/checkout"),
        64 * 1024,
    );
    common::write(
        &c.home
            .join("Library/Developer/CoreSimulator/Devices/old/data/personal"),
        64 * 1024,
    );
    let one = plan(&c, 32 * 1024, &Running::default());
    assert_eq!(paths(&one), vec![go.clone()]);
    assert!(one.bytes >= 32 * 1024 && !one.cached && !one.cancelled);
    assert!(one.groups.iter().flat_map(|g| &g.rules).all(|r| !r.default));
    let all = plan(&c, 1_000_000_000, &Running::default());
    let p: HashSet<_> = paths(&all).into_iter().collect();
    assert_eq!(p, HashSet::from([go.clone(), npm]));
    assert!(all.bytes < 1_000_000_000 && all.bytes > one.bytes);
    assert!(go.join("a/large").is_file() && c.home.join("Documents/keep").is_file());
    assert!(!c.data_dir.exists()); // No ledger or junk-size cache was written.
}

#[test]
fn skips_partial_excluded_symlinked_and_running_roots() {
    let (_t, c) = home();
    let pip = c.home.join("Library/Caches/pip");
    let go = c.home.join("Library/Caches/go-build");
    let xc = c
        .home
        .join("Library/Developer/Xcode/DerivedData/ModuleCache.noindex");
    for path in [&pip, &go, &xc] {
        common::write(&path.join("would-count"), 32 * 1024);
    }
    let private = c.home.join("Documents/secret");
    common::write(&private, 64 * 1024);
    symlink(&private, go.join("not-a-cache")).unwrap();
    std::fs::create_dir_all(&c.data_dir).unwrap();
    std::fs::write(
        c.data_dir.join("exclusions.json"),
        serde_json::to_vec(&[pip.join("would-count")]).unwrap(),
    )
    .unwrap();
    let out = plan(&c, 1_000_000, &Running::of(&["com.apple.dt.Xcode"]));
    assert_eq!(out.items, 0);
    assert!(out.groups.is_empty());
    assert_eq!(paths(&plan(&c, 1_000_000, &Running::default())), vec![xc]);
    assert!(private.is_file());
}

#[test]
fn shared_hardlinks_dont_count_and_repeated_directory_identity_fails_closed() {
    let (_t, c) = home();
    let go = c.home.join("Library/Caches/go-build");
    let npm = c.home.join(".npm/_cacache");
    common::write(&go.join("same"), 128 * 1024);
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::hard_link(go.join("same"), npm.join("same")).unwrap();
    assert_eq!(plan(&c, 1, &Running::default()).items, 0);
    common::write(&go.join("own"), 32 * 1024);
    let id = guard::identity(&go).unwrap();
    assert!(
        verified_bytes(
            &go,
            id,
            &ScanExclusions::default(),
            &HashSet::from([(id.dev, id.ino)]),
            &AtomicBool::new(false)
        )
        .is_none()
    );
    let foreign = Identity {
        dev: id.dev.wrapping_add(1),
        ..id
    };
    assert!(
        verified_bytes(
            &go,
            foreign,
            &ScanExclusions::default(),
            &HashSet::new(),
            &AtomicBool::new(false)
        )
        .is_none()
    );
    assert_eq!(paths(&plan(&c, 1, &Running::default())), vec![go]);
}

#[test]
fn cancelled_or_invalid_target_never_yields_a_partial_plan() {
    let (_t, c) = home();
    assert!(
        scan(
            &c,
            &RuleSet::builtin(),
            &Running::default(),
            0,
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert!(
        scan(
            &c,
            &RuleSet::builtin(),
            &Running::default(),
            1000,
            &AtomicBool::new(true)
        )
        .is_err()
    );
}
