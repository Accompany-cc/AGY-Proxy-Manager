use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::LazyLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Target {
    pub host: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub user: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetKey {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl TargetKey {
    pub fn address(&self) -> String {
        let user = self
            .user
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        format!("{user}{}{port}", self.host)
    }

    pub fn to_target(&self) -> Target {
        Target {
            host: self.host.clone(),
            user: self.user.clone(),
            port: self.port,
        }
    }
}

impl Target {
    pub fn key(&self) -> TargetKey {
        TargetKey {
            host: self.host.to_ascii_lowercase(),
            user: self.user.clone().filter(|u| !u.is_empty()),
            port: self.port,
        }
    }
}

pub fn validate_user(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub fn validate_host(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && validate_user(s)
}

fn port(s: &str) -> Result<u16, String> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n @ 1..=65535) = s.parse::<u16>() {
            return Ok(n);
        }
    }
    Err("无效 SSH 端口".into())
}

fn merge<T: PartialEq>(field: &mut Option<T>, value: T) -> Result<(), String> {
    if field.as_ref().is_some_and(|prev| prev != &value) {
        return Err("SSH 目标身份冲突".into());
    }
    *field = Some(value);
    Ok(())
}

/// Parse a full address from `host`, `user@host`, `host:port`, `user@host:port`,
/// or `ssh://[user@]host[:port][/]`. Used for AGY history / SSH config aliases,
/// matching Beta 2 discovery formats (`user@dev:2222`, `host:port`).
pub fn parse_full(raw: &str) -> Result<Target, String> {
    if raw.is_empty() {
        return Err("SSH 地址不能为空".into());
    }
    let mut target = Target {
        host: String::new(),
        user: None,
        port: None,
    };
    let mut address = raw.strip_prefix("ssh://").unwrap_or(raw);
    if let Some(stripped) = address.strip_suffix('/') {
        address = stripped;
    }
    if let Some((u, h)) = address.split_once('@') {
        if !validate_user(u) {
            return Err("无效 SSH 用户".into());
        }
        target.user = Some(u.to_owned());
        address = h;
    }
    if let Some((h, p)) = address.split_once(':') {
        if p.is_empty() || p.len() > 5 {
            return Err("无效 SSH 地址".into());
        }
        target.port = Some(port(p)?);
        address = h;
    }
    if !validate_host(address) {
        return Err("请使用 SSH 别名、IPv4 或主机名，IPv6 请使用 SSH 别名".into());
    }
    target.host = address.to_ascii_lowercase();
    Ok(target)
}

/// Parse a destination argument for a real SSH command. Unlike discovery/history
/// entries, a bare `host:port` or `host/` is ambiguous and must be rejected.
pub fn parse_address(raw: &str) -> Result<Target, String> {
    if raw.is_empty() {
        return Err("SSH 地址不能为空".into());
    }
    if !raw.starts_with("ssh://") && (raw.contains(':') || raw.contains('/')) {
        return Err("请使用 SSH 别名、-p 端口或 ssh:// 地址".into());
    }
    parse_full(raw)
}

/// Compare a `-F` value against the default OpenSSH config path.
/// Only documented separator equivalents and Windows drive-letter case are
/// accepted; directory and file names stay case-sensitive, and no alternate,
/// relative, redundant-separator or `.`/`..` path can match.
fn same_default_ssh_config(candidate: &str, default: &str) -> bool {
    let (candidate_drive, candidate_body) = split_drive(candidate);
    let (default_drive, default_body) = split_drive(default);
    if candidate_drive != default_drive {
        return false;
    }
    if candidate_drive.is_some() {
        candidate_body.replace('\\', "/") == default_body.replace('\\', "/")
    } else {
        candidate_body == default_body
    }
}

fn split_drive(path: &str) -> (Option<char>, &str) {
    let bytes = path.as_bytes();
    if bytes.get(1) == Some(&b':')
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && matches!(bytes.get(2), Some(b'/' | b'\\'))
    {
        return (Some(bytes[0].to_ascii_uppercase() as char), &path[2..]);
    }
    (None, path)
}

const TRANSPORT: &str = "BatchMode ConnectTimeout ConnectionAttempts ControlMaster ControlPersist ExitOnForwardFailure ForwardAgent ForwardX11 ForwardX11Trusted LogLevel PermitLocalCommand RemoteCommand RequestTTY ServerAliveCountMax ServerAliveInterval StdinNull TCPKeepAlive UpdateHostKeys ClearAllForwardings StreamLocalBindUnlink StrictHostKeyChecking ForkAfterAuthentication NumberOfPasswordPrompts PasswordAuthentication KbdInteractiveAuthentication PreferredAuthentications Compression SetEnv SendEnv LocalForward DynamicForward RemoteForward";

/// Return `None` only for OpenSSH local queries (`-V`, `-Q`, `-G`). Stop parsing at the first command word.
pub fn parse(args: &[String]) -> Result<Option<Target>, String> {
    static SETTING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A[ \t]*([a-zA-Z0-9]+)(?:[ \t]*=[ \t]*|[ \t]+)([^\r\n]+)\z").unwrap()
    });
    let mut target = Target {
        host: String::new(),
        user: None,
        port: None,
    };
    let mut options = true;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if !options || !arg.starts_with('-') || arg == "-" {
            if !target.host.is_empty() {
                break;
            }
            let parsed = parse_address(arg)?;
            if let Some(u) = parsed.user {
                merge(&mut target.user, u)?;
            }
            if let Some(p) = parsed.port {
                merge(&mut target.port, p)?;
            }
            target.host = parsed.host;
            continue;
        }
        for (index, mut opt) in arg.char_indices().skip(1) {
            if "VQG".contains(opt) {
                return Ok(None);
            }
            if "46AaCfKkMNnqsTtvXxYy".contains(opt) {
                continue;
            }
            if !"oFplDLRSEW".contains(opt) {
                return Err("未支持的 SSH 选项".into());
            }
            let mut value = &arg[index + 1..];
            if value.is_empty() {
                value = iter.next().ok_or("SSH 选项缺少参数")?;
            }
            if value == "--" {
                return Err("SSH 选项结束位置不明确".into());
            }
            if opt == 'o' {
                let parts = SETTING.captures(value).ok_or("无法解析 SSH 选项")?;
                let key = &parts[1];
                opt = match key.to_ascii_lowercase().as_str() {
                    "user" => 'l',
                    "port" => 'p',
                    "controlpath" => 'S',
                    _ if TRANSPORT
                        .split_ascii_whitespace()
                        .any(|k| k.eq_ignore_ascii_case(key)) =>
                    {
                        'o'
                    }
                    _ => return Err("未知 SSH 覆盖选项".into()),
                };
                value = parts.get(2).unwrap().as_str();
            }
            match opt {
                'l' if !validate_user(value) => return Err("无效 SSH 用户".into()),
                'l' => merge(&mut target.user, value.to_owned())?,
                'p' => merge(&mut target.port, port(value)?)?,
                'S' if value != "none" => return Err("禁止复用未知控制连接".into()),
                'F' => {
                    let path = std::env::home_dir()
                        .ok_or("找不到用户目录")?
                        .join(".ssh")
                        .join("config");
                    if !path
                        .to_str()
                        .is_some_and(|default| same_default_ssh_config(value, default))
                    {
                        return Err("仅支持默认 SSH 配置".into());
                    }
                }
                _ => (),
            }
            break;
        }
    }
    if target.host.is_empty() {
        return Err("没有找到 SSH 目标".into());
    }
    Ok(Some(target))
}

/// Strictly decode one complete named-pipe request frame (including its trailing LF).
/// The frame must be at most 2048 bytes, valid UTF-8 JSON with exactly one trailing
/// LF, and a single object with exactly one PascalCase `Host`, `User`, and `Port`
/// field. `User` and `Port` may be `null` but must be present; `Host` is required.
/// Decoded values are validated without trimming or case folding, so ambiguous or
/// contradictory identities are rejected instead of being silently normalized.
pub fn decode_pipe_target(frame: &[u8]) -> Result<Target, String> {
    const MAX_FRAME: usize = 2048;
    if frame.len() > MAX_FRAME {
        return Err("管道请求超过 2048 字节上限".into());
    }
    let body = frame
        .strip_suffix(b"\n")
        .ok_or("管道请求缺少 LF 帧结束符")?;
    let text = std::str::from_utf8(body).map_err(|_| "管道请求不是有效 UTF-8")?;
    if text.contains(['\r', '\n']) {
        return Err("管道请求只能以单个 LF 结束".into());
    }
    if !text.trim_start().starts_with('{') {
        return Err("管道请求不是 JSON 对象".into());
    }
    let target: Target = serde_json::from_str(text)
        .map_err(|_| "管道请求不是仅含 Host、User、Port 的有效 JSON 对象")?;
    if !validate_host(&target.host)
        || target.user.as_deref().is_some_and(|u| !validate_user(u))
        || target.port == Some(0)
    {
        return Err("管道请求身份字段无效".into());
    }
    Ok(target)
}

pub fn parse_agy_recent(json: &str) -> Vec<Target> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(obj) = root.as_object() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for key in ["ssh.recentConnections", "ssh.recentHosts"] {
        let Some(field) = obj.get(key) else {
            continue;
        };
        let owned_rows;
        let rows = if let Some(s) = field.as_str() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else {
                continue;
            };
            owned_rows = v;
            &owned_rows
        } else {
            field
        };
        let Some(arr) = rows.as_array() else {
            continue;
        };
        for item in arr {
            let candidate = if let Some(map) = item.as_object() {
                map.get("host").and_then(|v| v.as_str())
            } else {
                item.as_str()
            };
            let Some(addr) = candidate else {
                continue;
            };
            if let Ok(target) = parse_full(addr) {
                if seen.insert(target.key()) {
                    out.push(target);
                }
            }
        }
    }
    out
}

pub fn parse_ssh_config_aliases(text: &str) -> Vec<Target> {
    static HOST_LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*Host[=\s]+([^#]+)").unwrap());
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(cap) = HOST_LINE.captures(line) else {
            continue;
        };
        for token in cap[1].split_whitespace() {
            let cleaned = token.trim_matches('"');
            if let Ok(target) = parse_full(cleaned) {
                if seen.insert(target.key()) {
                    out.push(target);
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredTarget {
    pub key: TargetKey,
    pub address: String,
    pub source: String,
}

#[cfg(windows)]
pub fn discover_local_targets(
    app_data_dir: Option<&std::path::Path>,
) -> (Vec<DiscoveredTarget>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    let mut items = Vec::new();

    if let Some(app_data) = app_data_dir {
        let storage = app_data.join("Antigravity").join("app_storage.json");
        if storage.is_file() {
            match std::fs::read_to_string(&storage) {
                Ok(text) => {
                    for target in parse_agy_recent(&text) {
                        let key = target.key();
                        if seen.insert(key.clone()) {
                            items.push(DiscoveredTarget {
                                address: key.address(),
                                key,
                                source: "AGY 最近".into(),
                            });
                        }
                    }
                }
                Err(_) => warnings.push("无法读取 AGY 最近主机，不影响按需连接。".into()),
            }
        }
    }

    if let Some(home) = std::env::home_dir() {
        let ssh_cfg = home.join(".ssh").join("config");
        if ssh_cfg.is_file() {
            match std::fs::read_to_string(&ssh_cfg) {
                Ok(text) => {
                    for target in parse_ssh_config_aliases(&text) {
                        let key = target.key();
                        if seen.insert(key.clone()) {
                            items.push(DiscoveredTarget {
                                address: key.address(),
                                key,
                                source: "SSH 配置".into(),
                            });
                        }
                    }
                }
                Err(_) => warnings.push("无法列出 SSH 别名，不影响按需连接。".into()),
            }
        }
    }

    (items, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(args: &[&str]) -> Result<Option<Target>, String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn identity_matrix() {
        let alias = Target {
            host: "dev-alias".into(),
            user: None,
            port: None,
        };
        let explicit = Target {
            user: Some("Case".into()),
            port: Some(2222),
            ..alias.clone()
        };
        for row in [
            &["Dev-Alias"][..],
            &["-S", "none", "dev-alias", "-oControlPath=none"],
            &["--", "dev-alias", "-p2222", "-G"],
            &["dev-alias", "--", "-lCase", "-G"],
            &[
                "dev-alias",
                "sh",
                "-s",
                "-p2222",
                "-lCase",
                "-G",
                "-oHostName=other",
            ],
            &["dev-alias", "-", "-p2222"],
        ] {
            assert_eq!(check(row).unwrap().unwrap(), alias, "{row:?}");
        }
        for row in [
            &["Dev-Alias", "-p", "2222", "-lCase"][..],
            &["-l", "Case", "dev-alias", "-Tp2222", "sh", "-p99"],
            &["dev-alias", "-o", "User = Case", "-oPort=2222"],
            &["-oUSER=Case", "dev-alias", "-o", "port 2222"],
            &["ssh://Case@dev-alias:2222/", "-p2222", "-lCase"],
            &["-p2222", "--", "Case@dev-alias", "-lother", "-p99"],
        ] {
            assert_eq!(check(row).unwrap().unwrap(), explicit, "{row:?}");
        }
        assert_eq!(
            check(&["dev-alias", "-p2222", "--", "-lCase"])
                .unwrap()
                .unwrap(),
            Target {
                port: Some(2222),
                ..alias.clone()
            }
        );
        let cfg = std::env::home_dir().unwrap().join(".ssh/config");
        assert_eq!(
            check(&["-F", cfg.to_str().unwrap(), "dev-alias"])
                .unwrap()
                .unwrap(),
            alias
        );
        for row in [
            &["-V"][..],
            &["-Q", "key"],
            &["dev-alias", "-G"],
            &["-G", "localhost"],
        ] {
            assert_eq!(check(row).unwrap(), None);
        }
        assert_eq!(
            serde_json::to_string(&alias).unwrap(),
            r#"{"Host":"dev-alias","User":null,"Port":null}"#
        );
    }

    #[test]
    fn reject_ambiguous_identity() {
        for row in [
            &["Case@dev-alias", "-lother"][..],
            &["-lCase", "dev-alias", "-oUser=other"],
            &["-p2222", "dev-alias", "-p3333"],
            &["dev-alias", "-oPort=2222", "-p3333"],
            &["ssh://dev-alias:2222", "-p3333"],
            &["dev-alias:2222"],
            &["dev-alias/"],
            &["dev-alias", "-p"],
            &["dev-alias", "-l", ""],
            &["dev-alias", "-p0"],
            &["dev-alias", "-oUser==Case"],
            &["dev-alias", "-o", "User Case other"],
            &["dev-alias", "-oHostName=other"],
            &["dev-alias", "-Jjump"],
            &["dev-alias", "-F", "other"],
            &["dev-alias", "-S", "other"],
            &["dev-alias", "-oControlPath=other"],
            &["--", "-oBad"],
            &["xx;bad"],
            &["-p", "65536", "test"],
            &["-o", "HostName=other", "test"],
            &[],
        ] {
            assert!(check(row).is_err(), "{row:?}");
        }
    }

    #[test]
    fn identity_key_and_discovery() {
        let a = Target {
            host: "Dev".into(),
            user: Some("alice".into()),
            port: None,
        };
        let b = Target {
            host: "dev".into(),
            user: Some("alice".into()),
            port: Some(22),
        };
        assert_ne!(a.key(), b.key());
        assert_eq!(
            parse_agy_recent(
                r#"{"ssh.recentConnections":"[{\"host\":\"user@dev\"}]","ssh.recentHosts":["user@DEV","dev2","-invalid","ssh://bob@box:2222"]}"#
            )
            .into_iter()
            .map(|t| t.key().address())
            .collect::<Vec<_>>(),
            vec!["user@dev", "dev2", "bob@box:2222"]
        );
        assert_eq!(
            parse_ssh_config_aliases(
                "# comment\nHost * !bad\nHost dev-a \"dev-b\" *.wild\n  HostName 10.0.0.1\nHost=lab\n"
            )
            .into_iter()
            .map(|t| t.host)
            .collect::<Vec<_>>(),
            vec!["dev-a", "dev-b", "lab"]
        );
        assert_eq!(
            parse_agy_recent(
                r#"{"ssh.recentHosts":["user@dev:2222","host:2200","ssh://bob@box:2222/","user@DEV:2222","host:","host:0","host:65536","-bad"]}"#
            )
            .into_iter()
            .map(|t| t.key().address())
            .collect::<Vec<_>>(),
            vec!["user@dev:2222", "host:2200", "bob@box:2222"]
        );
        assert_eq!(
            parse_full("user@dev:2222").unwrap(),
            Target {
                host: "dev".into(),
                user: Some("user".into()),
                port: Some(2222),
            }
        );
        assert_eq!(
            parse_full("dev:2222").unwrap(),
            Target {
                host: "dev".into(),
                user: None,
                port: Some(2222),
            }
        );
        // Real SSH command lines must still reject ambiguous bare host:port forms.
        for row in [
            &["user@dev:2222"][..],
            &["host:2222"],
            &["dev:2222"],
            &["user@dev:2222", "-p", "2222"],
        ] {
            assert!(check(row).is_err(), "{row:?}");
        }
    }

    #[test]
    fn pipe_target_decode_strict() {
        assert_eq!(
            decode_pipe_target(b"{\"Host\":\"dev-alias\",\"User\":null,\"Port\":null}\n").unwrap(),
            Target {
                host: "dev-alias".into(),
                user: None,
                port: None,
            }
        );
        assert_eq!(
            decode_pipe_target(b"{\"Host\":\"Dev-Alias\",\"User\":\"Case_1-a.b\",\"Port\":2222}\n")
                .unwrap(),
            Target {
                host: "Dev-Alias".into(),
                user: Some("Case_1-a.b".into()),
                port: Some(2222),
            }
        );
        assert_eq!(
            decode_pipe_target(b"{ \"Port\": 22, \"User\": \"alice\", \"Host\": \"127.0.0.1\" }\n")
                .unwrap(),
            Target {
                host: "127.0.0.1".into(),
                user: Some("alice".into()),
                port: Some(22),
            }
        );
        assert_eq!(
            decode_pipe_target(b"{\"Host\":\"dev\",\"User\":\"al\\u0069ce\",\"Port\":null}\n")
                .unwrap(),
            Target {
                host: "dev".into(),
                user: Some("alice".into()),
                port: None,
            }
        );

        for frame in [
            // Framing / size / encoding
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}".as_slice(),
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\r\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\n\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\n{\"Host\":\"x\",\"User\":null,\"Port\":null}\n",
            b"\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\n\0",
            b"{\"Host\":\"dev\x00\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\xff\n",
            b"\xef\xbb\xbf{\"Host\":\"dev\",\"User\":null,\"Port\":null}\n",
            &[b'{'; 2048],
            &[b'{'; 2049],
            // Shape / unknown / missing / duplicate / case-wrong fields
            b"[]\n",
            b"null\n",
            b"{\"Host\":\"dev\",\"User\":null}\n",
            b"{\"Host\":\"dev\",\"Port\":null}\n",
            b"{\"User\":null,\"Port\":null}\n",
            b"{}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null,\"Extra\":1}\n",
            b"{\"host\":\"dev\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null,\"host\":\"other\"}\n",
            b"{\"Host\":\"dev\",\"Host\":\"dev\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":null,\"Port\":22}\n",
            // Invalid Host values (no silent trimming or normalization)
            b"{\"Host\":\"\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\" dev\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev \",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev/alias\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"dev:22\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"user@dev\",\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\".dev\",\"User\":null,\"Port\":null}\n",
            "{\"Host\":\"中文\",\"User\":null,\"Port\":null}\n".as_bytes(),
            b"{\"Host\":null,\"User\":null,\"Port\":null}\n",
            b"{\"Host\":\"-dev\",\"User\":null,\"Port\":null}\n",
            // Invalid User values
            b"{\"Host\":\"dev\",\"User\":\"\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":\" alice\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":\"alice\",\"Port\":2222,\"User\":\"bob\"}\n",
            b"{\"Host\":\"dev\",\"User\":\"al@ice\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":\"al/ice\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":\"al:ice\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":\"-alice\",\"Port\":null}\n",
            b"{\"Host\":\"dev\",\"User\":12,\"Port\":null}\n",
            // Invalid Port values
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":0}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":65536}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":-1}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":\"22\"}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":22.5}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":true}\n",
            b"{\"Host\":\"dev\",\"User\":null,\"Port\":1e2}\n",
        ] {
            assert!(
                decode_pipe_target(frame).is_err(),
                "frame should be rejected: {:?}",
                String::from_utf8_lossy(frame)
            );
        }
    }

    #[test]
    fn default_ssh_config_is_only_default() {
        for (candidate, default) in [
            (r"C:\Users\me\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\me\.ssh\config", r"C:/Users/me/.ssh/config"),
            (r"c:/Users/me/.ssh/config", r"C:\Users\me\.ssh\config"),
            ("/home/me/.ssh/config", "/home/me/.ssh/config"),
        ] {
            assert!(
                same_default_ssh_config(candidate, default),
                "{candidate} vs {default}"
            );
        }
        for (candidate, default) in [
            (r"C:\Users\me\.ssh\config", r"C:\Users\other\.ssh\config"),
            (r"C:\Users\other\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\ME\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"C:\USERS\me\.SSH\CONFIG", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\me\.ssh\config.bak", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\me\.ssh\other\config", r"C:\Users\me\.ssh\config"),
            (
                r"C:\Users\me\.ssh\config\..\config",
                r"C:\Users\me\.ssh\config",
            ),
            (r"C:\Users\me\.ssh\.\config", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\me\.ssh\\config", r"C:\Users\me\.ssh\config"),
            (r"C:\Users\me\.ssh\config\", r"C:\Users\me\.ssh\config"),
            (r"Users\me\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"..\me\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"\\?\C:\Users\me\.ssh\config", r"C:\Users\me\.ssh\config"),
            (r"\\server\share\.ssh\config", r"C:\Users\me\.ssh\config"),
            ("/home/me/.ssh/../.ssh/config", "/home/me/.ssh/config"),
            ("/home/me//.ssh/config", "/home/me/.ssh/config"),
            ("/home/me/.ssh/config/", "/home/me/.ssh/config"),
            ("/home/me/.ssh/CONFIG", "/home/me/.ssh/config"),
            ("/home/other/.ssh/config", "/home/me/.ssh/config"),
            ("~/.ssh/config", "/home/me/.ssh/config"),
            (".ssh/config", "/home/me/.ssh/config"),
            ("", "/home/me/.ssh/config"),
            ("C:/Users/me/.ssh/config", "/home/me/.ssh/config"),
        ] {
            assert!(
                !same_default_ssh_config(candidate, default),
                "{candidate} vs {default}"
            );
        }
        let cfg = std::env::home_dir().unwrap().join(".ssh").join("config");
        let cfg_text = cfg.to_str().unwrap();
        assert!(check(&["-F", cfg_text, "dev-alias"]).is_ok());
        if cfg_text.as_bytes().get(1) == Some(&b':') {
            let alt = cfg_text.replace('/', r"\");
            assert_eq!(
                check(&["-F", &alt, "dev-alias"]).unwrap().unwrap(),
                Target {
                    host: "dev-alias".into(),
                    user: None,
                    port: None,
                }
            );
            let traversal = format!(r"{}\..\.ssh\config", cfg_text.replace('/', r"\"));
            assert!(check(&["-F", &traversal, "dev-alias"]).is_err());
        }
        let other = cfg.with_file_name("config.bak");
        assert!(check(&["-F", other.to_str().unwrap(), "dev-alias"]).is_err());
    }
}
