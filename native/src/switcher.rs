//! Window-local navigation history. Switching never reorders the workspace.
use crate::model::{Definition, Workspace};
use std::collections::HashMap;

pub const ROW_HEIGHT: f32 = 56.;
pub const LIST: &str = "terminal-switcher";

#[derive(Default)]
pub struct Switcher {
    recent: Vec<String>,
    selected: Option<String>,
}

impl Switcher {
    pub fn visit(&mut self, id: &str) {
        self.recent.retain(|other| other != id);
        self.recent.insert(0, id.to_owned());
    }

    pub fn remove(&mut self, id: &str) {
        self.recent.retain(|other| other != id);
        if self.selected.as_deref() == Some(id) {
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.selected = None;
    }

    pub fn results<'a>(&self, ws: &'a Workspace, input: &str) -> Vec<&'a Definition> {
        let query = input.trim().to_lowercase();
        let rank: HashMap<_, _> = self
            .recent
            .iter()
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        let mut results: Vec<_> = ws
            .terminals
            .iter()
            .filter(|d| query.is_empty() || d.matches(&query))
            .collect();
        results.sort_by_cached_key(|d| {
            let priority = if query.is_empty() {
                usize::from(ws.active_id.as_ref() == Some(&d.id))
            } else {
                let name = d.name.to_lowercase();
                if name == query {
                    0
                } else if name.starts_with(&query) {
                    1
                } else if name.contains(&query) {
                    2
                } else {
                    3
                }
            };
            (priority, rank.get(&d.id).copied().unwrap_or(usize::MAX))
        });
        results
    }

    pub fn index(&self, results: &[&Definition]) -> usize {
        results
            .iter()
            .position(|d| Some(&d.id) == self.selected.as_ref())
            .unwrap_or(0)
    }

    pub fn step(&mut self, results: &[&Definition], delta: isize) -> usize {
        if results.is_empty() {
            self.reset();
            return 0;
        }
        let current = self.index(results);
        let next = if delta.unsigned_abs() == 1 {
            (current as isize + delta).rem_euclid(results.len() as isize) as usize
        } else {
            current.saturating_add_signed(delta).min(results.len() - 1)
        };
        self.selected = Some(results[next].id.clone());
        next
    }
}
