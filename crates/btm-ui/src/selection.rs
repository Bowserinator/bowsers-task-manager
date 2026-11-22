//! Row selection and keyboard navigation shared by the tables.
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Left,
    Right,
    /// Fold or unfold the focused row.
    Toggle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavOutcome<K> {
    None,
    /// The selection moved to this display row.
    Moved(usize),
    SetExpanded(K, bool),
    /// The focused group row (identified by its row key) should be folded or unfolded.
    SetGroupExpanded(String, bool),
}

/// A displayed row. Rows with a `key` can be selected; `group` names a header row that can only be focused.
#[derive(Clone, Debug)]
pub struct Vis<K> {
    pub key: Option<K>,
    pub group: Option<String>,
    /// Selectable rows folded away below this row.
    pub hidden: Vec<K>,
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
}

/// The selected rows of a table and the rows it currently shows.
#[derive(Clone, Debug)]
pub struct Selection<K> {
    /// The row with the focus; also the only selected row unless `extra` has more.
    pub selected: Option<K>,
    /// Selected rows besides `selected`.
    pub extra: HashSet<K>,
    /// The group header row holding the focus, when the focus is not on a selectable row.
    group: Option<String>,
    anchor: Option<K>,
    /// Rows that fit in the viewport (for PageUp / PageDown).
    pub page_rows: usize,
    vis: Vec<Vis<K>>,
}

impl<K> Default for Selection<K> {
    fn default() -> Self {
        Selection { selected: None, extra: HashSet::new(), group: None, anchor: None, page_rows: 15, vis: Vec::new() }
    }
}

impl<K: Clone + Eq + Hash> Selection<K> {
    /// Sets the rows the table shows, in display order.
    pub fn set_rows(&mut self, rows: Vec<Vis<K>>) {
        self.vis = rows;
    }

    /// Keys of the shown rows that can be selected, in display order.
    pub fn shown_keys(&self) -> impl Iterator<Item = &K> {
        self.vis.iter().filter_map(|v| v.key.as_ref())
    }

    /// Select only this row.
    pub fn select(&mut self, key: Option<K>) {
        self.group = None;
        self.selected = key.clone();
        self.extra.clear();
        self.anchor = key;
    }

    /// Gives the focus to a selected row without changing what is selected.
    pub fn focus_selected(&mut self, key: &K) {
        if self.selected.as_ref() == Some(key) || !self.extra.contains(key) {
            return;
        }
        self.extra.remove(key);
        if let Some(old) = self.selected.replace(key.clone()) {
            self.extra.insert(old);
        }
    }

    pub fn is_selected(&self, key: &K) -> bool {
        self.selected.as_ref() == Some(key) || self.extra.contains(key)
    }

    /// Selected rows, in display order, including those folded away below a shown row.
    pub fn selected_keys(&self) -> Vec<K> {
        self.vis.iter().flat_map(|v| v.key.iter().chain(v.hidden.iter())).filter(|k| self.is_selected(k)).cloned().collect()
    }

    /// Whether everything below a row, folded or not, is selected.
    pub fn parent_selected(&self, row: usize) -> bool {
        let v = &self.vis[row];
        if !v.has_children {
            return false;
        }
        let below = self.vis[row + 1..].iter().take_while(|w| w.depth > v.depth);
        let mut any = false;
        for k in v.hidden.iter().chain(below.flat_map(|w| w.key.iter().chain(w.hidden.iter()))) {
            if !self.is_selected(k) {
                return false;
            }
            any = true;
        }
        any
    }

    /// Keys of the rows from `a` to `b` (either order), with the rows folded away below them.
    fn keys_between(&self, a: usize, b: usize) -> Vec<K> {
        self.vis[a.min(b)..=a.max(b)].iter().flat_map(|v| v.key.iter().chain(v.hidden.iter())).cloned().collect()
    }

    /// Click with modifiers: Ctrl toggles a row, Shift selects everything from the anchor to it.
    pub fn click(&mut self, key: K, ctrl: bool, shift: bool) {
        self.group = None;
        if shift {
            let anchor = self.anchor.clone().or_else(|| self.selected.clone()).unwrap_or_else(|| key.clone());
            if !ctrl {
                self.extra.clear();
            }
            self.select_range(&anchor, &key);
            self.selected = Some(key.clone());
            self.extra.remove(&key);
            self.anchor = Some(anchor);
        } else if ctrl {
            if self.selected.as_ref() == Some(&key) {
                self.extra.remove(&key);
                self.selected = self.extra.iter().next().cloned();
                if let Some(k) = self.selected.clone() {
                    self.extra.remove(&k);
                }
            } else if !self.extra.remove(&key) {
                if let Some(s) = self.selected.take() {
                    self.extra.insert(s);
                }
                self.selected = Some(key.clone());
            }
            self.anchor = Some(key);
        } else {
            self.select(Some(key));
        }
    }

    /// Whether the focus is on the group header row with this key.
    pub fn is_group_focused(&self, id: &str) -> bool {
        self.group.as_deref() == Some(id)
    }

    /// Clears the selection and gives the focus to a group header row.
    pub fn focus_group(&mut self, id: &str) {
        self.select(None);
        self.group = Some(id.to_string());
    }

    pub fn select_all(&mut self) {
        self.group = None;
        let keys: Vec<K> = self.vis.iter().flat_map(|v| v.key.iter().chain(v.hidden.iter())).cloned().collect();
        if self.selected.is_none() {
            self.selected = keys.first().cloned();
        }
        let selected = self.selected.clone();
        self.extra = keys.into_iter().filter(|k| Some(k) != selected.as_ref()).collect();
        self.anchor = selected;
    }

    fn select_range(&mut self, a: &K, b: &K) {
        let pos = |k: &K| self.vis.iter().position(|v| v.key.as_ref() == Some(k));
        let keys: Vec<K> = match (pos(a), pos(b)) {
            (Some(i), Some(j)) => self.keys_between(i, j),
            _ => vec![b.clone()],
        };
        self.extra.extend(keys);
    }

    /// Forget selected rows that are not in `live`.
    pub fn retain_live(&mut self, live: &HashSet<K>) {
        if self.extra.is_empty() {
            return;
        }
        self.extra.retain(|k| live.contains(k));
        if self.selected.is_none() {
            self.selected = self.extra.iter().next().cloned();
            if let Some(k) = self.selected.clone() {
                self.extra.remove(&k);
            }
        }
    }

    pub fn index_of(&self, key: &K) -> Option<usize> {
        self.vis.iter().position(|v| v.key.as_ref() == Some(key))
    }

    /// Whether the shown row for `key` has children that can be folded or unfolded.
    pub fn has_children(&self, key: &K) -> bool {
        self.vis.iter().any(|v| v.key.as_ref() == Some(key) && v.has_children)
    }

    /// Display row index of the focused row, if it is visible.
    pub fn selected_index(&self) -> Option<usize> {
        if let Some(id) = &self.group {
            return self.vis.iter().position(|v| v.group.as_ref() == Some(id));
        }
        self.index_of(self.selected.as_ref()?)
    }

    /// Selects the next shown row after the current one, or the previous one when `backwards`,
    /// wrapping around, whose name in `names` starts with `ch` regardless of case. Returns its row,
    /// or `None` when no shown row matches.
    pub fn select_by_initial(&mut self, ch: char, backwards: bool, names: &HashMap<K, &str>) -> Option<usize> {
        let shown: Vec<(usize, K)> = self.vis.iter().enumerate().filter_map(|(i, v)| v.key.clone().map(|k| (i, k))).collect();
        let current = self.selected_index().and_then(|row| shown.iter().position(|(i, _)| *i == row));
        let count = shown.len();
        if count == 0 {
            return None;
        }
        let first = match (current, backwards) {
            (Some(c), false) => c + 1,
            (Some(c), true) => c + count - 1,
            (None, false) => 0,
            (None, true) => count - 1,
        };
        let step = |n: usize| if backwards { (first + count - n) % count } else { (first + n) % count };
        let (row, key) = (0..count).map(|n| shown[step(n)].clone()).find(|(_, k)| {
            names.get(k).and_then(|name| name.chars().next()).is_some_and(|c| c.to_lowercase().eq(ch.to_lowercase()))
        })?;
        self.select(Some(key));
        Some(row)
    }

    /// When the selected row is no longer shown, selects the first shown one instead.
    /// Returns whether the selection changed.
    pub fn reselect_if_hidden(&mut self) -> bool {
        if self.group.is_some() {
            if self.selected_index().is_some() {
                return false;
            }
            self.group = None;
        }
        if self.selected.as_ref().is_some_and(|k| self.index_of(k).is_some()) {
            return false;
        }
        let first = self.shown_keys().next().cloned();
        if first == self.selected {
            return false;
        }
        self.select(first);
        true
    }

    /// Move the selection to a single row.
    pub fn navigate(&mut self, k: NavKey) -> NavOutcome<K> {
        let out = self.step(k);
        if matches!(out, NavOutcome::Moved(_)) {
            self.extra.clear();
            self.anchor = self.selected.clone();
        }
        out
    }

    /// Move the focus and select every row from the anchor to it.
    pub fn extend(&mut self, k: NavKey) -> NavOutcome<K> {
        let anchor = self.anchor.clone().or_else(|| self.selected.clone());
        let out = self.step(k);
        if let NavOutcome::Moved(row) = out {
            self.extra.clear();
            let from = anchor.as_ref().and_then(|a| self.index_of(a));
            if let (Some(a), Some(from)) = (anchor, from) {
                let range = self.keys_between(from, row);
                self.extra.extend(range.iter().cloned());
                if self.selected.is_none() {
                    self.selected = range.first().cloned();
                }
                if let Some(b) = self.selected.clone() {
                    self.extra.remove(&b);
                }
                self.anchor = Some(a);
            }
        }
        out
    }

    fn focusable(&self, row: usize) -> bool {
        self.vis[row].key.is_some() || self.vis[row].group.is_some()
    }

    /// Gives the focus to a display row, selecting it when it can be selected.
    fn focus_row(&mut self, row: usize) {
        self.group = self.vis[row].group.clone();
        self.selected = self.vis[row].key.clone();
    }

    fn fold_outcome(&self, row: usize, on: bool) -> Option<NavOutcome<K>> {
        match (&self.vis[row].key, &self.vis[row].group) {
            (Some(key), _) => Some(NavOutcome::SetExpanded(key.clone(), on)),
            (None, Some(id)) => Some(NavOutcome::SetGroupExpanded(id.clone(), on)),
            _ => None,
        }
    }

    fn step(&mut self, k: NavKey) -> NavOutcome<K> {
        let rows: Vec<usize> = (0..self.vis.len()).filter(|&i| self.focusable(i)).collect();
        if rows.is_empty() {
            return NavOutcome::None;
        }
        let cur_row = self.selected_index();
        let cur = cur_row.and_then(|r| rows.iter().position(|&i| i == r));
        let page = self.page_rows.max(1);
        let go = |this: &mut Selection<K>, pos: usize| {
            let row = rows[pos.min(rows.len() - 1)];
            this.focus_row(row);
            NavOutcome::Moved(row)
        };
        match k {
            NavKey::Home => go(self, 0),
            NavKey::End => go(self, rows.len() - 1),
            NavKey::Up => go(self, cur.map(|c| c.saturating_sub(1)).unwrap_or(rows.len() - 1)),
            NavKey::Down => go(self, cur.map(|c| c + 1).unwrap_or(0)),
            NavKey::PageUp => go(self, cur.map(|c| c.saturating_sub(page)).unwrap_or(0)),
            NavKey::PageDown => go(self, cur.map(|c| c + page).unwrap_or(0)),
            NavKey::Left => {
                let Some(row) = cur_row else { return NavOutcome::None };
                let (depth, has_children, expanded) = (self.vis[row].depth, self.vis[row].has_children, self.vis[row].expanded);
                if has_children && expanded {
                    if let Some(out) = self.fold_outcome(row, false) {
                        return out;
                    }
                }
                // jump to the parent: nearest earlier focusable row with a smaller depth
                match (0..row).rev().find(|&i| self.focusable(i) && self.vis[i].depth < depth) {
                    Some(p) => {
                        self.focus_row(p);
                        NavOutcome::Moved(p)
                    }
                    None => NavOutcome::None,
                }
            }
            NavKey::Toggle => {
                let Some(row) = cur_row else { return NavOutcome::None };
                if !self.vis[row].has_children {
                    return NavOutcome::None;
                }
                self.fold_outcome(row, !self.vis[row].expanded).unwrap_or(NavOutcome::None)
            }
            NavKey::Right => {
                let Some(row) = cur_row else { return NavOutcome::None };
                let (has_children, expanded) = (self.vis[row].has_children, self.vis[row].expanded);
                if has_children && !expanded {
                    if let Some(out) = self.fold_outcome(row, true) {
                        return out;
                    }
                }
                if has_children && row + 1 < self.vis.len() && self.focusable(row + 1) {
                    self.focus_row(row + 1);
                    return NavOutcome::Moved(row + 1);
                }
                NavOutcome::None
            }
        }
    }
}
