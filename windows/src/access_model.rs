//! A small, platform-neutral semantic snapshot. Only controls from the latest visible
//! frame can act. IDs are not positional and never reused for a row that left the tree.
use accesskit::{Action, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate};
use std::collections::HashMap;
use std::hash::Hash;

const ROOT: NodeId = NodeId(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    Check(Toggled),
    Tab(bool, Group),
    Choice(bool, Group),
    Disclosure(bool),
    Text,
}

/// Stable UIA selection containers, including separately named rows of radio buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group { Pages, Settings, Filter, Language, FileSize, IdleDays, Schedule, DiskLimit, WatchLimit, Interval }

impl Group {
    fn node(self) -> NodeId { NodeId(self as u64 + 2) }
    fn name(self) -> &'static str {
        match self { Self::Pages => "Pages", Self::Settings => "Settings", Self::Filter => "Filter",
            Self::Language => "Language", Self::FileSize => "At least", Self::IdleDays => "Not opened for",
            Self::Schedule => "How often", Self::DiskLimit => "Below", Self::WatchLimit => "Larger than", Self::Interval => "Every" }
    }
}

pub fn check(on: bool, partial: bool) -> Kind {
    Kind::Check(if partial { Toggled::Mixed } else if on { Toggled::True } else { Toggled::False })
}

pub struct Item<A> {
    pub action: Option<A>,
    pub name: String,
    pub kind: Kind,
    pub bounds: Rect,
    pub enabled: bool,
}

pub struct Model<A> {
    next: u64,
    scope: String,
    ids: HashMap<(Option<A>, String, usize), NodeId>,
    nodes: HashMap<NodeId, Node>,
    targets: HashMap<NodeId, A>,
    focus: NodeId,
}

impl<A: Eq + Hash + Clone> Default for Model<A> {
    fn default() -> Self {
        Self { next: 32, scope: String::new(), ids: HashMap::new(), nodes: HashMap::new(), targets: HashMap::new(), focus: ROOT }
    }
}

impl<A: Eq + Hash + Clone> Model<A> {
    pub fn target(&self, id: NodeId) -> Option<A> {
        self.targets.get(&id).cloned()
    }

    /// An explicit platform focus request is published immediately, independent of WM_PAINT.
    /// Focus-only updates cannot change controls, nor focus a stale or disabled ID.
    pub fn focus_target(&mut self, id: NodeId) -> Option<TreeUpdate> {
        if self.focus == id || !self.targets.contains_key(&id) { return None; }
        self.focus = id;
        Some(TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: id })
    }

    /// Drop invisible/replaced targets; publish only changed nodes (no spinner-frame chatter).
    pub fn frame(&mut self, page: &str, items: Vec<Item<A>>, focus: Option<&A>, bounds: Rect) -> Option<TreeUpdate> {
        let first = self.nodes.is_empty();
        if self.scope != page {
            self.ids.clear();
            self.scope = page.to_owned();
        }
        let mut previous = std::mem::take(&mut self.ids);
        let mut seen = HashMap::<(Option<A>, String), usize>::new();
        let mut nodes = HashMap::new();
        let mut containers: HashMap<Group, (Node, Rect)> = HashMap::new();
        let mut root = Node::new(Role::Window);
        root.set_label(format!("OpenCleaner - {page}"));
        root.set_bounds(bounds);
        let mut focused = ROOT;
        self.targets.clear();
        for item in items {
            if item.name.is_empty() { continue; }
            let base = (item.action.clone(), item.name.clone());
            let occurrence = seen.entry(base.clone()).or_default();
            let key = (base.0, base.1, *occurrence);
            *occurrence += 1;
            let id = previous.remove(&key).unwrap_or_else(|| {
                let id = NodeId(self.next);
                self.next += 1;
                id
            });
            self.ids.insert(key, id);
            let role = match item.kind {
                Kind::Text => Role::Label,
                Kind::Button | Kind::Disclosure(_) => Role::Button,
                Kind::Check(_) => Role::CheckBox,
                Kind::Tab(..) => Role::Tab,
                Kind::Choice(..) => Role::RadioButton,
            };
            let mut node = Node::new(role);
            if item.kind == Kind::Text { node.set_value(item.name); } else { node.set_label(item.name); }
            node.set_bounds(item.bounds);
            match item.kind {
                Kind::Check(v) => node.set_toggled(v),
                Kind::Tab(v, _) => node.set_selected(v),
                Kind::Choice(v, _) => node.set_toggled(if v { Toggled::True } else { Toggled::False }),
                Kind::Disclosure(v) => node.set_expanded(v),
                _ => {}
            }
            if let Some(a) = item.action {
                if item.enabled {
                    node.add_action(Action::Click);
                    if let Kind::Disclosure(open) = item.kind { node.add_action(if open { Action::Collapse } else { Action::Expand }); }
                    node.add_action(Action::Focus);
                    // Some views show one action in two places (e.g. a Space Lens
                    // row and one of its bubbles). Keep the precise UIA target
                    // when later repaints still show that presentation.
                    if Some(&a) == focus && (focused == ROOT || id == self.focus) { focused = id; }
                    self.targets.insert(id, a);
                } else {
                    node.set_disabled();
                }
            } else if !item.enabled && item.kind != Kind::Text {
                node.set_disabled();
            }
            if let Kind::Tab(_,g) | Kind::Choice(_,g) = item.kind {
                let (container, bounds) = containers.entry(g).or_insert_with(|| {
                    let mut n = Node::new(if role == Role::Tab { Role::TabList } else { Role::RadioGroup });
                    n.set_label(crate::i18n::tr(g.name()).into_owned());
                    root.push_child(g.node());
                    (n, item.bounds)
                });
                *bounds = bounds.union(item.bounds);
                container.push_child(id);
            } else {
                root.push_child(id);
            }
            nodes.insert(id, node);
        }
        for (group, (mut container, bounds)) in containers {
            container.set_bounds(bounds);
            nodes.insert(group.node(), container);
        }
        nodes.insert(ROOT, root);
        let changes: Vec<_> = nodes.iter().filter(|(id, n)| self.nodes.get(id) != Some(n)).map(|(id, n)| (*id, n.clone())).collect();
        let changed = !changes.is_empty() || focused != self.focus;
        self.focus = focused;
        self.nodes = nodes;
        changed.then(|| TreeUpdate { nodes: changes, tree: first.then(|| TreeInfo::new(ROOT)), tree_id: TreeId::ROOT, focus: focused })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r() -> Rect { Rect::new(0., 0., 100., 30.) }
    fn item(name: &str, enabled: bool, partial: bool) -> Item<usize> {
        Item { action: Some(5), name: name.into(), kind: check(true, partial), bounds: r(), enabled }
    }
    #[test]
    fn stale_index_and_disabled_items_cannot_activate() {
        let mut m = Model::default();
        let u = m.frame("Junk", vec![item("First path", true, false)], Some(&5), r()).unwrap();
        let old = u.focus;
        assert_ne!(old, ROOT);
        assert_eq!(m.target(old), Some(5));
        let u = m.frame("Junk", vec![item("Different path", true, true)], Some(&5), r()).unwrap();
        assert_ne!(old, u.focus);
        assert_eq!(m.target(old), None);
        let (_, n) = u.nodes.iter().find(|(id, _)| *id == u.focus).unwrap();
        assert_eq!(n.role(), Role::CheckBox);
        assert_eq!(n.toggled(), Some(Toggled::Mixed));
        assert_eq!(check(false, false), Kind::Check(Toggled::False));
        let new = u.focus;
        m.frame("Junk", vec![item("Different path", false, false)], Some(&5), r()).unwrap();
        assert_eq!(m.target(new), None);
        assert!(m.frame("Junk", vec![item("Different path", false, false)], None, r()).is_none());
    }
    #[test]
    fn explicit_focus_delta_preserves_the_exact_control_across_repaint() {
        let mut model = Model::default();
        let items = || vec![item("List row", true, false), item("Matching bubble", true, false)];
        let first = model.frame("Lens", items(), Some(&5), r()).unwrap();
        let duplicate = first.nodes.iter().find(|(_, n)| n.label() == Some("Matching bubble")).unwrap().0;
        assert_ne!(duplicate, first.focus);
        let uia = model.focus_target(duplicate).unwrap();
        assert_eq!(uia.focus, duplicate);
        assert!(uia.nodes.is_empty() && uia.tree.is_none());
        assert!(model.frame("Lens", items(), Some(&5), r()).is_none());
        assert!(model.focus_target(duplicate).is_none());
        model.frame("Lens", vec![item("List row", true, false)], Some(&5), r()).unwrap();
        assert!(model.focus_target(duplicate).is_none());
    }

    #[test]
    fn localized_controls_have_distinct_ids_and_real_roles() {
        let groups = [Group::Filter, Group::Settings, Group::FileSize, Group::IdleDays, Group::Schedule, Group::DiskLimit, Group::WatchLimit, Group::Interval];
        assert!(groups.into_iter().all(|g| !g.name().is_empty()));
        let mut m = Model::default();
        let kinds = [Kind::Button, Kind::Choice(true, Group::Language), Kind::Tab(true, Group::Pages), Kind::Disclosure(false), Kind::Text];
        let rows = kinds.into_iter().map(|kind| Item { action: Some(1), name: "Cài đặt".into(), kind, bounds: r(), enabled: true }).collect();
        let update = m.frame("Chung", rows, Some(&1), r()).unwrap();
        assert_eq!(update.nodes.len(), 8);
        assert_eq!(update.nodes.iter().find(|(_,n)| n.role()==Role::Label).unwrap().1.value(), Some("Cài đặt"));
        for (g, r) in [(Group::Language, Role::RadioGroup), (Group::Pages, Role::TabList)] {
            let (_, n) = update.nodes.iter().find(|(id,_)| *id == g.node()).unwrap();
            assert_eq!(n.role(), r);
            assert_eq!(n.children().len(), 1);
        }
        assert_eq!(update.nodes.iter().find(|(_,n)| n.role()==Role::Tab).unwrap().1.is_selected(), Some(true));
        assert_eq!(update.nodes.iter().find(|(_,n)| n.role()==Role::RadioButton).unwrap().1.toggled(), Some(Toggled::True));
        m.frame("Khác", Vec::new(), None, r()).unwrap();
        assert!(m.target(update.focus).is_none());
    }
}
