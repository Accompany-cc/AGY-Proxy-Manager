use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxySource {
    Manual,
    Aurora,
    AuroraDefault,
    WindowsStatic,
    None,
}

impl ProxySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "手动指定",
            Self::Aurora => "Aurora",
            Self::AuroraDefault => "Aurora 默认",
            Self::WindowsStatic => "Windows 静态代理",
            Self::None => "未检测到可用代理",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResolution {
    pub source: ProxySource,
    pub source_label: String,
    pub port: u16,
    pub tcp_ok: bool,
    pub http_ok: bool,
    pub available: bool,
    pub status_text: String,
    pub detail: String,
}

pub fn parse_aurora_port(bytes: &[u8]) -> Option<u16> {
    let config = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let value = config.pointer("/inbound_settings/mixed_in/listen_port")?;
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
}

fn parse_loopback_http_endpoint(raw: &str) -> Result<u16, String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Err("Windows 代理地址为空".into());
    }
    if s.contains('@') || s.chars().any(char::is_whitespace) || s.contains(['?', '#']) {
        return Err("已忽略含凭据或格式异常的 Windows 代理候选".into());
    }
    if let Some(pos) = s.find("://") {
        let scheme = &s[..pos];
        if !scheme.eq_ignore_ascii_case("http") {
            return Err("已忽略非 HTTP 协议的 Windows 代理候选".into());
        }
        s = &s[pos + 3..];
    }
    if let Some(stripped) = s.strip_suffix('/') {
        s = stripped;
    }
    if s.contains('/') {
        return Err("已忽略含路径或歧义的 Windows 代理候选".into());
    }

    let (host, port_str) = if let Some(rest) = s.strip_prefix('[') {
        let (addr, after) = rest
            .split_once("]:")
            .ok_or("已忽略格式不明确的 IPv6 代理候选（当前仅探测 IPv4 127.0.0.1）")?;
        (addr, after)
    } else {
        let (addr, p) = s.split_once(':').ok_or("Windows 静态代理缺少端口号")?;
        if p.contains(':') {
            return Err(
                "已忽略含多个冒号或未加方括号的 IPv6 代理候选（当前仅探测 IPv4 127.0.0.1）".into(),
            );
        }
        (addr, p)
    };

    if host.parse::<Ipv6Addr>().is_ok() {
        return Err(
            "Windows 静态代理配置为 IPv6 地址；当前版本仅探测 IPv4 127.0.0.1，无法确认同端口 IPv4 服务属于该代理，已忽略此候选".into(),
        );
    }
    if !host.eq_ignore_ascii_case("127.0.0.1") && !host.eq_ignore_ascii_case("localhost") {
        return Err(
            "已忽略非回环地址或不支持仅 IPv6 的 Windows 代理候选（当前仅探测 IPv4 127.0.0.1）"
                .into(),
        );
    }

    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Windows 静态代理端口无效".into());
    }
    let port = port_str
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or("Windows 静态代理端口超出范围")?;
    Ok(port)
}

/// Parse Windows `Internet Settings` static HTTP proxy.
/// Rejects PAC/WPAD-only configurations, credentials, non-loopback hosts, and SOCKS-only entries.
pub fn parse_windows_proxy_server(
    proxy_enable: u32,
    proxy_server: &str,
) -> Result<Option<u16>, String> {
    if proxy_enable != 1 {
        return Ok(None);
    }
    let trimmed = proxy_server.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains('=') {
        let mut http_candidate = None;
        for part in trimmed.split(';') {
            let entry = part.trim();
            if entry.is_empty() {
                continue;
            }
            let Some((proto, addr)) = entry.split_once('=') else {
                return Err("已忽略格式歧义的 Windows 代理配置".into());
            };
            if proto.trim().eq_ignore_ascii_case("http") {
                if http_candidate.is_some() {
                    return Err("Windows 代理存在多个 HTTP 候选".into());
                }
                http_candidate = Some(addr.trim());
            }
        }
        let Some(addr) = http_candidate else {
            return Err(
                "Windows 静态代理仅配置了 SOCKS 或非 HTTP 协议，不作为 HTTP 代理备用".into(),
            );
        };
        return parse_loopback_http_endpoint(addr).map(Some);
    }
    parse_loopback_http_endpoint(trimmed).map(Some)
}

pub fn validate_http_proxy_response(bytes: &[u8]) -> Result<u16, String> {
    if bytes.is_empty() {
        return Err("端口关闭连接，未返回 HTTP 响应（可能是纯 SOCKS 或非代理服务）".into());
    }
    let Some(line_end) = bytes.windows(2).position(|w| w == b"\r\n") else {
        if bytes.contains(&b'\n') {
            return Err("HTTP 响应状态行格式无效（必须以 CRLF 结束）".into());
        }
        if bytes.starts_with(b"HTTP/") {
            return Err("HTTP 响应状态行不完整（未收到 CRLF 结束行）".into());
        }
        return Err("端口响应不是有效的 HTTP 协议（可能是纯 SOCKS 或其他服务）".into());
    };
    let line = std::str::from_utf8(&bytes[..line_end])
        .map_err(|_| "HTTP 响应状态行不是有效的文本".to_owned())?;
    if line.is_empty() || line.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
        return Err("HTTP 响应状态行包含非法字符".into());
    }
    let rest = line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| line.strip_prefix("HTTP/1.0 "))
        .ok_or_else(|| {
            "端口响应不是合法的 HTTP/1.x 协议响应（可能是纯 SOCKS 或其他服务）".to_owned()
        })?;
    let rest_bytes = rest.as_bytes();
    if rest_bytes.len() < 4
        || !rest_bytes[..3].iter().all(|b| b.is_ascii_digit())
        || rest_bytes[3] != b' '
    {
        return Err("HTTP 响应状态行不完整或状态码格式无效".into());
    }
    let code = rest[..3]
        .parse::<u16>()
        .ok()
        .filter(|c| (100..=599).contains(c))
        .ok_or_else(|| "HTTP 响应状态码超出范围".to_owned())?;
    if (100..=199).contains(&code) {
        return Err(format!(
            "仅收到 HTTP {code} 中间响应，未收到最终的代理状态行"
        ));
    }
    match code {
        407 => Err("本机代理要求身份认证（HTTP 407），暂不支持".into()),
        405 | 501 => Err(format!(
            "端口返回 HTTP {code}（不支持 CONNECT），通常是普通 HTTP 服务而非 HTTP 代理"
        )),
        200..=299 | 400 | 403 | 408 | 429 | 500 | 502 | 503 | 504 => Ok(code),
        _ => Err(format!(
            "端口返回 HTTP {code}，不符合 HTTP 代理对 CONNECT 探测的常见响应（可能并非 HTTP 代理）"
        )),
    }
}

fn proxy_status_text(tcp_ok: bool, http_ok: bool) -> String {
    if tcp_ok && http_ok {
        "HTTP 协议响应正常（未验证转发）".into()
    } else if tcp_ok {
        "HTTP 协议校验未通过".into()
    } else {
        "无法连接".into()
    }
}

pub fn probe_http_proxy_sync(port: u16, timeout: Duration) -> (bool, bool, String) {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return (false, false, format!("127.0.0.1:{port} TCP 不可达"));
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req =
        b"CONNECT 127.0.0.1:0 HTTP/1.1\r\nHost: 127.0.0.1:0\r\nProxy-Connection: close\r\n\r\n";
    if stream.write_all(req).is_err() {
        return (true, false, "TCP 可达，但发送 HTTP 代理握手失败".into());
    }

    let deadline = Instant::now() + timeout;
    let mut response = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        if response.windows(2).any(|w| w == b"\r\n")
            || response.contains(&b'\n')
            || response.len() >= 2048
        {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return if response.is_empty() {
                (true, false, "TCP 可达，但 HTTP 代理握手超时".into())
            } else {
                (true, false, "TCP 可达，但 HTTP 响应状态行不完整".into())
            };
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                if response.is_empty() {
                    return (true, false, "TCP 可达，但 HTTP 代理握手超时".into());
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return (true, false, format!("TCP 可达，但读取 HTTP 响应失败：{e}")),
        }
    }

    match validate_http_proxy_response(&response) {
        Ok(code) => (
            true,
            true,
            format!(
                "收到本机 HTTP 协议响应（状态码 {code}）；仅验证 127.0.0.1 环回协议层，未验证实际转发、外网连通或模型 API 可用性"
            ),
        ),
        Err(reason) => (true, false, format!("TCP 可达，但{reason}")),
    }
}

pub fn resolve_with<F>(
    configured_port: u16,
    aurora_bytes: Option<&[u8]>,
    win_static: Result<Option<u16>, String>,
    mut probe: F,
) -> ProxyResolution
where
    F: FnMut(u16) -> (bool, bool, String),
{
    if configured_port != 0 {
        let (tcp_ok, http_ok, detail) = probe(configured_port);
        return ProxyResolution {
            source: ProxySource::Manual,
            source_label: ProxySource::Manual.label().into(),
            port: configured_port,
            tcp_ok,
            http_ok,
            available: tcp_ok && http_ok,
            status_text: proxy_status_text(tcp_ok, http_ok),
            detail,
        };
    }

    let (aurora_source, aurora_port) = match aurora_bytes.and_then(parse_aurora_port) {
        Some(p) => (ProxySource::Aurora, p),
        None => (ProxySource::AuroraDefault, 29290),
    };
    let (a_tcp, a_http, a_detail) = probe(aurora_port);
    if a_tcp && a_http {
        return ProxyResolution {
            source: aurora_source,
            source_label: aurora_source.label().into(),
            port: aurora_port,
            tcp_ok: true,
            http_ok: true,
            available: true,
            status_text: proxy_status_text(true, true),
            detail: a_detail,
        };
    }

    match win_static {
        Ok(Some(win_port)) => {
            let (w_tcp, w_http, w_detail) = probe(win_port);
            if w_tcp && w_http {
                return ProxyResolution {
                    source: ProxySource::WindowsStatic,
                    source_label: ProxySource::WindowsStatic.label().into(),
                    port: win_port,
                    tcp_ok: true,
                    http_ok: true,
                    available: true,
                    status_text: proxy_status_text(true, true),
                    detail: format!(
                        "{w_detail}（Aurora {aurora_port} 未通过本机协议校验，已改用系统静态代理）"
                    ),
                };
            }
            ProxyResolution {
                source: ProxySource::WindowsStatic,
                source_label: ProxySource::WindowsStatic.label().into(),
                port: win_port,
                tcp_ok: w_tcp,
                http_ok: w_http,
                available: false,
                status_text: proxy_status_text(w_tcp, w_http),
                detail: format!(
                    "Aurora {aurora_port}：{a_detail}；系统静态代理 {win_port}：{w_detail}"
                ),
            }
        }
        Ok(None) => ProxyResolution {
            source: aurora_source,
            source_label: aurora_source.label().into(),
            port: aurora_port,
            tcp_ok: a_tcp,
            http_ok: a_http,
            available: false,
            status_text: proxy_status_text(a_tcp, a_http),
            detail: format!("{a_detail}；未检测到已启用的 Windows 静态本机代理"),
        },
        Err(win_err) => ProxyResolution {
            source: aurora_source,
            source_label: aurora_source.label().into(),
            port: aurora_port,
            tcp_ok: a_tcp,
            http_ok: a_http,
            available: false,
            status_text: proxy_status_text(a_tcp, a_http),
            detail: format!("{a_detail}；{win_err}"),
        },
    }
}

#[cfg(windows)]
pub fn read_windows_static_proxy() -> Result<Option<u16>, String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let enable_name = to_wide("ProxyEnable");
    let mut enable: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            enable_name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut enable as *mut u32).cast(),
            &mut size,
        )
    };
    if status != 0 || enable != 1 {
        return Ok(None);
    }

    let server_name = to_wide("ProxyServer");
    let mut bytes = 0u32;
    let query_len = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            server_name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if query_len != 0 || bytes < 2 {
        return Ok(None);
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let query_val = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            server_name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if query_val != 0 {
        return Ok(None);
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let server = String::from_utf16_lossy(&buf[..end]);
    parse_windows_proxy_server(enable, &server)
}

#[cfg(windows)]
pub fn detect_local_proxy(configured_port: u16, aurora_path: &std::path::Path) -> ProxyResolution {
    let aurora_bytes = std::fs::read(aurora_path).ok();
    let win_static = if configured_port == 0 {
        read_windows_static_proxy()
    } else {
        Ok(None)
    };
    resolve_with(
        configured_port,
        aurora_bytes.as_deref(),
        win_static,
        |port| probe_http_proxy_sync(port, Duration::from_millis(900)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn windows_proxy_server_parsing_and_security_filters() {
        assert_eq!(
            parse_windows_proxy_server(0, "127.0.0.1:7890").unwrap(),
            None
        );
        assert_eq!(parse_windows_proxy_server(1, "").unwrap(), None);
        assert_eq!(
            parse_windows_proxy_server(1, "127.0.0.1:7890").unwrap(),
            Some(7890)
        );
        assert_eq!(
            parse_windows_proxy_server(1, "http://localhost:7897/").unwrap(),
            Some(7897)
        );
        let ipv6_only = parse_windows_proxy_server(1, "[::1]:7890").unwrap_err();
        assert!(ipv6_only.contains("IPv6"));
        assert!(ipv6_only.contains("127.0.0.1"));
        assert_eq!(
            parse_windows_proxy_server(
                1,
                "socks=127.0.0.1:7891;http=127.0.0.1:7890;https=127.0.0.1:7890"
            )
            .unwrap(),
            Some(7890)
        );

        for rejected in [
            "user:pass@127.0.0.1:7890",
            "192.168.1.10:7890",
            "0.0.0.0:7890",
            "proxy.internal:8080",
            "socks5://127.0.0.1:1080",
            "socks=127.0.0.1:1080",
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:70000",
            "127.0.0.1:7890,127.0.0.1:7891",
            "127.0.0.1:7890/pac",
            "[::1]:7890",
            "[::ffff:127.0.0.1]:7890",
            "::1:7890",
            "[::1]",
            "http://[::1]:7890/",
        ] {
            assert!(
                parse_windows_proxy_server(1, rejected).is_err(),
                "must reject {rejected}"
            );
        }
    }

    #[test]
    fn status_line_validation_rejects_ordinary_http_and_incomplete_responses() {
        for valid in [
            &b"HTTP/1.1 200 Connection Established\r\n\r\n"[..],
            &b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"[..],
            &b"HTTP/1.0 502 Bad Gateway\r\n\r\n"[..],
            &b"HTTP/1.1 400 Bad Request\r\n\r\n"[..],
            &b"HTTP/1.1 403 Forbidden\r\n\r\n"[..],
            &b"HTTP/1.1 503 Service Unavailable\r\n\r\n"[..],
            &b"HTTP/1.1 200 \r\n\r\n"[..],
        ] {
            assert!(validate_http_proxy_response(valid).is_ok(), "{valid:?}");
        }
        for invalid in [
            &b""[..],
            &b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n"[..],
            &b"HTTP/1.1 405 Method Not Allowed\r\n\r\n"[..],
            &b"HTTP/1.1 501 Not Implemented\r\n\r\n"[..],
            &b"HTTP/1.1 404 Not Found\r\n\r\n"[..],
            &b"HTTP/1.1 100 Continue\r\n\r\n"[..],
            &b"HTTP/2 200 OK\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\n"[..],
            &b"HTTP/1.1 200 OK"[..],
            &b"HTTP/1.1 200"[..],
            &b"HTTP/1.1 200OK\r\n"[..],
            &b"HTTP/1.1 20 OK\r\n"[..],
            &b"HTTP/1.1 99 OK\r\n"[..],
            &b"HTTP/1.1 2000 OK\r\n"[..],
            &b" HTTP/1.1 200 OK\r\n"[..],
            &b"SSH-2.0-OpenSSH_9.6\r\n"[..],
            &b"\x05\xff"[..],
            &b"HTTP/1.1\r\n"[..],
        ] {
            assert!(
                validate_http_proxy_response(invalid).is_err(),
                "{invalid:?}"
            );
            let err = validate_http_proxy_response(invalid).unwrap_err();
            assert!(
                !err.contains("可用"),
                "unexpected misleading message: {err}"
            );
        }
        let forbidden =
            validate_http_proxy_response(b"HTTP/1.1 405 Method Not Allowed\r\n").unwrap_err();
        assert!(forbidden.contains("405"));
        assert!(forbidden.contains("CONNECT"));
        let auth = validate_http_proxy_response(b"HTTP/1.1 407 Proxy Authentication Required\r\n")
            .unwrap_err();
        assert!(auth.contains("407"));
    }

    #[test]
    fn http_proxy_handshake_validation_against_real_sockets() {
        fn spawn_mock(reply: &'static [u8]) -> u16 {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut buf = [0u8; 256];
                    let _ = sock.read(&mut buf);
                    if !reply.is_empty() {
                        let _ = sock.write_all(reply);
                    }
                }
            });
            port
        }

        let valid = spawn_mock(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        let (tcp, http, detail) = probe_http_proxy_sync(valid, Duration::from_millis(500));
        assert!(tcp && http);
        assert!(detail.contains("仅验证"));
        assert!(detail.contains("未验证实际转发"));

        let auth = spawn_mock(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
        let (tcp, http, detail) = probe_http_proxy_sync(auth, Duration::from_millis(500));
        assert!(tcp && !http && detail.contains("407"));

        let not_allowed = spawn_mock(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n");
        let (tcp, http, detail) = probe_http_proxy_sync(not_allowed, Duration::from_millis(500));
        assert!(tcp && !http && detail.contains("405"));

        let not_implemented = spawn_mock(b"HTTP/1.1 501 Not Implemented\r\n\r\n");
        let (tcp, http, detail) =
            probe_http_proxy_sync(not_implemented, Duration::from_millis(500));
        assert!(tcp && !http && detail.contains("501"));

        let incomplete = spawn_mock(b"HTTP/1.1 502 Bad Gateway");
        let (tcp, http, detail) = probe_http_proxy_sync(incomplete, Duration::from_millis(500));
        assert!(tcp && !http && detail.contains("不完整"));

        let socks = spawn_mock(b"\x05\xff");
        let (tcp, http, _) = probe_http_proxy_sync(socks, Duration::from_millis(500));
        assert!(tcp && !http);

        let ssh = spawn_mock(b"SSH-2.0-OpenSSH_9.6\r\n");
        let (tcp, http, _) = probe_http_proxy_sync(ssh, Duration::from_millis(500));
        assert!(tcp && !http);

        let eof = spawn_mock(b"");
        let (tcp, http, _) = probe_http_proxy_sync(eof, Duration::from_millis(500));
        assert!(tcp && !http);
    }

    #[test]
    fn proxy_priority_matrix_and_no_manual_fallback() {
        let aurora_cfg = br#"{"inbound_settings":{"mixed_in":{"listen_port":29295}}}"#;

        // Manual specified port fails -> NEVER falls back to Aurora or Windows static
        let res = resolve_with(18080, Some(aurora_cfg), Ok(Some(7890)), |p| {
            assert_eq!(p, 18080);
            (false, false, "unreachable".into())
        });
        assert_eq!(res.source, ProxySource::Manual);
        assert!(!res.available);
        assert!(!res.status_text.contains("可用"));
        assert!(!res.detail.contains("代理可用"));

        // Auto: Aurora valid takes precedence even when Windows static proxy is also enabled
        let res = resolve_with(0, Some(aurora_cfg), Ok(Some(7890)), |p| {
            assert_eq!(p, 29295);
            (true, true, "ok".into())
        });
        assert_eq!(res.source, ProxySource::Aurora);
        assert_eq!(res.port, 29295);
        assert!(res.available);
        assert!(res.status_text.contains("未验证转发"));
        assert!(!res.status_text.contains("HTTP 代理可用"));

        // Auto: Aurora missing -> checks 29290; when 29290 fails, falls back to Windows static
        let res = resolve_with(0, None, Ok(Some(7890)), |p| match p {
            29290 => (false, false, "down".into()),
            7890 => (true, true, "HTTP 502".into()),
            _ => unreachable!(),
        });
        assert_eq!(res.source, ProxySource::WindowsStatic);
        assert_eq!(res.port, 7890);
        assert!(res.available);

        // Auto: Aurora 29290 TCP reachable but 407 -> falls back to Windows static if valid
        let res = resolve_with(0, None, Ok(Some(7890)), |p| match p {
            29290 => (true, false, "407".into()),
            7890 => (true, true, "ok".into()),
            _ => unreachable!(),
        });
        assert_eq!(res.source, ProxySource::WindowsStatic);
        assert!(res.available);

        // Auto: neither available
        let res = resolve_with(0, None, Ok(None), |_| (false, false, "down".into()));
        assert_eq!(res.source, ProxySource::AuroraDefault);
        assert!(!res.available);

        // Auto: Aurora HTTP 405 (ordinary HTTP service) is rejected and falls back to static proxy
        let res = resolve_with(0, None, Ok(Some(7890)), |p| match p {
            29290 => (true, false, "端口返回 HTTP 405（不支持 CONNECT）".into()),
            7890 => (true, true, "HTTP 502".into()),
            _ => unreachable!(),
        });
        assert_eq!(res.source, ProxySource::WindowsStatic);
        assert!(res.available);

        // Manual port returning HTTP 405 must NOT fall back
        let res = resolve_with(18080, None, Ok(Some(7890)), |p| {
            assert_eq!(p, 18080);
            (true, false, "端口返回 HTTP 405（不支持 CONNECT）".into())
        });
        assert_eq!(res.source, ProxySource::Manual);
        assert!(!res.available);

        // Auto: IPv6-only static candidate is ignored with an explicit hint
        let res = resolve_with(0, None, parse_windows_proxy_server(1, "[::1]:7890"), |_| {
            (false, false, "down".into())
        });
        assert_eq!(res.source, ProxySource::AuroraDefault);
        assert!(!res.available);
        assert!(res.detail.contains("IPv6"));
    }
}
