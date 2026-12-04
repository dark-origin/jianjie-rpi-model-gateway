//! 测试专用支撑设施。
//!
//! 三份独立的 `TempDir` 实现（`store.rs`、`command.rs`、`tests/behavior.rs`）
//! 与三份环境变量串行锁实现（`config.rs::with_env_var`、`secret.rs::with_vars`、
//! `command.rs` 内联版本）功能完全相同，差异只在变量名与字段数量。统一到本模块，
//! 供单元测试（`#[cfg(test)]`）与集成测试（`tests/`）共用。
//!
//! 本模块**始终可用**（不带 `#[cfg(test)]`）：集成测试编译的是本 crate 的
//! 公开 API，`cfg(test)` 会让 `tests/behavior.rs` 看不到这些类型。

use std::fs;
use std::path::PathBuf;

/// 测试用临时目录；`Drop` 时递归删除。
///
/// 目录名带 tag、进程 id 与纳秒时间戳，并发测试互不冲突。
pub struct TempDir(PathBuf);

impl TempDir {
    /// 在系统临时目录下创建 `models-sync-test-{tag}-{pid}-{nanos}`。
    pub fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "models-sync-test-{tag}-{}-{}",
            std::process::id(),
            crate::utils::time_util::unix_nanos()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    /// 目录路径。
    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    /// 在目录内写入一个文件并返回其路径。
    pub fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, text).expect("write fixture");
        path
    }

    /// 在目录内写入固定名 `models.json` 并返回其路径（绝大多数用例的目标文件）。
    pub fn write_models(&self, text: &str) -> PathBuf {
        self.write("models.json", text)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 在串行锁保护下临时设置环境变量并执行 `body`，结束后恢复原值。
///
/// 环境变量是进程级全局状态，并行测试同时读写会产生竞态；所有涉及
/// `set_var` / `remove_var` 的测试都必须经过本函数。支持嵌套调用：内层退出后
/// 恢复外层设置的值，而不是进入前的值（见 [`tests`] 的断言）。嵌套重入
/// 只保存/恢复一次（最外层），内层复用外层持有的锁，避免自我死锁。
pub fn with_env_vars<T>(vars: &[(&str, &str)], body: impl FnOnce() -> T) -> T {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // 重入计数放在 thread_local：只有同线程的嵌套调用才允许复用锁，
    // 跨线程仍会被 LOCK 完全串行化。
    thread_local! {
        static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    let reentrant = DEPTH.with(|depth| {
        let current = depth.get();
        depth.set(current + 1);
        current > 0
    });

    // thread_local 的值在 body panic 时不会自动回退，用 guard 保证计数正确。
    struct DepthGuard;
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }
    let _guard = DepthGuard;

    // 抑制 unused 警告：reentrant 为 false 时才需要拿锁。
    let _external_guard = if reentrant {
        None
    } else {
        Some(LOCK.lock().unwrap_or_else(|poison| poison.into_inner()))
    };

    let previous: Vec<(String, Option<std::ffi::OsString>)> = vars
        .iter()
        .map(|(name, _)| ((*name).to_string(), std::env::var_os(name)))
        .collect();
    for (name, value) in vars {
        std::env::set_var(name, value);
    }
    let result = body();
    for (name, value) in previous {
        match value {
            Some(value) => std::env::set_var(&name, value),
            None => std::env::remove_var(&name),
        }
    }
    result
}

/// 在串行锁保护下临时移除一个环境变量并执行 `body`，结束后恢复原值。
///
/// 注意：本函数**不支持**嵌套在外层同变量的 [`with_env_vars`] 内——外层已把
/// 变量设为某值，本函数需要恢复「未设置」状态，但外层退出时会按自己的
/// 快照重新设回。若需要嵌套，外层请改用 [`with_env_vars`] 传空串。
pub fn without_env_var<T>(name: &str, body: impl FnOnce() -> T) -> T {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    let previous = std::env::var_os(name);
    std::env::remove_var(name);
    let result = body();
    match previous {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_is_created_and_removed_on_drop() {
        let path;
        {
            let dir = TempDir::new("support");
            path = dir.path().to_path_buf();
            assert!(path.is_dir());
        }
        assert!(!path.exists(), "TempDir must clean up on drop");
    }

    #[test]
    fn written_files_are_readable() {
        let dir = TempDir::new("support-write");
        let path = dir.write_models("{}");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("models.json")
        );
        assert!(std::fs::read_to_string(&path).is_ok());
    }

    #[test]
    fn with_env_vars_restores_previous_values() {
        with_env_vars(&[("UTILS_SUPPORT_VAR", "one")], || {
            assert_eq!(std::env::var("UTILS_SUPPORT_VAR").as_deref(), Ok("one"));
            with_env_vars(&[("UTILS_SUPPORT_VAR", "two")], || {
                assert_eq!(std::env::var("UTILS_SUPPORT_VAR").as_deref(), Ok("two"));
            });
            // 内层退出后恢复外层的值。
            assert_eq!(std::env::var("UTILS_SUPPORT_VAR").as_deref(), Ok("one"));
        });
        // 外层退出后恢复进入前的状态（未设置）。
        assert!(std::env::var("UTILS_SUPPORT_VAR").is_err());
    }

    #[test]
    fn without_env_var_hides_the_variable_temporarily() {
        with_env_vars(&[("UTILS_SUPPORT_VAR2", "visible")], || {
            without_env_var("UTILS_SUPPORT_VAR2", || {
                assert!(std::env::var("UTILS_SUPPORT_VAR2").is_err());
            });
            assert_eq!(
                std::env::var("UTILS_SUPPORT_VAR2").as_deref(),
                Ok("visible")
            );
        });
    }
}
