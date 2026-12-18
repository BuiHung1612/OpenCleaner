//! A focused, on-demand Dashboard preview. No general scan, cached sizes, CLI cleanup,
//! privacy probing or permission requests. Hand off only the displayed cache roots to
//! the ordinary System Junk review.
use super::{GroupSummary, Item, Plan, PlanSummary, RuleSummary};
use crate::context::Context;
use crate::fs::{self, Detail, Kind};
use crate::guard::{self, Identity, ScanExclusions};
use crate::procs::Running;
use crate::rules::{self, RuleSet};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

// Exact, rebuildable roots. Do not widen this to a rule default/group. DerivedData also
// holds dependency checkouts; simulator device data is not a cache.
const CACHES: &[(&str, &[&str])] = &[
    (
        "dev.xcode.derived",
        &[
            "~/Library/Developer/Xcode/DerivedData/ModuleCache.noindex",
            "~/Library/Developer/Xcode/DerivedData/SDKStatCaches.noindex",
        ],
    ),
    ("dev.go", &["~/Library/Caches/go-build"]),
    ("dev.pip", &["~/Library/Caches/pip"]),
    ("dev.cocoapods", &["~/Library/Caches/CocoaPods"]),
    ("dev.yarn", &["~/Library/Caches/Yarn"]),
    ("dev.npm", &["~/.npm/_cacache"]),
];

/// A blocked, changed, linked or incomplete tree is not a suggestion. Estimate private
/// blocks only; conservatively count no multiply-linked or compressed file.
fn verified_bytes(
    root: &Path,
    id: Identity,
    policy: &ScanExclusions,
    used_dirs: &HashSet<(u64, u64)>,
    cancel: &AtomicBool,
) -> Option<(u64, HashSet<(u64, u64)>)> {
    if id.ino == 0
        || id.kind != Kind::Dir
        || policy.overlaps_tree(root)
        || crate::trash::verified_source_access(root).is_err()
    {
        return None;
    }
    let mut dirs = HashSet::new();
    let mut pending = vec![(root.to_owned(), id)];
    let mut bytes = 0_u64;
    while let Some((dir, expected)) = pending.pop() {
        if cancel.load(Ordering::Relaxed)
            || used_dirs.contains(&(expected.dev, expected.ino))
            || !dirs.insert((expected.dev, expected.ino))
            || !guard::still_same(&dir, &expected)
            || (dir != root && guard::part_of(root, &id, &dir).ok() != Some(expected))
        {
            return None;
        }
        let excluded = policy.entry_filter(&dir);
        let mut valid = true;
        fs::read_dir_cancellable(&dir, Detail::Freed, cancel, &mut |e| {
            if !valid {
                return;
            }
            if e.error.is_some()
                || e.online_only
                || e.mount_point
                || e.dev != id.dev
                || e.ino == 0
                || excluded(e)
                || !matches!(e.kind, Kind::File | Kind::Dir)
            {
                valid = false;
                return;
            }
            let path = dir.join(&e.name);
            if crate::trash::verified_source_access(&path).is_err() {
                valid = false;
                return;
            }
            if e.kind == Kind::Dir {
                pending.push((
                    path,
                    Identity {
                        dev: e.dev,
                        ino: e.ino,
                        kind: Kind::Dir,
                    },
                ));
            } else if e.nlink == 1 && !e.compressed && e.alloc != 0 {
                match e.private.and_then(|n| bytes.checked_add(n.min(e.alloc))) {
                    Some(total) => bytes = total,
                    None => valid = false,
                }
            } else if e.nlink == 0 {
                valid = false;
            }
        })
        .ok()?;
        if !valid || !guard::still_same(&dir, &expected) {
            return None;
        }
    }
    (!cancel.load(Ordering::Relaxed) && guard::still_same(root, &id)).then_some((bytes, dirs))
}

pub(crate) fn scan(
    ctx: &Context,
    set: &RuleSet,
    running: &Running,
    target: u64,
    cancel: &AtomicBool,
) -> Result<PlanSummary, &'static str> {
    if !(1..=1_000_000_000_000).contains(&target) {
        return Err("invalid storage target");
    }
    let home = guard::identity(&ctx.home).ok_or("home volume is unavailable")?;
    let policy = ScanExclusions::load(ctx)?;
    let mut used_dirs = HashSet::new();
    let mut eligible = Vec::new();
    for &(rule_id, patterns) in CACHES {
        let Some(ri) = set.rules.iter().position(|r| r.id == rule_id) else {
            continue;
        };
        let rule = &set.rules[ri];
        if running.any(&rule.running).is_some() {
            continue;
        }
        for pattern in patterns {
            if cancel.load(Ordering::Relaxed) {
                return Err("scan cancelled");
            }
            for path in rules::expand(pattern, ctx) {
                if guard::check(&path, &path, ctx).is_err() {
                    continue;
                }
                let Some(id) = guard::identity(&path).filter(|i| i.dev == home.dev) else {
                    continue;
                };
                let Some((bytes, visited)) = verified_bytes(&path, id, &policy, &used_dirs, cancel)
                else {
                    continue;
                };
                if bytes != 0 {
                    used_dirs.extend(visited);
                    eligible.push(Item {
                        rule: ri,
                        root: path.clone(),
                        path,
                        id,
                        bytes,
                        held: false,
                    });
                }
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("scan cancelled");
    }
    // The fewest roots that meet the target; never broaden to a less safe category to make up a shortfall.
    eligible.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    let mut sum = 0_u64;
    let mut by_rule: BTreeMap<usize, RuleSummary> = BTreeMap::new();
    let mut items = Vec::new();
    for item in eligible {
        if sum >= target {
            break;
        }
        sum = sum
            .checked_add(item.bytes)
            .ok_or("cache estimate exceeded the supported size")?;
        let r = &set.rules[item.rule];
        let summary = by_rule.entry(item.rule).or_insert_with(|| RuleSummary {
            id: r.id.clone(),
            group: r.group.clone(),
            title: if r.id == "dev.xcode.derived" {
                "Xcode compiler caches".into()
            } else {
                r.title.clone()
            },
            note: if r.id == "dev.xcode.derived" {
                "Xcode rebuilds the module and SDK caches; the next build may take longer.".into()
            } else {
                r.note.clone()
            },
            default: false,
            items: 0,
            bytes: 0,
            status: "ready",
            in_use_by: None,
            in_use_id: None,
            kept: 0,
            paths: Some(Vec::new()),
        });
        summary.bytes += item.bytes;
        summary.items += 1;
        summary
            .paths
            .as_mut()
            .unwrap()
            .push((item.path.clone(), item.bytes));
        items.push(item);
    }
    let count = items.len() as u64;
    let groups = set
        .groups
        .iter()
        .filter_map(|g| {
            let rules: Vec<_> = by_rule
                .values()
                .filter(|r| r.group == g.id)
                .cloned()
                .collect();
            (!rules.is_empty()).then(|| GroupSummary {
                id: g.id.clone(),
                title: g.title.clone(),
                rules,
            })
        })
        .collect();
    let id = super::NEXT_PLAN.fetch_add(1, Ordering::Relaxed);
    if !items.is_empty() {
        super::store_plan(Plan {
            id,
            rules: set.rules.clone(),
            items,
        });
    }
    Ok(PlanSummary {
        plan: id,
        groups,
        items: count,
        bytes: sum,
        cancelled: false,
        cached: false,
        measured_at: crate::dircache::now(),
    })
}

#[cfg(test)]
mod tests;
