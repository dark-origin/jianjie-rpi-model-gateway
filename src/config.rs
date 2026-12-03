//! Agent 配置目录与 `models.json` 路径解析。
//!
//! 与宿主 `rpi-cli::config` 保持同一套规则，避免两侧对「全局 models.json」
//! 指向不同文件：
//! 1. 环境变量 `RPI_CODING_AGENT_DIR`（必须是绝对路径，相对路径直接拒绝）；
//! 2. 否则 `~/.rpi/agent`。

use std::path::PathBuf;

/// 覆盖 agent 配置目录的环境变量（指向 agent 目录本身，不是 `~/.rpi`）。
pub const CONFIG_DIR_ENV: &str = "RPI_CODING_AGENT_DIR";

/// 配置目录名。
const CONFIG_DIR_NAME: &str = ".rpi";

/// `models.json` 文件名。
const MODELS_FILE_NAME: &str = "models.json";

/// 路径解析错误。
#[derive(Debug)]
pub enum ConfigError {
    /// 环境变量是相对路径，宿主同样拒绝这种值。
    RelativeOverride { value: String },
    /// 取不到用户主目录且没有环境变量覆盖。
    NoHomeDir,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RelativeOverride { value } => write!(
                f,
                "{CONFIG_DIR_ENV} must be an absolute path, got {value:?}"
            ),
            Self::NoHomeDir => write!(
                f,
                "cannot locate the home directory; set {CONFIG_DIR_ENV} to an absolute path"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// 解析 agent 配置目录。
///
/// `Ok` 只表示路径可计算，目录是否存在由调用方判断（本扩展不创建目录）。
pub fn agent_dir() -> Result<PathBuf, ConfigError> {
    if let Some(value) = std::env::var_os(CONFIG_DIR_ENV) {
        let path = PathBuf::from(&value);
        if !path.is_absolute() {
            return Err(ConfigError::RelativeOverride {
                value: value.to_string_lossy().into_owned(),
            });
        }
        return Ok(path);
    }
    let home = home_dir().ok_or(ConfigError::NoHomeDir)?;
    Ok(home.join(CONFIG_DIR_NAME).join("agent"))
}

/// 解析全局 `models.json` 路径。
pub fn models_path() -> Result<PathBuf, ConfigError> {
    Ok(agent_dir()?.join(MODELS_FILE_NAME))
}

/// 取用户主目录。
///
/// 不用 `dirs` 之类的新依赖：宿主在 Windows 上认 `USERPROFILE`，在
/// Unix 上认 `HOME`，这里保持一致并额外宽容 `HOMEDRIVE`+`HOMEPATH`。
fn home_dir() -> Option<PathBuf> {
    if let Some(value) = non_empty_var("HOME") {
        return Some(PathBuf::from(value));
    }
    if let Some(value) = non_empty_var("USERPROFILE") {
        return Some(PathBuf::from(value));
    }
    let drive = non_empty_var("HOMEDRIVE")?;
    let path = non_empty_var("HOMEPATH")?;
    Some(PathBuf::from(format!("{drive}{path}")))
}

/// 读取环境变量并过滤空值（空串等同于未设置）。
fn non_empty_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量在测试进程内是共享的，涉及覆盖的用例统一串行。
    fn with_env_var<T>(value: Option<&str>, body: impl FnOnce() -> T) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os(CONFIG_DIR_ENV);
        match value {
            Some(value) => std::env::set_var(CONFIG_DIR_ENV, value),
            None => std::env::remove_var(CONFIG_DIR_ENV),
        }
        let result = body();
        match previous {
            Some(previous) => std::env::set_var(CONFIG_DIR_ENV, previous),
            None => std::env::remove_var(CONFIG_DIR_ENV),
        }
        result
    }

    /// 平台无关的绝对路径（Windows 上 `/tmp` 不是绝对路径）。
    fn absolute_test_dir() -> std::path::PathBuf {
        std::env::temp_dir().join("rpi-agent-home")
    }

    #[test]
    fn absolute_override_wins_over_home() {
        let expected = absolute_test_dir();
        let dir = with_env_var(Some(expected.to_str().expect("utf8 path")), agent_dir)
            .expect("absolute override");
        assert_eq!(dir, expected);
    }

    #[test]
    fn relative_override_is_rejected() {
        let error = with_env_var(Some("relative/agent"), agent_dir).expect_err("must reject");
        assert!(matches!(error, ConfigError::RelativeOverride { .. }));
        assert!(error.to_string().contains(CONFIG_DIR_ENV));
    }

    #[test]
    fn models_path_appends_the_file_name() {
        let dir = absolute_test_dir();
        let path = with_env_var(Some(dir.to_str().expect("utf8 path")), models_path).expect("path");
        assert_eq!(path, dir.join(MODELS_FILE_NAME));
    }

    #[test]
    fn default_path_ends_with_agent_models_json() {
        let path = with_env_var(None, agent_dir).expect("home exists in tests");
        assert!(path.ends_with("agent"));
        assert!(path.to_string_lossy().contains(CONFIG_DIR_NAME));
    }
}
