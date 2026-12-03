//! Chrome 实例登记（ARCH §4.4、§5.1 `browser::instance`）：sidecar 启动 Chrome 后经 `login_state{pending, pid}` 上报，
//! Rust 以 `(port, pid, project_id, profile_dir)` 登记；应用退出 / 删除方向 / 他方向预检时**只结束已登记的 pid**。
//! CDP 端口探测与冲突处置见 `browser::cdp`（后续提交）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::util::now_iso;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserInstance {
    /// CDP 端口（设置项 `cdp.port`）。
    pub port: u16,
    /// Chrome 主进程 pid（sidecar 上报）。
    pub pid: u32,
    pub project_id: i64,
    /// Chrome `--user-data-dir`（方向工作区 `.chrome_profile`），识别归属用。
    pub profile_dir: PathBuf,
    /// 登记时刻（ISO 8601）。
    pub registered_at: String,
}

impl BrowserInstance {
    pub fn new(port: u16, pid: u32, project_id: i64, profile_dir: impl Into<PathBuf>) -> Self {
        Self { port, pid, project_id, profile_dir: profile_dir.into(), registered_at: now_iso() }
    }
}

/// 已登记实例（按端口索引；同一端口重复登记以新实例覆盖）。
#[derive(Debug, Clone, Default)]
pub struct BrowserInstances {
    inner: Arc<Mutex<BTreeMap<u16, BrowserInstance>>>,
}

impl BrowserInstances {
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记实例并返回登记后的快照。
    pub fn register(&self, inst: BrowserInstance) -> BrowserInstance {
        self.inner.lock().expect("browser instances poisoned").insert(inst.port, inst.clone());
        inst
    }

    /// 注销指定端口并返回原登记（不存在 → `None`）。
    pub fn unregister(&self, port: u16) -> Option<BrowserInstance> {
        self.inner.lock().expect("browser instances poisoned").remove(&port)
    }

    /// 注销某方向的全部实例（删除方向 / 应用退出前），返回被移除的登记（按端口升序）。
    pub fn remove_project(&self, project_id: i64) -> Vec<BrowserInstance> {
        let mut inner = self.inner.lock().expect("browser instances poisoned");
        let ports: Vec<u16> = inner.values().filter(|i| i.project_id == project_id).map(|i| i.port).collect();
        ports.into_iter().filter_map(|p| inner.remove(&p)).collect()
    }

    pub fn get(&self, port: u16) -> Option<BrowserInstance> {
        self.inner.lock().expect("browser instances poisoned").get(&port).cloned()
    }

    /// 某方向的实例（通常 0 或 1 个；按端口升序）。
    pub fn for_project(&self, project_id: i64) -> Vec<BrowserInstance> {
        self.all().into_iter().filter(|i| i.project_id == project_id).collect()
    }

    pub fn all(&self) -> Vec<BrowserInstance> {
        self.inner.lock().expect("browser instances poisoned").values().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().expect("browser instances poisoned").is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(port: u16, pid: u32, project_id: i64) -> BrowserInstance {
        BrowserInstance::new(port, pid, project_id, format!("p_{project_id}/.chrome_profile"))
    }

    #[test]
    fn register_lookup_and_replace_by_port() {
        let reg = BrowserInstances::new();
        assert!(reg.is_empty() && reg.all().is_empty());
        let a = reg.register(inst(9333, 100, 1));
        assert!(!a.registered_at.is_empty());
        assert_eq!(reg.get(9333).as_ref().map(|i| (i.pid, i.project_id)), Some((100, 1)));
        reg.register(inst(9444, 200, 2));
        assert_eq!(reg.all().iter().map(|i| i.port).collect::<Vec<_>>(), vec![9333, 9444]);
        assert_eq!(reg.for_project(2).len(), 1);
        assert!(reg.for_project(3).is_empty());

        // 同端口重复登记 → 覆盖（他方向实例接管端口时）
        reg.register(inst(9333, 300, 3));
        assert_eq!(reg.get(9333).unwrap().pid, 300);
        assert_eq!(reg.all().len(), 2);
        assert!(reg.for_project(1).is_empty());
    }

    #[test]
    fn unregister_and_remove_project() {
        let reg = BrowserInstances::new();
        reg.register(inst(9333, 100, 1));
        reg.register(inst(9444, 101, 1));
        reg.register(inst(9555, 200, 2));
        assert_eq!(reg.remove_project(1).iter().map(|i| i.port).collect::<Vec<_>>(), vec![9333, 9444]);
        assert_eq!(reg.all().iter().map(|i| i.port).collect::<Vec<_>>(), vec![9555]);
        assert!(reg.remove_project(1).is_empty());
        assert_eq!(reg.unregister(9555).unwrap().pid, 200);
        assert!(reg.unregister(9555).is_none());
        assert!(reg.is_empty());
        // 序列化形状（health / login-state 的 browser 字段）
        let v = serde_json::to_value(BrowserInstance::new(9333, 7, 1, "p_1/.chrome_profile")).unwrap();
        assert_eq!(v["port"], serde_json::json!(9333));
        assert_eq!(v["profile_dir"], serde_json::json!("p_1/.chrome_profile"));
    }
}
