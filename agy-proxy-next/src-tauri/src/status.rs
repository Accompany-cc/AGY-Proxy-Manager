use crate::{config::Device, identity::TargetKey};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    sync::LazyLock,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCategory {
    None,
    Ssh,
    Probe,
    Env,
    Auth,
    Proxy,
    Version,
}

fn null_to_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServerSample {
    #[serde(default, deserialize_with = "null_to_default")]
    pub processes: Vec<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub installed: Vec<String>,
    pub error: Option<String>,
    pub error_kind: Option<String>,
    pub api_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    pub state: String,
    pub display_state: String,
    pub summary: String,
    pub reason: String,
    pub checked_at: String,
    pub tunnel_pid: Option<u32>,
    pub local_port: Option<u16>,
    pub server_pids: Option<String>,
    pub running_version: Option<String>,
    pub installed_versions: Option<String>,
    pub environment_state: Option<String>,
    pub session_client: Option<String>,
    pub installed_client: Option<String>,
    pub api_status: Option<String>,
    pub proxy_mismatch: bool,
    pub error_category: ErrorCategory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SemVer(u64, u64, u64);

fn parse_version(s: &str) -> Option<SemVer> {
    if !s.contains('.') {
        return None;
    }
    let mut parts = s.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer(major, minor, patch))
}

impl ServerStatus {
    pub fn simple(state: &str, reason: impl Into<String>, checked_at: impl Into<String>) -> Self {
        let error_category = match state {
            "未授权" => ErrorCategory::Auth,
            "连接异常" | "连接超时" | "已断开" | "隧道重连中" => ErrorCategory::Ssh,
            "需重连 AGY" => ErrorCategory::Env,
            "客户端较旧" => ErrorCategory::Version,
            _ => ErrorCategory::None,
        };
        Self {
            state: state.into(),
            display_state: state.into(),
            summary: if state == "等待连接" {
                "按需连接".into()
            } else {
                state.into()
            },
            reason: reason.into(),
            checked_at: checked_at.into(),
            tunnel_pid: None,
            local_port: None,
            server_pids: None,
            running_version: None,
            installed_versions: None,
            environment_state: None,
            session_client: None,
            installed_client: None,
            api_status: None,
            proxy_mismatch: false,
            error_category,
        }
    }

    pub fn is_healthy(state: &str) -> bool {
        state == "环境已验证"
    }

    pub fn is_warning(state: &str) -> bool {
        matches!(
            state,
            "需重连 AGY"
                | "等待更新"
                | "等待重启"
                | "客户端较旧"
                | "连接异常"
                | "已断开"
                | "未授权"
                | "连接超时"
                | "隧道重连中"
                | "环境未知"
                | "检测未完成"
        )
    }

    pub fn from_sample(
        sample: &ServerSample,
        session_client: Option<&str>,
        tunnel_pid: Option<u32>,
        local_port: Option<u16>,
        checked_at: impl Into<String>,
    ) -> Self {
        let checked_at = checked_at.into();
        let processes: Vec<(&str, &str, &str)> = sample
            .processes
            .iter()
            .filter_map(|row| {
                let mut parts = row.split(' ');
                let pid = parts.next()?;
                let env = parts.next()?;
                let ver = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                Some((pid, env, ver))
            })
            .collect();

        let mut installed_unique = Vec::new();
        for v in &sample.installed {
            if parse_version(v).is_some() && !installed_unique.iter().any(|x| x == v) {
                installed_unique.push(v.clone());
            }
        }

        let mut running_unique = Vec::new();
        for &(_, _, ver) in &processes {
            if !running_unique.iter().any(|x: &String| x == ver) {
                running_unique.push(ver.to_owned());
            }
        }

        let env_state = if processes.is_empty() {
            None
        } else if processes.iter().any(|&(_, env, _)| env == "MISMATCH") {
            Some("未匹配".to_owned())
        } else if processes.iter().all(|&(_, env, _)| env == "VERIFIED") {
            Some("已验证".to_owned())
        } else {
            Some("无法读取".to_owned())
        };

        let join_or_none = |items: Vec<String>| {
            if items.is_empty() {
                None
            } else {
                Some(items.join(", "))
            }
        };

        let pids = join_or_none(processes.iter().map(|&(p, _, _)| p.to_owned()).collect());
        let running = join_or_none(running_unique.clone());
        let installed = join_or_none(installed_unique.clone());
        let proxy_mismatch = env_state.as_deref() == Some("未匹配");

        let make = |state: &str, reason: &str, category: ErrorCategory| {
            let display_state = if proxy_mismatch && state != "需重连 AGY" {
                format!("{state} · 代理未匹配")
            } else {
                state.to_owned()
            };
            let summary = if state == "等待连接" {
                "按需连接".to_owned()
            } else if let Some(ref r) = running {
                format!("Server {r}")
            } else {
                checked_at.clone()
            };
            ServerStatus {
                state: state.to_owned(),
                display_state,
                summary,
                reason: reason.to_owned(),
                checked_at: checked_at.clone(),
                tunnel_pid,
                local_port,
                server_pids: pids.clone(),
                running_version: running.clone(),
                installed_versions: installed.clone(),
                environment_state: env_state.clone(),
                session_client: session_client.map(str::to_owned),
                installed_client: None,
                api_status: sample.api_status.clone(),
                proxy_mismatch,
                error_category: category,
            }
        };

        if let Some(ref err) = sample.error {
            let (state, cat) = if sample.error_kind.as_deref() == Some("Ssh") {
                ("连接异常", ErrorCategory::Ssh)
            } else {
                ("检测未完成", ErrorCategory::Probe)
            };
            return make(state, err, cat);
        }

        if tunnel_pid.is_none() {
            if !processes.is_empty() && proxy_mismatch {
                return make(
                    "需重连 AGY",
                    "SSH 可达，但本次会话没有活动代理隧道，旧 Server 未继承代理。请保存远端任务后重新连接。",
                    ErrorCategory::Env,
                );
            }
            let reason = if !processes.is_empty() {
                "SSH 可达，远端 Server 仍在运行，但本次会话没有活动代理隧道。请在 AGY 重新连接该主机。"
            } else {
                "SSH 可达，本次会话没有活动代理隧道。请在 AGY 重新连接该主机。仅刷新不会接管端口或更改远端配置。"
            };
            return make("已断开", reason, ErrorCategory::Ssh);
        }

        let desktop = session_client.and_then(parse_version);
        let installed_vers: Vec<SemVer> = installed_unique
            .iter()
            .filter_map(|v| parse_version(v))
            .collect();

        if processes.is_empty() {
            if installed_unique.is_empty() {
                return make(
                    "等待安装",
                    "隧道正常，尚未检测到 AGY Server。首次安装可能需要几分钟，请查看 AGY 的安装提示。",
                    ErrorCategory::None,
                );
            }
            if let Some(d) = desktop {
                if installed_vers.iter().any(|&v| v > d) {
                    return make(
                        "客户端较旧",
                        "远端已安装较新版本。请先检查本机 AGY 更新；管理器不会降级 Server。",
                        ErrorCategory::Version,
                    );
                }
                if installed_vers.iter().all(|&v| v < d) {
                    return make(
                        "等待更新",
                        "仅发现旧版 Server。请在 AGY 中查看升级提示；管理器保持隧道并继续检测，由 AGY 下载并启动匹配版本。",
                        ErrorCategory::Version,
                    );
                }
            }
            return make(
                "等待远端服务",
                "隧道正常，已发现 Server 文件，等待 AGY 启动或重启服务。",
                ErrorCategory::None,
            );
        }

        if running_unique.len() > 1 {
            return make(
                "版本切换中",
                "检测到多个运行版本，等待旧进程退出。若持续存在请在 AGY 中检查更新提示。",
                if proxy_mismatch {
                    ErrorCategory::Env
                } else {
                    ErrorCategory::Version
                },
            );
        }

        if let (Some(d), Some(remote)) = (desktop, parse_version(&running_unique[0])) {
            if remote < d {
                if installed_vers.contains(&d) {
                    return make(
                        "等待重启",
                        "新版已存在，旧进程仍在运行。请保存远端任务后在 AGY 中确认重启，或选择稍后处理。",
                        ErrorCategory::Version,
                    );
                }
                if installed_vers.iter().any(|&v| v > d) {
                    return make(
                        "客户端较旧",
                        "远端已有较新版本。请先检查本机 AGY 更新；管理器不会降级 Server。",
                        ErrorCategory::Version,
                    );
                }
                return make(
                    "等待更新",
                    "远端版本较旧。请在 AGY 中查看升级提示；若更新停滞，保存任务后通过 AGY 重新连接。",
                    ErrorCategory::Version,
                );
            }
            if remote > d {
                return make(
                    "客户端较旧",
                    "远端版本较新，请先检查本机 AGY 更新。管理器不会降级 Server。",
                    ErrorCategory::Version,
                );
            }
        }

        if env_state.as_deref() == Some("未匹配") {
            return make(
                "需重连 AGY",
                "请保存远端任务，执行 Stop SSH Server… 后重新连接。管理器不会自动停止服务。",
                ErrorCategory::Env,
            );
        }
        if env_state.as_deref() != Some("已验证") {
            return make(
                "环境未知",
                "隧道正常，但当前无法确认进程环境。",
                ErrorCategory::Env,
            );
        }

        let msg = if let (Some(d), Some(r)) = (desktop, parse_version(&running_unique[0])) {
            if r == d {
                "当前运行的 Server 版本与客户端一致，代理环境已匹配。"
            } else {
                "代理环境已匹配，暂时无法核对运行版本。"
            }
        } else {
            "代理环境已匹配，暂时无法核对运行版本。"
        };
        make("环境已验证", msg, ErrorCategory::None)
    }

    pub fn details_text(&self, device: &Device, proxy_source: &str) -> String {
        let addr = device.key().address();
        format!(
            "{addr}    ·    {}\n最近检测：{}\n\n\
            隧道 PID：{}\n远端代理端口：{}    本机端口：{}（来源：{}）\n\
            本机安装版本：{}\n会话启动版本：{}\n远端运行版本：{}\n远端已安装：{}\n\
            Server PID：{}\n进程代理环境：{}\n核心 API：{}（仅网络可达性，不代表模型可用）\n\n{}\n\n\
            Server 更新说明：AGY 客户端负责下载和替换远端 Server。管理器只读检查版本、保持代理隧道，不自行下载、替换或停止服务。",
            self.display_state,
            self.checked_at,
            self.tunnel_pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "无活动隧道".into()),
            device.remote_proxy_port,
            self.local_port
                .map(|p| p.to_string())
                .unwrap_or_else(|| "—".into()),
            proxy_source,
            self.installed_client.as_deref().unwrap_or("未知"),
            self.session_client.as_deref().unwrap_or("未知"),
            self.running_version.as_deref().unwrap_or("未检测到"),
            self.installed_versions.as_deref().unwrap_or("未检测到"),
            self.server_pids.as_deref().unwrap_or("—"),
            self.environment_state.as_deref().unwrap_or("未检测"),
            self.api_status.as_deref().unwrap_or("未检测"),
            self.reason
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub time: String,
    pub message: String,
}

pub fn sanitize_log_message(raw: &str) -> String {
    static SSH_DIR_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\.ssh[\\/][^\s"'<>|，；,;]*"#).unwrap());
    static SSH_KEY_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(?:[A-Za-z0-9_.~@+:/\\-]*[\\/])?(?:id_rsa|id_dsa|id_ecdsa|id_ed25519|known_hosts|authorized_keys)(?:\.[A-Za-z0-9._-]+)?\b|[A-Za-z0-9_.~@+:/\\-]*[\\/][A-Za-z0-9_.~@+-]+\.(?:pem|ppk|key|p12|pfx)\b|[A-Za-z0-9_.-]+\.(?:pem|ppk|key|p12|pfx)\b"#,
        )
        .unwrap()
    });
    static WIN_USER_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)([A-Za-z]:[\\/]+Users[\\/]+)[^\\/:*?<>|"']+"#).unwrap());
    static UNIX_USER_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(/(?:home|Users)/)[^/\s"']+"#).unwrap());
    static URL_CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^/\s:@]+(?::[^/\s@]*)?@").unwrap()
    });
    static AUTH_TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]+").unwrap());
    static KEY_VALUE_SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(["']?(?:pass(?:word|wd)?|pwd|passphrase|token|access[_-]?token|refresh[_-]?token|api[_-]?key|apikey|secret|client[_-]?secret|authorization|密码|口令|令牌)["']?\s*[:：=]\s*)("[^"]*"|'[^']*'|[^\s,;，；]+)"#,
        )
        .unwrap()
    });

    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let redacted = SSH_KEY_PATH.replace_all(&cleaned, "<SSH密钥路径已脱敏>");
    let redacted = SSH_DIR_PATH.replace_all(&redacted, "<SSH密钥路径已脱敏>");
    let redacted = WIN_USER_PATH.replace_all(&redacted, "${1}<用户>");
    let redacted = UNIX_USER_PATH.replace_all(&redacted, "${1}<用户>");
    let redacted = URL_CREDENTIALS.replace_all(&redacted, "${1}<凭据已脱敏>@");
    let redacted = AUTH_TOKEN.replace_all(&redacted, "${1} <凭据已脱敏>");
    let redacted = KEY_VALUE_SECRET.replace_all(&redacted, "${1}<凭据已脱敏>");
    let trimmed = redacted.trim();
    if trimmed.len() > 600 {
        let mut end = 600;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &trimmed[..end])
    } else {
        trimmed.to_owned()
    }
}

#[derive(Debug, Default)]
pub struct LogBuffer {
    entries: VecDeque<LogEntry>,
    limit: usize,
}

impl LogBuffer {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(limit.min(1024)),
            limit: limit.max(10),
        }
    }

    pub fn push(&mut self, time: impl Into<String>, message: &str) {
        let msg = sanitize_log_message(message);
        if msg.is_empty() {
            return;
        }
        if self.entries.len() >= self.limit {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            time: time.into(),
            message: msg,
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn items(&self) -> Vec<LogEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn latest(&self) -> Option<&LogEntry> {
        self.entries.back()
    }
}

#[derive(Debug, Default)]
pub struct AlertDeduplicator {
    seen: HashSet<(TargetKey, String)>,
}

impl AlertDeduplicator {
    pub fn clear(&mut self) {
        self.seen.clear();
    }

    /// Returns `Some(title)` only when a warning hasn't already been emitted for `(key, display_state)`.
    pub fn record(&mut self, key: &TargetKey, status: &ServerStatus) -> Option<&'static str> {
        if !(ServerStatus::is_warning(&status.state) || status.proxy_mismatch) {
            self.seen.retain(|(k, _)| k != key);
            return None;
        }
        if !self
            .seen
            .insert((key.clone(), status.display_state.clone()))
        {
            return None;
        }
        Some(if status.proxy_mismatch {
            "远端服务代理未匹配"
        } else {
            match status.state.as_str() {
                "需重连 AGY" => "旧服务未继承代理",
                "等待更新" | "等待重启" => "远端 AGY Server 需要升级",
                "客户端较旧" => "本机 AGY 需要更新",
                "已断开" => "SSH 代理隧道已断开",
                "未授权" => "已取消 SSH 连接",
                "连接超时" => "SSH 准备已超时",
                "隧道重连中" => "SSH 隧道正在恢复",
                _ => "SSH 代理检查异常",
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_status(
        client: &str,
        processes: &[&str],
        installed: &[&str],
        tunnel: Option<u32>,
        error: Option<&str>,
        error_kind: Option<&str>,
    ) -> ServerStatus {
        let sample = ServerSample {
            processes: processes.iter().map(|s| (*s).to_owned()).collect(),
            installed: installed.iter().map(|s| (*s).to_owned()).collect(),
            error: error.map(str::to_owned),
            error_kind: error_kind.map(str::to_owned),
            api_status: Some("OAuth 与 Code Assist 可达".into()),
        };
        ServerStatus::from_sample(
            &sample,
            Some(client),
            tunnel,
            tunnel.map(|_| 29290),
            "12:00:00",
        )
    }

    #[test]
    fn status_matrix_matches_beta2_rules() {
        let healthy = sample_status(
            "2.43.1",
            &["100 VERIFIED 2.43.1"],
            &["2.43.1"],
            Some(1),
            None,
            None,
        );
        assert_eq!(healthy.state, "环境已验证");
        assert!(ServerStatus::is_healthy(&healthy.state));
        assert_eq!(healthy.summary, "Server 2.43.1");

        assert_eq!(
            sample_status("2.43.1", &[], &["2.43.1"], Some(1), None, None).state,
            "等待远端服务"
        );
        assert_eq!(
            sample_status("2.43.1", &[], &[], Some(1), None, None).state,
            "等待安装"
        );
        assert_eq!(
            sample_status("2.43.1", &[], &["2.43.0"], Some(1), None, None).state,
            "等待更新"
        );
        assert_eq!(
            sample_status("2.43.1", &[], &["2.44.0"], Some(1), None, None).state,
            "客户端较旧"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 VERIFIED 2.43.0"],
                &["2.43.0"],
                Some(1),
                None,
                None
            )
            .state,
            "等待更新"
        );

        let restart = sample_status(
            "2.43.1",
            &["100 VERIFIED 2.43.0"],
            &["2.43.0", "2.43.1"],
            Some(1),
            None,
            None,
        );
        assert_eq!(restart.state, "等待重启");
        assert!(ServerStatus::is_warning(&restart.state));
        assert_eq!(
            restart.installed_versions.as_deref(),
            Some("2.43.0, 2.43.1")
        );

        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 VERIFIED 2.43.0"],
                &["2.43.0", "2.44.0"],
                Some(1),
                None,
                None
            )
            .state,
            "客户端较旧"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 VERIFIED 2.44.0"],
                &["2.44.0"],
                Some(1),
                None,
                None
            )
            .state,
            "客户端较旧"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 VERIFIED 2.43.0", "101 VERIFIED 2.43.1"],
                &["2.43.0", "2.43.1"],
                Some(1),
                None,
                None
            )
            .state,
            "版本切换中"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 MISMATCH 2.43.1"],
                &["2.43.1"],
                Some(1),
                None,
                None
            )
            .state,
            "需重连 AGY"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 UNREADABLE 2.43.1"],
                &["2.43.1"],
                Some(1),
                None,
                None
            )
            .state,
            "环境未知"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 VERIFIED 2.43.1"],
                &["2.43.1"],
                None,
                None,
                None
            )
            .state,
            "已断开"
        );
        assert_eq!(
            sample_status(
                "2.43.1",
                &["100 MISMATCH 2.43.1"],
                &["2.43.1"],
                None,
                None,
                None
            )
            .state,
            "需重连 AGY"
        );

        let ssh_err = sample_status(
            "2.43.1",
            &[],
            &[],
            Some(1),
            Some("主机指纹验证失败"),
            Some("Ssh"),
        );
        assert_eq!(ssh_err.state, "连接异常");
        assert_eq!(ssh_err.error_category, ErrorCategory::Ssh);

        let probe_err = sample_status(
            "2.43.1",
            &[],
            &[],
            Some(1),
            Some("未收到有效进程状态"),
            None,
        );
        assert_eq!(probe_err.state, "检测未完成");
        assert_eq!(probe_err.error_category, ErrorCategory::Probe);

        let mut mixed = sample_status(
            "2.43.1",
            &["100 MISMATCH 2.43.0", "101 VERIFIED 2.43.1"],
            &["2.43.1"],
            Some(1),
            None,
            None,
        );
        mixed.installed_client = Some("2.44.0".into());
        assert!(mixed.proxy_mismatch);
        assert!(mixed.display_state.contains("代理未匹配"));
        let details = mixed.details_text(
            &Device {
                name: "示例".into(),
                host: "example".into(),
                user: None,
                port: None,
                remote_proxy_port: 17890,
                enabled: false,
            },
            "Aurora",
        );
        assert!(details.contains("本机安装版本：2.44.0"));
        assert!(details.contains("仅网络可达性，不代表模型可用"));
    }

    #[test]
    fn log_sanitizer_redacts_personal_paths_keys_credentials_and_preserves_device_info() {
        let win = sanitize_log_message(
            r"配置文件：C:\Users\alice\AppData\Local\AGY-Proxy-Manager-V3\settings.json",
        );
        assert!(!win.contains("alice"));
        assert!(win.contains(r"C:\Users\<用户>\AppData"));
        assert!(win.contains("settings.json"));

        let unix = sanitize_log_message("读取 /home/alice/projects/demo 与 /Users/bob/.config");
        assert!(!unix.contains("alice") && !unix.contains("bob"));
        assert!(unix.contains("/home/<用户>/projects/demo"));

        let key1 = sanitize_log_message(r"使用密钥 C:\Users\alice\.ssh\id_ed25519 连接 dev");
        assert!(!key1.contains("alice") && !key1.contains("id_ed25519"));
        assert!(key1.contains("<SSH密钥路径已脱敏>"));
        assert!(key1.contains("dev"));

        let key2 =
            sanitize_log_message("IdentityFile ~/.ssh/config 与 id_rsa.pub 与 C:/keys/prod.pem");
        assert!(!key2.contains(".ssh") && !key2.contains("id_rsa") && !key2.contains("prod.pem"));

        let url = sanitize_log_message("候选 http://alice:secret@127.0.0.1:7890 被忽略");
        assert!(!url.contains("alice") && !url.contains("secret"));
        assert!(url.contains("127.0.0.1:7890"));

        let cred = sanitize_log_message(
            "Authorization: Bearer eyJhbGciOi.payload.sig password=topsecret token:abc123 api_key=\"k-999\" 令牌=xyz",
        );
        for leaked in ["eyJhbGci", "topsecret", "abc123", "k-999", "xyz"] {
            assert!(!cred.contains(leaked), "leaked {leaked}: {cred}");
        }

        let normal =
            sanitize_log_message("手动指定 · 127.0.0.1:29295；Aurora 29290；用户 alice@dev:2222；Server 2.43.1；Antigravity.exe");
        for kept in [
            "127.0.0.1:29295",
            "29290",
            "alice@dev:2222",
            "2.43.1",
            "Antigravity.exe",
        ] {
            assert!(normal.contains(kept), "lost {kept}: {normal}");
        }
    }

    #[test]
    fn log_buffer_sanitizes_and_bounds_and_alerts_dedup() {
        let mut buf = LogBuffer::new(10);
        for i in 0..12 {
            buf.push("14:00:00", &format!("line\n{i}\x07"));
        }
        assert_eq!(buf.items().len(), 10);
        assert_eq!(buf.latest().unwrap().message, "line 11");
        buf.push(
            "14:00:01",
            r"密钥 C:\Users\alice\.ssh\id_ed25519 token=secretvalue",
        );
        let latest = buf.latest().unwrap().message.clone();
        assert!(!latest.contains("alice") && !latest.contains("secretvalue"));
        assert!(!latest.contains("id_ed25519"));

        let mut dedup = AlertDeduplicator::default();
        let key = TargetKey {
            host: "dev".into(),
            user: None,
            port: None,
        };
        let warn = sample_status(
            "2.43.1",
            &["100 MISMATCH 2.43.1"],
            &["2.43.1"],
            Some(1),
            None,
            None,
        );
        assert_eq!(dedup.record(&key, &warn), Some("远端服务代理未匹配"));
        assert_eq!(dedup.record(&key, &warn), None);

        let ok = sample_status(
            "2.43.1",
            &["100 VERIFIED 2.43.1"],
            &["2.43.1"],
            Some(1),
            None,
            None,
        );
        assert_eq!(dedup.record(&key, &ok), None);
        assert_eq!(dedup.record(&key, &warn), Some("远端服务代理未匹配"));
    }
}
