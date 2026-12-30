use crate::identity::{validate_host, validate_user, TargetKey};
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const DEFAULT_REMOTE_PROXY_PORT: u16 = 17890;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Device {
    pub name: String,
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub remote_proxy_port: u16,
    /// Retained for schema interoperability only; V3 never triggers fixed preconnects.
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(remote = "Device", rename_all = "PascalCase", deny_unknown_fields)]
struct DeviceFields {
    #[serde(default)]
    name: String,
    host: String,
    user: Option<String>,
    port: Option<u16>,
    remote_proxy_port: u16,
    #[serde(default)]
    enabled: bool,
}

impl<'de> Deserialize<'de> for Device {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DeviceVisitor;
        impl<'de> Visitor<'de> for DeviceVisitor {
            type Value = Device;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON object with PascalCase device fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                DeviceFields::deserialize(MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(DeviceVisitor)
    }
}

impl Device {
    pub fn normalized_user(&self) -> Option<String> {
        self.user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
    }

    pub fn key(&self) -> TargetKey {
        TargetKey {
            host: self.host.trim().to_ascii_lowercase(),
            user: self.normalized_user(),
            port: self.port,
        }
    }

    pub fn normalized(&self) -> Self {
        Self {
            name: self.name.trim().to_owned(),
            host: self.host.trim().to_owned(),
            user: self.normalized_user(),
            port: self.port,
            remote_proxy_port: self.remote_proxy_port,
            enabled: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Settings {
    pub mode: String,
    pub proxy_port: u16,
    pub health_minutes: u8,
    pub app_path: String,
    pub hosts: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(remote = "Settings", rename_all = "PascalCase", deny_unknown_fields)]
struct SettingsFields {
    mode: String,
    proxy_port: u16,
    health_minutes: u8,
    #[serde(default)]
    app_path: String,
    hosts: Vec<Device>,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SettingsVisitor;
        impl<'de> Visitor<'de> for SettingsVisitor {
            type Value = Settings;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON object with PascalCase settings fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                SettingsFields::deserialize(MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(SettingsVisitor)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: "SMART".into(),
            proxy_port: 0,
            health_minutes: 5,
            app_path: String::new(),
            hosts: vec![],
        }
    }
}

pub fn is_valid_app_path(raw: &str) -> bool {
    if raw.is_empty() {
        return true;
    }
    let bytes = raw.as_bytes();
    let windows_abs = (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || raw.starts_with(r"\\");
    let native_abs = Path::new(raw).is_absolute();
    if !windows_abs && !native_abs {
        return false;
    }
    let leaf = raw.rsplit(['\\', '/']).next().unwrap_or("");
    leaf.eq_ignore_ascii_case("Antigravity.exe")
}

fn validate_devices(hosts: &[Device]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for d in hosts {
        let host = d.host.trim();
        let name = d.name.trim();
        let user = d.normalized_user();
        if name.encode_utf16().count() > 60
            || name.chars().any(char::is_control)
            || !validate_host(host)
            || user.as_deref().is_some_and(|u| !validate_user(u))
            || d.port == Some(0)
            || d.remote_proxy_port == 0
        {
            return Err("请检查设备名、SSH 主机、用户及端口".into());
        }
        if !seen.insert(d.key()) {
            return Err("存在重复的 Host / User / Port 设备预设".into());
        }
    }
    Ok(())
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.mode.as_str(), "SMART" | "LOCAL") || !matches!(self.health_minutes, 1 | 5)
        {
            return Err("无效模式或检查间隔（仅支持 SMART / LOCAL 与 1 / 5 分钟）".into());
        }
        if !is_valid_app_path(&self.app_path) {
            return Err("请选择 Antigravity.exe 的绝对路径".into());
        }
        validate_devices(&self.hosts)
    }

    pub fn normalized(&self) -> Self {
        Self {
            mode: self.mode.clone(),
            proxy_port: self.proxy_port,
            health_minutes: self.health_minutes,
            app_path: self.app_path.trim().to_owned(),
            hosts: self.hosts.iter().map(Device::normalized).collect(),
        }
    }

    /// Resolution priority: exact (Host, User, Port) -> generic alias (Host, None, None) -> 17890.
    pub fn resolve_remote_port(&self, key: &TargetKey) -> u16 {
        if let Some(exact) = self.hosts.iter().find(|d| d.key() == *key) {
            return exact.remote_proxy_port;
        }
        if let Some(fallback) = self.hosts.iter().find(|d| {
            d.host.trim().eq_ignore_ascii_case(&key.host)
                && d.normalized_user().is_none()
                && d.port.is_none()
        }) {
            return fallback.remote_proxy_port;
        }
        DEFAULT_REMOTE_PROXY_PORT
    }

    pub fn upsert_preset(
        &self,
        original_key: Option<&TargetKey>,
        next: Device,
    ) -> Result<Self, String> {
        let mut updated = self.normalized();
        let next = next.normalized();
        match original_key {
            Some(old) => {
                let pos = updated
                    .hosts
                    .iter()
                    .position(|d| d.key() == *old)
                    .ok_or("找不到要编辑的设备预设")?;
                updated.hosts[pos] = next;
            }
            None => updated.hosts.push(next),
        }
        updated.validate()?;
        Ok(updated)
    }

    pub fn remove_preset(&self, key: &TargetKey) -> Result<Self, String> {
        let mut updated = self.normalized();
        let before = updated.hosts.len();
        updated.hosts.retain(|d| d.key() != *key);
        if updated.hosts.len() == before {
            return Err("找不到要移除的设备预设".into());
        }
        updated.validate()?;
        Ok(updated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LegacySettings {
    pub mode: String,
    pub proxy_port: u16,
    pub health_minutes: u8,
    pub app_path: String,
    pub hosts: Vec<Device>,
}

impl Default for LegacySettings {
    fn default() -> Self {
        Self {
            mode: "AUTO".into(),
            proxy_port: 0,
            health_minutes: 5,
            app_path: String::new(),
            hosts: vec![],
        }
    }
}

fn find_ci<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<Option<&'a Value>, String> {
    let mut found: Option<&Value> = None;
    for (key, value) in obj {
        if key.eq_ignore_ascii_case(field) {
            if found.is_some() {
                return Err(format!("旧版配置包含重复字段：{field}"));
            }
            found = Some(value);
        }
    }
    Ok(found)
}

fn strict_port(value: &Value, allow_zero: bool) -> Option<u16> {
    let raw = value.as_u64()?;
    if raw > u64::from(u16::MAX) {
        return None;
    }
    let port = raw as u16;
    if !allow_zero && port == 0 {
        return None;
    }
    Some(port)
}

impl LegacySettings {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "旧版配置文件损坏或格式不是有效的 Beta 2 JSON".to_owned())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let value: Value = serde_json::from_str(text)
            .map_err(|_| "旧版配置文件损坏或格式不是有效的 Beta 2 JSON".to_owned())?;
        let obj = value
            .as_object()
            .ok_or_else(|| "旧版配置不是 JSON 对象，无法确认是 Beta 2 配置".to_owned())?;

        let hosts_value = find_ci(obj, "Hosts")?
            .ok_or_else(|| "旧版配置缺少 Hosts 字段，无法确认是 Beta 2 配置".to_owned())?;
        let hosts_array = hosts_value
            .as_array()
            .ok_or_else(|| "旧版配置 Hosts 字段不是数组".to_owned())?;
        let mut hosts = Vec::with_capacity(hosts_array.len());
        for item in hosts_array {
            let hobj = item
                .as_object()
                .ok_or_else(|| "旧版配置 Hosts 项不是对象".to_owned())?;

            let host = match find_ci(hobj, "Host")? {
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err("旧版配置设备 Host 字段类型无效".into()),
                None => return Err("旧版配置设备缺少 Host 字段".into()),
            };
            let name = match find_ci(hobj, "Name")? {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err("旧版配置设备 Name 字段类型无效".into()),
            };
            let user = match find_ci(hobj, "User")? {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err("旧版配置设备 User 字段类型无效".into()),
            };
            let port = match find_ci(hobj, "Port")? {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    strict_port(v, false).ok_or_else(|| "旧版配置设备 Port 字段无效".to_owned())?,
                ),
            };
            let remote_proxy_port = match find_ci(hobj, "RemoteProxyPort")? {
                Some(v) => strict_port(v, false)
                    .ok_or_else(|| "旧版配置设备 RemoteProxyPort 字段无效".to_owned())?,
                None => return Err("旧版配置设备缺少 RemoteProxyPort 字段".into()),
            };
            let enabled = match find_ci(hobj, "Enabled")? {
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("旧版配置设备 Enabled 字段类型无效".into()),
                None => return Err("旧版配置设备缺少 Enabled 字段".into()),
            };
            hosts.push(Device {
                name,
                host,
                user,
                port,
                remote_proxy_port,
                enabled,
            });
        }

        let mode = match find_ci(obj, "Mode")? {
            None => "AUTO".to_owned(),
            Some(Value::String(s)) => s.trim().to_ascii_uppercase(),
            Some(_) => return Err("旧版配置 Mode 字段类型无效".into()),
        };
        let proxy_port = match find_ci(obj, "ProxyPort")? {
            None => 0,
            Some(v) => {
                strict_port(v, true).ok_or_else(|| "旧版配置 ProxyPort 字段无效".to_owned())?
            }
        };
        let health_minutes = match find_ci(obj, "HealthMinutes")? {
            None => 5,
            Some(v) => match v.as_u64() {
                Some(1) => 1,
                Some(5) => 5,
                _ => return Err("旧版配置 HealthMinutes 字段无效".into()),
            },
        };
        let app_path = match find_ci(obj, "AppPath")? {
            None => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(_) => return Err("旧版配置 AppPath 字段类型无效".into()),
        };

        if !matches!(mode.as_str(), "AUTO" | "REMOTE" | "LOCAL" | "SMART") {
            return Err("旧版配置字段值无效".into());
        }
        if !is_valid_app_path(&app_path) {
            return Err("旧版配置字段值无效".into());
        }
        validate_devices(&hosts)?;
        let mut legacy_hosts = HashSet::new();
        for d in &hosts {
            if !legacy_hosts.insert(d.host.trim().to_ascii_lowercase()) {
                return Err("旧版配置包含重复的 Host（Beta 2 要求主机唯一）".into());
            }
        }
        Ok(Self {
            mode,
            proxy_port,
            health_minutes,
            app_path,
            hosts,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportConflict {
    pub existing: Device,
    pub incoming: Device,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub source_mode: String,
    pub mode_compatible: bool,
    pub proxy_port: u16,
    pub health_minutes: u8,
    pub app_path: String,
    pub added: Vec<Device>,
    pub duplicates: Vec<Device>,
    pub conflicts: Vec<ImportConflict>,
    pub ignored_enabled_count: usize,
    pub preview_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub added_count: usize,
    pub duplicate_count: usize,
    pub conflict_count: usize,
    pub ignored_enabled_count: usize,
    pub applied_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportBinding {
    path: PathBuf,
    raw_bytes: Vec<u8>,
    settings: Settings,
    preview_id: u32,
}

impl ImportBinding {
    pub fn new(current: &Settings, raw_bytes: &[u8], path: &Path, preview_id: u32) -> Self {
        Self {
            path: path.to_path_buf(),
            raw_bytes: raw_bytes.to_vec(),
            settings: current.normalized(),
            preview_id,
        }
    }

    fn matches(&self, current: &Settings, raw_bytes: &[u8], path: &Path, preview_id: u32) -> bool {
        self.preview_id == preview_id
            && self.path == path
            && self.raw_bytes == raw_bytes
            && self.settings == current.normalized()
    }
}

pub fn preview_beta2_import(
    current: &Settings,
    raw_bytes: &[u8],
    preview_id: u32,
) -> Result<ImportPreview, String> {
    let legacy = LegacySettings::parse(raw_bytes)?;
    let mut added = Vec::new();
    let mut duplicates = Vec::new();
    let mut conflicts = Vec::new();
    let mut ignored_enabled_count = 0;

    for raw_dev in &legacy.hosts {
        if raw_dev.enabled {
            ignored_enabled_count += 1;
        }
        let incoming = raw_dev.normalized();
        if let Some(existing) = current.hosts.iter().find(|d| d.key() == incoming.key()) {
            let norm_existing = existing.normalized();
            if norm_existing.remote_proxy_port == incoming.remote_proxy_port
                && norm_existing.name == incoming.name
            {
                duplicates.push(incoming);
            } else {
                conflicts.push(ImportConflict {
                    existing: norm_existing,
                    incoming,
                });
            }
        } else {
            added.push(incoming);
        }
    }

    Ok(ImportPreview {
        mode_compatible: matches!(legacy.mode.as_str(), "SMART" | "LOCAL"),
        source_mode: legacy.mode,
        proxy_port: legacy.proxy_port,
        health_minutes: legacy.health_minutes,
        app_path: legacy.app_path.trim().to_owned(),
        added,
        duplicates,
        conflicts,
        ignored_enabled_count,
        preview_id,
    })
}

pub fn apply_beta2_import(
    current: &Settings,
    raw_bytes: &[u8],
    path: &Path,
    preview_id: u32,
    binding: &ImportBinding,
    import_settings: bool,
    target_mode: Option<&str>,
) -> Result<(Settings, ImportOutcome), String> {
    if !binding.matches(current, raw_bytes, path, preview_id) {
        return Err("预览已过期或所选文件/当前配置已发生变化，请重新预览后再确认导入。".into());
    }
    let preview = preview_beta2_import(current, raw_bytes, preview_id)?;
    let mut next = current.normalized();
    let mut applied_mode = None;

    if import_settings {
        let resolved_mode = if preview.mode_compatible {
            target_mode.unwrap_or(&preview.source_mode)
        } else {
            target_mode
                .ok_or("旧版模式为 AUTO/REMOTE，若导入全局设置请先显式选择 SMART 或 LOCAL")?
        };
        if !matches!(resolved_mode, "SMART" | "LOCAL") {
            return Err("导入目标模式仅支持 SMART 或 LOCAL".into());
        }
        next.mode = resolved_mode.to_owned();
        next.proxy_port = preview.proxy_port;
        next.health_minutes = preview.health_minutes;
        next.app_path = preview.app_path.clone();
        applied_mode = Some(next.mode.clone());
    }

    for item in &preview.added {
        next.hosts.push(item.clone());
    }
    next.validate()?;

    let outcome = ImportOutcome {
        added_count: preview.added.len(),
        duplicate_count: preview.duplicates.len(),
        conflict_count: preview.conflicts.len(),
        ignored_enabled_count: preview.ignored_enabled_count,
        applied_mode,
    };
    Ok((next, outcome))
}

fn decode(bytes: &[u8]) -> Result<Settings, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "配置文件损坏或不是有效的 UTF-8 JSON，未覆盖，请检查 .bak 备份".to_owned())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let data: Settings = serde_json::from_str(text)
        .map_err(|e| format!("配置文件损坏或结构无效（{e}），未覆盖，请检查 .bak 备份"))?;
    data.validate()?;
    Ok(data.normalized())
}

pub fn load(path: &Path) -> Result<Settings, String> {
    match fs::read(path) {
        Ok(bytes) => decode(&bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e.to_string()),
    }
}

fn persist_named(temp: NamedTempFile, dest: &Path) -> io::Result<()> {
    temp.persist(dest).map(|_| ()).map_err(|e| e.error)
}

pub fn save(path: &Path, data: &Settings) -> Result<(), String> {
    save_with_persist(path, data, persist_named)
}

fn save_with_persist<F>(path: &Path, data: &Settings, mut persist: F) -> Result<(), String>
where
    F: FnMut(NamedTempFile, &Path) -> io::Result<()>,
{
    let clean = data.normalized();
    clean.validate()?;
    let parent = path.parent().ok_or_else(|| "配置文件路径无效".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let bak_path = path.with_extension("json.bak");
    let existing = match fs::read(path) {
        Ok(original) => Some(original),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let bak_existing = match fs::read(&bak_path) {
        Ok(bak_bytes) => Some(bak_bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    if let Some(original) = existing.as_ref() {
        // Never rotate a backup when the current main file is corrupt or structurally invalid.
        decode(original)?;
        if let Some(ref bak_bytes) = bak_existing {
            if decode(bak_bytes).is_err() {
                return Err(
                    "现有 .bak 备份已损坏，为保护原备份未执行轮换；请先检查或移走该备份。".into(),
                );
            }
        }
    }

    let new_bytes = serde_json::to_vec_pretty(&clean).map_err(|e| e.to_string())?;
    let mut temp = NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temp.write_all(&new_bytes).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;

    if let Some(original) = existing.as_ref() {
        // Stage the backup and the previous backup rollback before touching anything on disk.
        let mut bak_temp = NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        bak_temp.write_all(original).map_err(|e| e.to_string())?;
        bak_temp.as_file().sync_all().map_err(|e| e.to_string())?;
        let old_bak_rollback = match bak_existing.as_ref() {
            Some(old_bak) => {
                let mut rb = NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
                rb.write_all(old_bak).map_err(|e| e.to_string())?;
                rb.as_file().sync_all().map_err(|e| e.to_string())?;
                Some(rb)
            }
            None => None,
        };

        // Persist the backup first. If this fails, neither main nor the previous backup changed.
        if let Err(e) = persist(bak_temp, &bak_path) {
            return Err(format!("写入 .bak 备份失败，未替换主配置：{e}"));
        }

        // Atomically replace main only after the backup is safely persisted.
        if let Err(e) = persist(temp, path) {
            // Main replacement failed and left the old main intact; restore previous backup state.
            let restore_err = if let Some(rb) = old_bak_rollback {
                persist(rb, &bak_path).err()
            } else {
                match fs::remove_file(&bak_path) {
                    Ok(()) => None,
                    Err(rem) if rem.kind() == io::ErrorKind::NotFound => None,
                    Err(rem) => Some(rem),
                }
            };
            return Err(match restore_err {
                Some(re) => format!("替换主配置失败：{e}；且 .bak 备份回滚失败：{re}"),
                None => format!("替换主配置失败，主配置保持原内容且 .bak 备份已恢复：{e}"),
            });
        }
    } else {
        persist(temp, path).map_err(|e| format!("写入主配置失败：{e}"))?;
    }
    Ok(())
}

/// Conservative personal-edition policy: an explicit remote cleanup must never run
/// concurrently with SMART session preparation, active use, or teardown (including
/// different SSH aliases that may point at the same remote host).
pub fn cleanup_blocked_by_smart(
    session_preparing: bool,
    session_active: bool,
    session_tearing_down: bool,
    session_mode: Option<&str>,
) -> bool {
    (session_preparing && session_mode != Some("LOCAL"))
        || (session_mode == Some("SMART") && (session_active || session_tearing_down))
}

/// While an explicit cleanup is running, starting a new SMART session is forbidden.
pub fn smart_start_blocked_by_cleanup(cleanup_running: usize) -> bool {
    cleanup_running > 0
}

/// LOCAL mode never prepares SSH proxies, so direct remote maintenance is forbidden.
pub fn maintenance_blocked_by_local(mode: &str) -> bool {
    mode == "LOCAL"
}

/// Warn when the locked local proxy port, availability, or source changes mid-session.
/// A same-port source change (for example Aurora -> Windows static proxy) is still a change.
pub fn proxy_session_warning(
    locked_port: u16,
    locked_source: &str,
    current_port: u16,
    current_source: &str,
    available: bool,
    status_text: &str,
) -> Option<String> {
    if available && current_port == locked_port && current_source == locked_source {
        return None;
    }
    let reason = if !available {
        "当前不可用".to_owned()
    } else if current_port != locked_port {
        format!("端口由 {locked_port} 变为 {current_port}")
    } else {
        format!("来源由「{locked_source}」变为「{current_source}」")
    };
    Some(format!(
        "本机代理已变更（{reason}；当前：{current_source}:{current_port}，{status_text}；本次会话仍锁定 {locked_source} · 127.0.0.1:{locked_port}）。请保存工作后重新启动 AGY，避免本机与远端出口不一致。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_backup_and_tuple_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut data = load(&path).unwrap();
        let original = data.clone();
        save(&path, &data).unwrap();
        let dev_a = Device {
            name: "测试 A".into(),
            host: "dev".into(),
            user: Some("alice".into()),
            port: Some(2222),
            remote_proxy_port: 17891,
            enabled: false,
        };
        let dev_b = Device {
            name: "测试 B".into(),
            host: "DEV".into(),
            user: Some("bob".into()),
            port: Some(2222),
            remote_proxy_port: 17892,
            enabled: false,
        };
        data.hosts.push(dev_a.clone());
        data.hosts.push(dev_b.clone());
        save(&path, &data).unwrap();
        assert_eq!(load(&path).unwrap(), data);
        assert_eq!(load(&path.with_extension("json.bak")).unwrap(), original);

        // Edit and remove preset by (Host, User, Port) tuple
        let edited = data
            .upsert_preset(
                Some(&dev_a.key()),
                Device {
                    remote_proxy_port: 18999,
                    ..dev_a.clone()
                },
            )
            .unwrap();
        assert_eq!(edited.hosts[0].remote_proxy_port, 18999);
        assert_eq!(edited.hosts.len(), 2);
        let removed = edited.remove_preset(&dev_a.key()).unwrap();
        assert_eq!(removed.hosts.len(), 1);
        assert_eq!(removed.hosts[0].key(), dev_b.key());

        // Same (Host, User, Port) tuple must be rejected even with case difference on Host
        let mut dup = data.clone();
        dup.hosts.push(Device {
            host: "DEV".into(),
            ..dev_a.clone()
        });
        assert!(save(&path, &dup).is_err());
        assert_eq!(load(&path).unwrap(), data);

        // Corrupted target file must never be overwritten and must not rotate the backup
        fs::write(&path, "not-json").unwrap();
        assert!(save(&path, &data).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"not-json");
        assert_eq!(load(&path.with_extension("json.bak")).unwrap(), original);
    }

    #[test]
    fn corrupted_backup_is_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let first = load(&path).unwrap();
        save(&path, &first).unwrap();
        let mut second = first.clone();
        second.mode = "LOCAL".into();
        save(&path, &second).unwrap();
        let bak = path.with_extension("json.bak");
        assert_eq!(load(&bak).unwrap(), first);

        fs::write(&bak, b"{bad").unwrap();
        let mut third = second.clone();
        third.health_minutes = 1;
        assert!(save(&path, &third).is_err());
        assert_eq!(load(&path).unwrap(), second);
        assert_eq!(fs::read(&bak).unwrap(), b"{bad");
    }

    #[test]
    fn malformed_v3_config_is_rejected_not_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let valid_lowercase = r#"{
          "mode": "SMART",
          "proxyPort": 0,
          "healthMinutes": 5,
          "appPath": "",
          "hosts": [{"Name":"x","Host":"dev","User":null,"Port":null,"RemoteProxyPort":17890,"Enabled":false}]
        }"#;
        fs::write(&path, valid_lowercase).unwrap();
        assert!(load(&path).is_err());
        assert!(decode(valid_lowercase.as_bytes()).is_err());

        let device_lowercase = r#"{
          "Mode": "SMART",
          "ProxyPort": 0,
          "HealthMinutes": 5,
          "AppPath": "",
          "Hosts": [{"Name":"x","host":"dev","User":null,"Port":null,"RemoteProxyPort":17890,"Enabled":false}]
        }"#;
        assert!(decode(device_lowercase.as_bytes()).is_err());

        let unrelated = r#"{"foo": 1}"#;
        assert!(decode(unrelated.as_bytes()).is_err());

        let missing_hosts = r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":""}"#;
        assert!(decode(missing_hosts.as_bytes()).is_err());

        // Missing optional device fields are still accepted when Host and RemoteProxyPort exist.
        let minimal_device = r#"{
          "Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"",
          "Hosts":[{"Host":"dev","RemoteProxyPort":17890}]
        }"#;
        let parsed = decode(minimal_device.as_bytes()).unwrap();
        assert_eq!(parsed.hosts.len(), 1);
        assert_eq!(parsed.hosts[0].host, "dev");
    }

    #[test]
    fn resolve_remote_port_priority() {
        let settings = Settings {
            hosts: vec![
                Device {
                    name: "通用".into(),
                    host: "dev".into(),
                    user: None,
                    port: None,
                    remote_proxy_port: 18000,
                    enabled: false,
                },
                Device {
                    name: "专用".into(),
                    host: "dev".into(),
                    user: Some("alice".into()),
                    port: Some(2222),
                    remote_proxy_port: 19000,
                    enabled: false,
                },
            ],
            ..Settings::default()
        };
        assert_eq!(
            settings.resolve_remote_port(&TargetKey {
                host: "dev".into(),
                user: Some("alice".into()),
                port: Some(2222),
            }),
            19000
        );
        assert_eq!(
            settings.resolve_remote_port(&TargetKey {
                host: "dev".into(),
                user: Some("bob".into()),
                port: Some(2222),
            }),
            18000
        );
        assert_eq!(
            settings.resolve_remote_port(&TargetKey {
                host: "other".into(),
                user: None,
                port: None,
            }),
            DEFAULT_REMOTE_PROXY_PORT
        );
    }

    #[test]
    fn beta2_import_preview_conflicts_and_incompatible_mode() {
        let current = Settings {
            mode: "SMART".into(),
            hosts: vec![
                Device {
                    name: "开发机".into(),
                    host: "dev".into(),
                    user: None,
                    port: None,
                    remote_proxy_port: 17890,
                    enabled: false,
                },
                Device {
                    name: "测试机".into(),
                    host: "lab".into(),
                    user: Some("ubuntu".into()),
                    port: Some(22),
                    remote_proxy_port: 17895,
                    enabled: false,
                },
            ],
            ..Settings::default()
        };
        let legacy_json = r#"{
          "Mode": "AUTO",
          "ProxyPort": 29291,
          "HealthMinutes": 1,
          "AppPath": "C:\\Program Files\\Antigravity\\Antigravity.exe",
          "Hosts": [
            { "Name": "开发机", "Host": "dev", "User": null, "Port": null, "RemoteProxyPort": 17890, "Enabled": true },
            { "Name": "测试机-改端口", "Host": "lab", "User": "ubuntu", "Port": 22, "RemoteProxyPort": 18888, "Enabled": true },
            { "Name": "新增节点", "Host": "gpu", "User": "ops", "Port": 2222, "RemoteProxyPort": 17900, "Enabled": true }
          ]
        }"#.as_bytes();
        let preview_of = |bytes: &[u8]| preview_beta2_import(&current, bytes, 1);
        let preview = preview_of(legacy_json).unwrap();
        assert_eq!(preview.preview_id, 1);
        assert_eq!(preview.source_mode, "AUTO");
        assert!(!preview.mode_compatible);
        assert_eq!(preview.added.len(), 1);
        assert_eq!(preview.duplicates.len(), 1);
        assert_eq!(preview.conflicts.len(), 1);
        assert_eq!(preview.ignored_enabled_count, 3);
        let src = Path::new(r"C:\old\settings.json");
        let preview_id = preview.preview_id;
        let binding = ImportBinding::new(&current, legacy_json, src, preview_id);
        let apply = |import_settings, target_mode| {
            apply_beta2_import(
                &current,
                legacy_json,
                src,
                preview_id,
                &binding,
                import_settings,
                target_mode,
            )
        };

        // Incompatible AUTO mode requires explicit target_mode when importing settings
        assert!(apply(true, None).is_err());

        // Choosing LOCAL succeeds, adds only new item, preserves conflict item, drops Enabled=true
        let (updated, outcome) = apply(true, Some("LOCAL")).unwrap();
        assert_eq!(updated.mode, "LOCAL");
        assert_eq!(updated.proxy_port, 29291);
        assert_eq!(updated.health_minutes, 1);
        assert_eq!(updated.hosts.len(), 3);
        assert_eq!(updated.hosts[1].remote_proxy_port, 17895);
        assert!(!updated.hosts[2].enabled);
        assert_eq!(outcome.added_count, 1);
        assert_eq!(outcome.conflict_count, 1);
        assert_eq!(outcome.duplicate_count, 1);

        // Corrupted legacy file fails cleanly
        assert!(preview_of(b"{bad").is_err());

        // Unrelated JSON must not parse as a default Beta2 configuration.
        assert!(preview_of(br#"{"foo":1}"#).is_err());
        assert!(preview_of(br#"{"Hosts":null}"#).is_err());
        assert!(preview_of(br#"{"Hosts":[{"Host":"dev","RemoteProxyPort":17890}]}"#).is_err());
        assert!(preview_of(
            br#"{"Hosts":[{"Host":"dev","RemoteProxyPort":17890,"Enabled":"true"}]}"#
        )
        .is_err());

        // Case-insensitive legacy keys (matching Beta2 PropertyNameCaseInsensitive = true)
        // and legal Beta2 fields such as null User/Port, empty Name and BOM.
        let mixed = format!(
            "\u{feff}{}",
            r#"{
            "mode": "local",
            "proxyport": 29295,
            "healthMinutes": 1,
            "apppath": "",
            "hosts": [{"name":"小写","host":"dev-lower","user":null,"port":null,"remoteproxyport":18001,"enabled":true}]
        }"#
        );
        let preview_mixed = preview_of(mixed.as_bytes()).unwrap();
        assert_eq!(preview_mixed.source_mode, "LOCAL");
        assert!(preview_mixed.mode_compatible);
        assert_eq!(preview_mixed.proxy_port, 29295);
        assert_eq!(preview_mixed.added.len(), 1);
        assert_eq!(preview_mixed.added[0].remote_proxy_port, 18001);
        assert_eq!(preview_mixed.ignored_enabled_count, 1);

        // Defaults for omitted optional Beta2 fields (Mode/ProxyPort/HealthMinutes/AppPath)
        let minimal = br#"{"Hosts":[{"Host":"mini","RemoteProxyPort":17890,"Enabled":false}]}"#;
        let minimal_preview = preview_of(minimal).unwrap();
        assert_eq!(minimal_preview.source_mode, "AUTO");
        assert_eq!(minimal_preview.proxy_port, 0);
        assert_eq!(minimal_preview.health_minutes, 5);
        assert_eq!(minimal_preview.app_path, "");
    }

    #[test]
    fn import_confirmation_requires_matching_preview_binding() {
        let current = Settings::default();
        let legacy_json = r#"{
          "Mode": "SMART",
          "ProxyPort": 0,
          "HealthMinutes": 5,
          "AppPath": "",
          "Hosts": [{"Name":"节点","Host":"gpu","User":"ops","Port":2222,"RemoteProxyPort":17900,"Enabled":false}]
        }"#
        .as_bytes();
        let src = Path::new(r"C:\old\settings.json");
        let preview = preview_beta2_import(&current, legacy_json, 7).unwrap();
        assert_eq!(preview.preview_id, 7);
        let binding = ImportBinding::new(&current, legacy_json, src, preview.preview_id);
        let apply =
            |current: &Settings, bytes: &[u8], path: &Path, id, binding, import_settings| {
                apply_beta2_import(current, bytes, path, id, binding, import_settings, None)
            };

        // Changed file content after preview must be rejected.
        let changed_file = r#"{
          "Mode": "SMART",
          "ProxyPort": 0,
          "HealthMinutes": 5,
          "AppPath": "",
          "Hosts": [{"Name":"节点","Host":"gpu","User":"ops","Port":2222,"RemoteProxyPort":17999,"Enabled":false}]
        }"#
        .as_bytes();
        assert!(apply(
            &current,
            changed_file,
            src,
            preview.preview_id,
            &binding,
            false
        )
        .is_err());

        // Changed current settings after preview must also be rejected.
        let mut changed_current = current.clone();
        changed_current.proxy_port = 18888;
        assert!(apply(
            &changed_current,
            legacy_json,
            src,
            preview.preview_id,
            &binding,
            false
        )
        .is_err());

        // Matching binding succeeds and adds the new device.
        let (updated, outcome) = apply(
            &current,
            legacy_json,
            src,
            preview.preview_id,
            &binding,
            true,
        )
        .unwrap();
        assert_eq!(updated.hosts.len(), 1);
        assert_eq!(outcome.added_count, 1);
        assert_eq!(updated.mode, "SMART");

        // Preview bound to one path must not confirm against another path.
        let other = Path::new(r"C:\other\settings.json");
        assert!(apply(
            &current,
            legacy_json,
            other,
            preview.preview_id,
            &binding,
            true
        )
        .is_err());
        let (_, path_outcome) = apply(
            &current,
            legacy_json,
            src,
            preview.preview_id,
            &binding,
            true,
        )
        .unwrap();
        assert_eq!(path_outcome.added_count, 1);

        // Same path, same bytes, same current settings but a newer preview ID: old UI ID is rejected.
        let newer = preview_beta2_import(&current, legacy_json, 8).unwrap();
        let newer_binding = ImportBinding::new(&current, legacy_json, src, newer.preview_id);
        assert!(apply(
            &current,
            legacy_json,
            src,
            preview.preview_id,
            &newer_binding,
            true
        )
        .is_err());
        assert!(apply(&current, legacy_json, src, newer.preview_id, &binding, true).is_err());
        assert!(apply(&current, legacy_json, src, 999, &newer_binding, true).is_err());
        assert!(apply(
            &current,
            legacy_json,
            src,
            newer.preview_id,
            &newer_binding,
            true
        )
        .is_ok());
    }

    #[test]
    fn atomic_save_persists_backup_before_main_and_rolls_back_on_persist_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let bak = path.with_extension("json.bak");
        let first = Settings::default();
        save(&path, &first).unwrap();
        let mut second = first.clone();
        second.mode = "LOCAL".into();
        save(&path, &second).unwrap();
        assert_eq!(load(&path).unwrap(), second);
        assert_eq!(load(&bak).unwrap(), first);

        // Failure while persisting the backup leaves main and old backup untouched.
        let mut third = second.clone();
        third.health_minutes = 1;
        let mut seen = Vec::new();
        let err = save_with_persist(&path, &third, |_temp, dest| {
            seen.push(dest.to_path_buf());
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected bak failure",
            ))
        })
        .unwrap_err();
        assert!(err.contains("未替换主配置"), "{err}");
        assert_eq!(seen, vec![bak.clone()]);
        assert_eq!(load(&path).unwrap(), second);
        assert_eq!(load(&bak).unwrap(), first);

        // Failure while replacing main restores previous backup and never leaves third in main.
        let mut calls = 0;
        let err = save_with_persist(&path, &third, |temp, dest| {
            calls += 1;
            if calls == 2 {
                drop(temp);
                Err(io::Error::other("injected main failure"))
            } else {
                persist_named(temp, dest)
            }
        })
        .unwrap_err();
        assert!(err.contains("替换主配置失败"), "{err}");
        assert_eq!(calls, 3);
        assert_eq!(load(&path).unwrap(), second);
        assert_eq!(load(&bak).unwrap(), first);

        // First-ever save failure does not create main.
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_path = fresh_dir.path().join("settings.json");
        assert!(save_with_persist(&fresh_path, &second, |temp, _| {
            drop(temp);
            Err(io::Error::other("injected fresh failure"))
        })
        .is_err());
        assert!(!fresh_path.exists());

        // Data is still recoverable from the backup after a simulated corruption.
        fs::write(&path, b"{corrupt").unwrap();
        assert!(load(&path).is_err());
        assert_eq!(load(&bak).unwrap(), first);
        fs::write(&path, fs::read(&bak).unwrap()).unwrap();
        assert_eq!(load(&path).unwrap(), first);
    }

    #[test]
    fn strict_v3_rejects_duplicate_missing_unknown_and_wrong_types() {
        let valid = r#"{
          "Mode":"SMART","ProxyPort":29291,"HealthMinutes":1,"AppPath":"",
          "Hosts":[{"Name":"Loopback","Host":"127.0.0.1","User":"poc","Port":2222,"RemoteProxyPort":17890,"Enabled":false}]
        }"#;
        assert!(decode(valid.as_bytes()).is_ok());

        let cases = [
            // Positional JSON arrays (serde derived struct shorthand) must never be accepted.
            r#"["SMART",0,5,"",[]]"#,
            r#"["SMART",0,5,""]"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[["name","dev",null,null,17890,false]]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[["dev",17890]]}"#,
            // duplicate keys at root and device
            r#"{"Mode":"SMART","Mode":"LOCAL","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[{"Host":"dev","Host":"dev2","RemoteProxyPort":17890}]}"#,
            // missing required root fields
            r#"{"Mode":"SMART","HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":""}"#,
            // unknown root/device fields (including wrong case)
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[],"Extra":1}"#,
            r#"{"mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[{"Host":"dev","RemoteProxyPort":17890,"Extra":1}]}"#,
            // wrong structures and nulls
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":{}}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":"dev"}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":["dev"]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":null,"Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":null}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[null]}"#,
            r#"{"Mode":"SMART","ProxyPort":"80","HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5.0,"AppPath":"","Hosts":[]}"#,
            r#"[]"#,
        ];
        for case in cases {
            assert!(decode(case.as_bytes()).is_err(), "should reject: {case}");
        }
    }

    #[test]
    fn reject_bad_values() {
        for s in [
            r#"{"Mode":"AUTO","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"REMOTE","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":2,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":65536,"HealthMinutes":5,"AppPath":"","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"C:\\other.exe","Hosts":[]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[{"Host":"-oBad","Enabled":true,"RemoteProxyPort":1}]}"#,
            r#"{"Mode":"SMART","ProxyPort":0,"HealthMinutes":5,"AppPath":"","Hosts":[{"Host":"localhost","Enabled":true,"RemoteProxyPort":0}]}"#,
        ] {
            assert!(decode(s.as_bytes()).is_err(), "{s}");
        }
    }

    #[test]
    fn continuation_fixture_without_app_path_is_valid_v3() {
        let fixture = r#"{
          "Mode":"SMART","ProxyPort":29291,"HealthMinutes":1,
          "Hosts":[{"Name":"Loopback","Host":"127.0.0.1","User":"poc","Port":2222,"Enabled":false,"RemoteProxyPort":17890}]
        }"#;
        let parsed = decode(fixture.as_bytes()).unwrap();
        assert_eq!(parsed.mode, "SMART");
        assert_eq!(parsed.app_path, "");
        assert_eq!(parsed.hosts.len(), 1);
    }

    #[test]
    fn maintenance_and_proxy_source_policy() {
        // Direction 1: SMART preparing/active/teardown blocks explicit cleanup and temp tunnel.
        for (preparing, active, teardown) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert!(cleanup_blocked_by_smart(
                preparing,
                active,
                teardown,
                Some("SMART")
            ));
            assert!(!cleanup_blocked_by_smart(
                preparing,
                active,
                teardown,
                Some("LOCAL")
            ));
        }
        assert!(cleanup_blocked_by_smart(true, false, false, None));
        assert!(!cleanup_blocked_by_smart(true, false, false, Some("LOCAL")));
        assert!(!cleanup_blocked_by_smart(
            false,
            false,
            false,
            Some("SMART")
        ));
        assert!(!cleanup_blocked_by_smart(false, false, false, None));
        // Direction 2: cleanup running blocks starting SMART (LOCAL never prepares SSH).
        assert!(smart_start_blocked_by_cleanup(1));
        assert!(!smart_start_blocked_by_cleanup(0));
        assert!(maintenance_blocked_by_local("LOCAL"));
        assert!(!maintenance_blocked_by_local("SMART"));

        assert_eq!(
            proxy_session_warning(29290, "Aurora", 29290, "Aurora", true, "HTTP 代理可用"),
            None
        );
        let same_port_source = proxy_session_warning(
            29290,
            "Aurora",
            29290,
            "Windows 静态代理",
            true,
            "HTTP 代理可用",
        )
        .unwrap();
        assert!(same_port_source.contains("来源"));
        assert!(same_port_source.contains("Aurora"));
        assert!(same_port_source.contains("Windows 静态代理"));
        let port_changed = proxy_session_warning(
            29290,
            "Aurora",
            7890,
            "Windows 静态代理",
            true,
            "HTTP 代理可用",
        )
        .unwrap();
        assert!(port_changed.contains("端口"));
        assert!(
            proxy_session_warning(29290, "Aurora", 29290, "Aurora", false, "无法连接").is_some()
        );
    }
}
