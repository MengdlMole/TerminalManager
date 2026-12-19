use crate::pty;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Definition {
    pub id: String,
    pub name: String,
    pub group: String,
    pub cwd: String,
    pub shell: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
}
impl Definition {
    pub fn new(group: String, cwd: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: "Terminal".into(),
            group,
            cwd,
            shell: pty::default_shell(),
            tags: vec![],
            pinned: false,
        }
    }
    pub fn matches(&self, query: &str) -> bool {
        let hay = format!(
            "{} {} {} {}",
            self.name,
            if self.group.is_empty() {
                "未分组"
            } else {
                &self.group
            },
            self.cwd,
            self.tags.join(" ")
        )
        .to_lowercase();
        query
            .split_whitespace()
            .all(|word| hay.contains(&word.to_lowercase()))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    version: u8,
    pub terminals: Vec<Definition>,
    #[serde(default)]
    pub archived: Vec<Definition>,
    pub groups: Vec<String>,
    #[serde(default)]
    pub group_directories: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub collapsed: Vec<String>,
    pub active_id: Option<String>,
    pub font_size: f32,
    pub scrollback: usize,
    #[serde(default = "sidebar")]
    pub sidebar_width: f32,
}
fn sidebar() -> f32 {
    270.
}
impl Default for Workspace {
    fn default() -> Self {
        Self {
            version: 1,
            terminals: vec![],
            archived: vec![],
            groups: vec!["默认分组".into()],
            group_directories: BTreeMap::new(),
            collapsed: vec![],
            active_id: None,
            font_size: 14.,
            scrollback: 3000,
            sidebar_width: sidebar(),
        }
    }
}
pub fn unique(items: impl Iterator<Item = String>, max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .take(max)
        .collect()
}
impl Workspace {
    pub fn decode(data: &[u8]) -> Result<Self, String> {
        let mut ws: Self = serde_json::from_slice(data).map_err(|e| e.to_string())?;
        let mut ids = HashSet::new();
        if ws.version != 1
            || ws.terminals.len() > 128
            || ws
                .terminals
                .iter()
                .chain(&ws.archived)
                .any(|d| d.id.is_empty() || !ids.insert(&d.id))
        {
            return Err("配置版本或终端 ID 无效".into());
        }
        ws.groups = unique(
            ws.groups.into_iter().chain(
                ws.terminals
                    .iter()
                    .chain(&ws.archived)
                    .map(|t| t.group.clone()),
            ),
            usize::MAX,
        );
        ws.sidebar_width = ws.sidebar_width.clamp(220., 520.);
        ws.font_size = ws.font_size.clamp(10., 24.);
        ws.scrollback = ws.scrollback.clamp(500, 10000);
        if ws.active().is_none() {
            ws.active_id = ws.terminals.first().map(|d| d.id.clone())
        }
        Ok(ws)
    }
    pub fn active(&self) -> Option<&Definition> {
        self.terminals
            .iter()
            .find(|d| Some(&d.id) == self.active_id.as_ref())
    }
    pub fn resolve(&self, key: &str) -> Result<Definition, String> {
        if let Some(t) = self.terminals.iter().find(|d| d.id == key) {
            return Ok(t.clone());
        }
        let mut found = self
            .terminals
            .iter()
            .filter(|d| d.name == key || (!key.is_empty() && d.id.starts_with(key)));
        let first = found.next().ok_or("未找到终端")?;
        if found.next().is_some() {
            return Err("名称或 ID 前缀不唯一".into());
        }
        Ok(first.clone())
    }
    pub fn activate(&mut self, d: &Definition) {
        self.collapsed.retain(|g| *g != d.group);
        self.active_id = Some(d.id.clone());
    }
    pub fn put(&mut self, mut d: Definition) -> Result<(), String> {
        d.name = d.name.trim().to_owned();
        d.group = d.group.trim().to_owned();
        if d.name.is_empty() {
            return Err("请输入终端名称".into());
        }
        if d.name.chars().count() > 120 || d.group.chars().count() > 80 {
            return Err("终端或分组名称过长".into());
        }
        d.tags = unique(d.tags.into_iter(), 12);
        let group = d.group.clone();
        if let Some(old) = self.terminals.iter_mut().find(|t| t.id == d.id) {
            *old = d
        } else if self.terminals.len() >= 128 {
            return Err("工作空间已满，请先归档其他终端（最多 128 个未归档终端）".into());
        } else {
            self.terminals.push(d)
        }
        if !group.is_empty() && !self.groups.contains(&group) {
            self.groups.push(group)
        }
        Ok(())
    }
    pub fn group(&mut self, old: &str, name: &str, dirs: Vec<String>) -> Result<(), String> {
        if name.is_empty() || name.chars().count() > 80 {
            return Err("请输入 1–80 字的分组名称".into());
        }
        if name != old && self.groups.iter().any(|g| g == name) {
            return Err("分组已存在".into());
        }
        if old.is_empty() {
            self.groups.push(name.into())
        } else {
            *self
                .groups
                .iter_mut()
                .find(|g| *g == old)
                .ok_or("分组不存在")? = name.into();
            self.move_group(old, name);
        }
        self.group_directories
            .insert(name.into(), unique(dirs.into_iter(), 32));
        Ok(())
    }
    fn move_group(&mut self, old: &str, name: &str) {
        self.group_directories.remove(old);
        self.collapsed.retain(|g| g != old && g != name);
        for t in self.terminals.iter_mut().chain(&mut self.archived) {
            if t.group == old {
                t.group = name.into()
            }
        }
    }
    pub fn remove_group(&mut self, name: &str) {
        self.groups.retain(|g| g != name);
        self.move_group(name, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_workspace_starts_unpinned_without_archives() {
        let mut ws = Workspace::default();
        ws.put(Definition::new("group".into(), "~".into())).unwrap();
        let mut legacy = serde_json::json!(ws);
        legacy.as_object_mut().unwrap().remove("archived");
        legacy["terminals"][0]
            .as_object_mut()
            .unwrap()
            .remove("pinned");
        let loaded = Workspace::decode(&serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(loaded.archived.is_empty());
        assert!(!loaded.active().unwrap().pinned);
    }
    #[test]
    fn move_group_preserves_id_and_directories() {
        let mut ws = Workspace::default();
        let mut d = Definition::new("work".into(), "~".into());
        d.tags = vec!["  build ".into(), "build".into()];
        ws.put(d.clone()).unwrap();
        ws.active_id = Some(d.id.clone());
        ws.group("work", "tools", vec!["/tmp".into(), "/tmp".into()])
            .unwrap();
        let mut ws: Workspace = serde_json::from_str(&serde_json::to_string(&ws).unwrap()).unwrap();
        assert_eq!(ws.group_directories["tools"], ["/tmp"]);
        assert!(ws.active().unwrap().matches("TOOLS bui"));
        ws.remove_group("tools");
        assert_eq!(ws.active().unwrap().group, "");
        assert_eq!(ws.active().unwrap().tags, ["build"]);
        assert_eq!(ws.active().unwrap().id, d.id);
    }
    #[test]
    fn duplicate_name_requires_id() {
        let mut ws = Workspace::default();
        for id in ["abcdef", "abcxyz"] {
            let mut d = Definition::new(String::new(), "~".into());
            d.id = id.into();
            ws.put(d).unwrap();
        }
        assert!(ws.resolve("abc").is_err());
        assert!(ws.resolve("Terminal").is_err());
        assert_eq!(ws.resolve("abcd").unwrap().id, "abcdef");
    }
}
