//! Immutable per-event model shared by Win32 painting and keyboard navigation.
//! Pure layout logic is also tested on the build host, without starting a Windows UI.

use serde_json::Value;
use std::collections::HashMap;
use std::ops::Range;

pub const STRIDE: f32 = 50.0;
pub const ROW_HEIGHT: f32 = 46.0;

/// The minimal range of rows intersecting the panel, including partially visible ends.
pub fn visible_rows(scroll: f32, height: f32, count: usize) -> Range<usize> {
    if height <= 0.0 {
        return 0..0;
    }
    let scroll = scroll.max(0.0);
    let mut start = (scroll / STRIDE).floor() as usize;
    if (start as f32) * STRIDE + ROW_HEIGHT <= scroll {
        start += 1;
    }
    let end = ((scroll + height) / STRIDE).ceil() as usize;
    start.min(count)..end.min(count)
}

pub struct Row {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub dir: bool,
    pub rest: bool,
    pub partial: bool,
    pub token: Option<String>,
}

fn take_string(value: &mut Value) -> Option<String> {
    match value.take() {
        Value::String(s) => Some(s),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Control {
    pub row: usize,
    pub visit: bool, // checkbox sorts before the row's open/reveal action
}

#[derive(Default)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    /// Row numbers for the biggest bubbles; any trailing size without a row is Others.
    pub bubble_rows: Vec<usize>,
    pub bubble_sizes: Vec<f64>,
    pub bubbles: Vec<(usize, f32, f32, f32)>, // index, normalized center and radius
    all: Vec<Control>,
    checks: Vec<Control>,
    visits: Vec<Control>,
}

impl Snapshot {
    pub fn new(mut event: Value) -> Self {
        let mut snapshot = Self::default();
        let Some(Value::Array(entries)) = event.get_mut("entries").map(Value::take) else {
            return snapshot;
        };
        let mut total = 0.0;
        snapshot.rows.reserve(entries.len());
        for (index, mut e) in entries.into_iter().enumerate() {
            let dir = e["is_dir"] == true;
            let rest = e["rest"] == true;
            let token = if e["selectable"] == true {
                e.get_mut("trash_token").and_then(take_string)
            } else {
                None
            };
            if token.is_some() {
                let check = Control {
                    row: index,
                    visit: false,
                };
                snapshot.all.push(check);
                snapshot.checks.push(check);
            }
            if dir || !rest {
                let visit = Control {
                    row: index,
                    visit: true,
                };
                snapshot.all.push(visit);
                snapshot.visits.push(visit);
            }
            let size = e["size"].as_u64().unwrap_or(0);
            total += size as f64;
            snapshot.rows.push(Row {
                path: e.get_mut("path").and_then(take_string).unwrap_or_default(),
                name: if rest {
                    format!("{} smaller files", e["files"].as_u64().unwrap_or(0))
                } else {
                    e.get_mut("name")
                        .and_then(take_string)
                        .unwrap_or_else(|| "?".into())
                },
                size,
                dir,
                rest,
                partial: e["scan_status"] == "partial",
                token,
            });
        }
        // Engine rows are already sorted by size. Prepare the chart once per scan event.
        if total > 0.0 {
            for (i, row) in snapshot
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.size > 0)
                .take(14)
            {
                if row.size as f64 >= total * 0.015 {
                    snapshot.bubble_rows.push(i);
                    snapshot.bubble_sizes.push(row.size as f64);
                }
            }
            let rest = total - snapshot.bubble_sizes.iter().sum::<f64>();
            if rest >= total * 0.015 {
                snapshot.bubble_sizes.push(rest);
            }
        }
        snapshot.bubbles = pack(&snapshot.bubble_sizes);
        snapshot
    }

    pub fn controls(&self, all: bool, can_toggle: bool) -> &[Control] {
        match (all, can_toggle) {
            (true, true) => &self.all,
            (true, false) => &self.visits,
            (false, true) => &self.checks,
            (false, false) => &[],
        }
    }

    /// A new final scan keeps a selection only if it still names the same object.
    pub fn retain_selected(&self, selected: &mut HashMap<String, String>) -> u64 {
        if selected.is_empty() {
            return 0;
        }
        let mut kept = HashMap::with_capacity(selected.len());
        let mut bytes = 0u64;
        for row in &self.rows {
            if row
                .token
                .as_ref()
                .is_some_and(|t| selected.get(&row.path) == Some(t))
                && let Some((path, token)) = selected.remove_entry(&row.path)
            {
                kept.insert(path, token);
                bytes = bytes.saturating_add(row.size);
            }
        }
        *selected = kept;
        bytes
    }
}

/// Index into "controls before the list, logical row controls, controls after the list".
/// Tab wraps; arrows stop at either end of the checkbox sequence.
pub fn next_index(at: Option<usize>, count: usize, by: isize, wrap: bool) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match at {
        None if by < 0 && wrap => last,
        None => 0,
        Some(i) if wrap => (i as isize + by).rem_euclid(count as isize) as usize,
        Some(i) => i.saturating_add_signed(by).min(last),
    })
}

/// Area-proportional circles, largest first, each placed at the first free spot along an
/// outward spiral, then scaled to a unit radius (the same layout as the macOS map).
fn pack(sizes: &[f64]) -> Vec<(usize, f32, f32, f32)> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by(|&a, &b| sizes[b].total_cmp(&sizes[a]));
    let max = sizes.iter().cloned().fold(1.0, f64::max);
    let mut placed: Vec<(usize, f32, f32, f32)> = Vec::new();
    for i in order {
        let r = ((sizes[i] / max).sqrt() as f32).max(0.06);
        let (mut angle, mut p) = (0.0f32, (0.0f32, 0.0f32));
        while placed
            .iter()
            .any(|&(_, x, y, pr)| ((x - p.0).powi(2) + (y - p.1).powi(2)).sqrt() < pr + r + 0.03)
        {
            angle += 0.12;
            let d = angle * 0.04;
            p = (angle.cos() * d, angle.sin() * d);
        }
        placed.push((i, p.0, p.1, r));
    }
    if placed.is_empty() {
        return placed;
    }
    let min_x = placed.iter().map(|b| b.1 - b.3).fold(f32::MAX, f32::min);
    let max_x = placed.iter().map(|b| b.1 + b.3).fold(f32::MIN, f32::max);
    let min_y = placed.iter().map(|b| b.2 - b.3).fold(f32::MAX, f32::min);
    let max_y = placed.iter().map(|b| b.2 + b.3).fold(f32::MIN, f32::max);
    let (mx, my) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
    let extent = placed
        .iter()
        .map(|b| ((b.1 - mx).powi(2) + (b.2 - my).powi(2)).sqrt() + b.3)
        .fold(0.0, f32::max)
        .max(1e-3);
    let k = 1.0 / extent;
    placed
        .into_iter()
        .map(|(i, x, y, r)| (i, (x - mx) * k, (y - my) * k, r * k))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_visible_rows_include_partial_ends_but_not_spacing() {
        assert_eq!(visible_rows(0.0, 500.0, 100_000), 0..10);
        assert_eq!(visible_rows(45.5, 5.0, 100_000), 0..2);
        assert_eq!(visible_rows(46.0, 4.0, 100_000), 1..1);
        assert_eq!(visible_rows(50_025.0, 500.0, 100_000), 1_000..1_011);
        assert_eq!(visible_rows(50.0, 500.0, 2), 1..2);
        assert_eq!(visible_rows(500.0, 5.0, 2), 2..2);
        assert!(visible_rows(0.0, 0.0, 15).is_empty());
    }

    #[test]
    fn nav_keeps_offscreen_rows_and_skips_untickable_summaries() {
        let n = 10_000;
        let mut entries: Vec<_> = (0..n)
            .map(|i| {
                json!({
                    "name": i.to_string(), "path": format!("x/{i}"), "size": 1,
                    "selectable": true, "trash_token": "abc", "is_dir": true
                })
            })
            .collect();
        entries.push(json!({"name":"small", "rest":true, "files":3, "size":1}));
        entries.push(json!({"name":"drive", "path":"X:", "is_dir":true, "selectable":false}));
        let snapshot = Snapshot::new(json!({"entries":entries}));
        assert_eq!(snapshot.rows[999].name, "999");
        assert!(snapshot.rows[999].dir);
        assert!(!snapshot.rows[999].partial);
        assert!(snapshot.rows[n].rest);
        let tab = snapshot.controls(true, true);
        assert_eq!(tab.len(), n * 2 + 1);
        assert_eq!(
            tab[999 * 2],
            Control {
                row: 999,
                visit: false
            }
        );
        assert_eq!(
            tab[999 * 2 + 1],
            Control {
                row: 999,
                visit: true
            }
        );
        assert_eq!(tab.last().unwrap().row, n + 1);
        assert_eq!(snapshot.controls(false, true).len(), n);
        assert_eq!(snapshot.controls(true, false).len(), n + 1);
        assert!(snapshot.controls(false, false).is_empty());
        assert_eq!(next_index(Some(0), 6, -1, true), Some(5));
        assert_eq!(next_index(Some(5), 6, 1, false), Some(5));
        assert_eq!(next_index(None, 0, 1, true), None);
        let mut selected = [
            ("x/55".to_string(), "abc".to_string()),
            ("x/99".into(), "stale".into()),
        ]
        .into();
        assert_eq!(snapshot.retain_selected(&mut selected), 1);
        assert_eq!(selected.len(), 1);
        assert_eq!(snapshot.bubble_sizes, vec![(n + 1) as f64]); // all rows are smaller than 1.5%
        assert!(snapshot.bubble_rows.is_empty());
        assert_eq!(snapshot.bubbles, vec![(0, 0.0, 0.0, 1.0)]);
    }

    #[test]
    fn chart_and_identity_are_replaced_with_each_snapshot() {
        let snapshot = Snapshot::new(json!({"entries":[
            {"name":"folder","path":"f","size":90,"is_dir":true,"selectable":true,"trash_token":"new"},
            {"name":"hidden token","path":"z","size":6,"selectable":false,"trash_token":"old"},
            {"name":"partial","path":"b","size":4, "scan_status":"partial"}
        ]}));
        assert!(snapshot.rows[2].partial);
        assert_eq!(snapshot.bubble_rows, [0, 1, 2]);
        assert_eq!(snapshot.bubble_sizes, [90.0, 6.0, 4.0]);
        for (idx, x, y, r) in &snapshot.bubbles {
            assert!(*idx < 3 && *r > 0.0 && x.hypot(*y) + r <= 1.00001);
        }
        let mut selected = [("f".into(), "old".into()), ("z".into(), "old".into())].into();
        assert_eq!(snapshot.retain_selected(&mut selected), 0);
        assert!(selected.is_empty());
    }
}
