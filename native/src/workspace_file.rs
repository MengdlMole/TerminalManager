//! Persistence for the native workspace only. Never back up PTY data or RPC credentials.
use crate::{model::Workspace, storage};
use std::{fs, io::ErrorKind, path::Path};

const PRIMARY: &str = "workspace.json";
const BACKUP: &str = "workspace.json.bak";

pub enum WorkspaceFile {
    // Keep the bytes we actually read, including any pre-normalization differences.
    Writable(Option<Vec<u8>>),
    Recovery(Option<Vec<u8>>),
    ReadOnly,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}：{e}", path.display())),
    }
}

impl WorkspaceFile {
    pub fn load() -> Result<(Workspace, Self), String> {
        let legacy = dirs::config_dir()
            .filter(|_| std::env::var_os("TM_CONFIG_DIR").is_none())
            .map(|dir| dir.join("terminal-manager/workspace.json"));
        Self::open(&storage::config_dir(), legacy.as_deref())
    }

    fn open(dir: &Path, legacy: Option<&Path>) -> Result<(Workspace, Self), String> {
        let primary = read(&dir.join(PRIMARY))?;
        let problem = if let Some(bytes) = primary.as_deref() {
            match Workspace::decode(bytes) {
                Ok(ws) => return Ok((ws, Self::Writable(primary))),
                Err(e) => {
                    // Do not offer to downgrade a workspace created by a different version.
                    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(bytes) {
                        if json.get("version").is_some_and(|v| v.as_u64() != Some(1)) {
                            return Err("工作空间版本不兼容，已保留原文件".into());
                        }
                    }
                    Some(e)
                }
            }
        } else {
            None
        };
        if let Some(bytes) = read(&dir.join(BACKUP))? {
            let ws = Workspace::decode(&bytes)
                .map_err(|e| format!("无法加载工作空间，备份也无法读取：{e}"))?;
            return Ok((ws, Self::Recovery(primary)));
        }
        if let Some(problem) = problem {
            return Err(format!("工作空间损坏且没有备份：{problem}"));
        }
        if let Some(path) = legacy {
            if let Some(bytes) = read(path)? {
                return Ok((Workspace::decode(&bytes)?, Self::Writable(None)));
            }
        }
        Ok((Workspace::default(), Self::Writable(None)))
    }

    pub fn writable(&self) -> bool {
        matches!(self, Self::Writable(_))
    }

    pub fn check_current(&self, dir: &Path) -> Result<(), String> {
        let Self::Writable(previous) = self else {
            return Err("工作空间尚未启用保存".into());
        };
        if read(&dir.join(PRIMARY))? != *previous {
            return Err("磁盘上的工作空间已变化，已暂停写入以保留外部修改".into());
        }
        Ok(())
    }

    pub fn save(&mut self, dir: &Path, ws: &Workspace) -> Result<(), String> {
        self.check_current(dir)?;
        let Self::Writable(previous) = self else {
            unreachable!()
        };
        let data = serde_json::to_vec_pretty(ws).map_err(|e| e.to_string())?;
        let backup = dir.join(BACKUP);
        if previous.as_ref() == Some(&data) {
            if read(&backup)?.is_none_or(|b| Workspace::decode(&b).is_err()) {
                storage::atomic_write_in(dir, BACKUP, &data)?;
            }
            return Ok(());
        }
        // A failed first commit must not reappear as a recovery preview.
        let initial = previous.is_none();
        if initial && backup.try_exists().map_err(|e| e.to_string())? {
            return Err("工作空间备份已变化，请重新启动后核对".into());
        }
        storage::atomic_write_in(dir, BACKUP, previous.as_deref().unwrap_or(&data))?;
        if let Err(error) = storage::atomic_write_in(dir, PRIMARY, &data) {
            if initial && read(&backup)?.as_ref() == Some(&data) {
                fs::remove_file(&backup).map_err(|e| format!("{error}，清理临时备份失败：{e}"))?;
            }
            return Err(error);
        }
        *previous = Some(data);
        Ok(())
    }

    pub fn restore(&mut self, dir: &Path, ws: &Workspace) -> Result<(), String> {
        let Self::Recovery(original) = self else {
            return Err("当前没有待恢复的备份".into());
        };
        if read(&dir.join(PRIMARY))? != *original {
            return Err("原文件已变化，请重新启动后核对工作空间".into());
        }
        let data = serde_json::to_vec_pretty(ws).map_err(|e| e.to_string())?;
        if let Some(bytes) = original {
            let name = format!("workspace.damaged-{}.json", uuid::Uuid::new_v4());
            storage::atomic_write_in(dir, &name, bytes)?;
        }
        storage::atomic_write_in(dir, PRIMARY, &data)?;
        *self = Self::Writable(Some(data));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Definition;
    use std::path::PathBuf;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("tm-workspace-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn seed(&self) -> (Workspace, WorkspaceFile) {
            let (mut ws, mut file) = WorkspaceFile::open(&self.0, None).unwrap();
            let mut d = Definition::new("开发".into(), "/project".into());
            d.tags = vec!["api".into()];
            ws.active_id = Some(d.id.clone());
            ws.put(d).unwrap();
            file.save(&self.0, &ws).unwrap();
            (ws, file)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn no_op_exit_preserves_previous_revision_and_recovers_a_damaged_primary() {
        let scratch = Scratch::new();
        let dir = &scratch.0;
        let (mut ws, mut file) = scratch.seed();
        let first = fs::read(dir.join(PRIMARY)).unwrap();
        ws.terminals[0].name = "renamed".into();
        file.save(dir, &ws).unwrap();
        file.save(dir, &ws).unwrap();
        assert_eq!(fs::read(dir.join(BACKUP)).unwrap(), first);
        let damaged = b"{broken";
        fs::write(dir.join(PRIMARY), damaged).unwrap();
        let (mut preview, mut file) = WorkspaceFile::open(dir, None).unwrap();
        assert!(!file.writable());
        assert_eq!(preview.active().unwrap().tags, ["api"]);
        assert_eq!(preview.active().unwrap().group, "开发");
        assert_eq!(preview.active().unwrap().name, "Terminal");
        preview.terminals[0].name = "restored".into();
        assert!(file.save(dir, &preview).is_err());
        assert_eq!(fs::read(dir.join(PRIMARY)).unwrap(), damaged);
        file.restore(dir, &preview).unwrap();
        assert!(file.writable());
        assert_eq!(
            WorkspaceFile::open(dir, None)
                .unwrap()
                .0
                .active()
                .unwrap()
                .name,
            "restored"
        );
        let archive = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("workspace.damaged-")
            })
            .unwrap();
        assert_eq!(fs::read(archive.path()).unwrap(), damaged);
        assert_eq!(fs::read(dir.join(BACKUP)).unwrap(), first);
    }

    #[test]
    fn missing_primary_uses_native_backup_before_legacy_and_ignores_uncommitted_tmp() {
        let scratch = Scratch::new();
        let dir = &scratch.0;
        let legacy = dir.join("old.json");
        fs::write(&legacy, serde_json::to_vec(&Workspace::default()).unwrap()).unwrap();
        let (ws, _) = scratch.seed();
        fs::remove_file(dir.join(PRIMARY)).unwrap();
        fs::write(dir.join("workspace.json.tmp"), b"{partial").unwrap();
        let (preview, mut file) = WorkspaceFile::open(dir, Some(&legacy)).unwrap();
        assert_eq!(preview.active_id, ws.active_id);
        assert!(matches!(file, WorkspaceFile::Recovery(None)));
        file.restore(dir, &preview).unwrap();
        assert_eq!(
            WorkspaceFile::open(dir, None).unwrap().0.active_id,
            ws.active_id
        );
    }

    #[test]
    fn failures_are_retryable_without_losing_the_last_committed_file() {
        let scratch = Scratch::new();
        let dir = &scratch.0;
        let (mut ws, mut file) = scratch.seed();
        let committed = fs::read(dir.join(PRIMARY)).unwrap();
        ws.font_size = 18.;
        for path in ["workspace.json.bak.tmp", "workspace.json.tmp"] {
            let block = dir.join(path);
            fs::create_dir(&block).unwrap();
            assert!(file.save(dir, &ws).is_err());
            assert_eq!(fs::read(dir.join(PRIMARY)).unwrap(), committed);
            fs::remove_dir(block).unwrap();
        }
        file.save(dir, &ws).unwrap();
        assert_eq!(WorkspaceFile::open(dir, None).unwrap().0.font_size, 18.);
        assert_eq!(fs::read(dir.join(BACKUP)).unwrap(), committed);
    }

    #[test]
    fn external_edits_and_unknown_versions_are_never_replaced() {
        let scratch = Scratch::new();
        let dir = &scratch.0;
        let (ws, mut file) = scratch.seed();
        fs::write(dir.join(PRIMARY), b"broken").unwrap();
        assert!(file.save(dir, &ws).is_err());
        let (preview, mut recovery) = WorkspaceFile::open(dir, None).unwrap();
        let future = br#"{"version":42}"#;
        fs::write(dir.join(PRIMARY), future).unwrap();
        assert!(recovery.restore(dir, &preview).is_err());
        assert!(WorkspaceFile::open(dir, None).is_err());
        assert_eq!(fs::read(dir.join(PRIMARY)).unwrap(), future);
        fs::write(dir.join(PRIMARY), b"broken").unwrap();
        fs::write(dir.join(BACKUP), b"broken").unwrap();
        assert!(WorkspaceFile::open(dir, None).is_err());
    }
}
