<p align="center">
  <img src="agy-proxy-next/public/agy.png" width="88" alt="AGY Proxy Manager 图标">
</p>

<h1 align="center">AGY Proxy Manager</h1>

<p align="center"><strong>让 Antigravity 在 Windows 本机和 SSH 远端共享同一个代理。</strong></p>

<p align="center">
  <a href="https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/latest"><img src="https://img.shields.io/github/v/release/Accompany-cc/AGY-Proxy-Manager?label=Release&amp;color=00897B" alt="最新版本"></a>
  <img src="https://img.shields.io/badge/Windows-x64-0078D4" alt="Windows x64">
  <img src="https://img.shields.io/badge/Rust-Tauri%202-455A64" alt="Rust + Tauri 2">
  <a href="https://github.com/Accompany-cc/AGY-Proxy-Manager/releases"><img src="https://img.shields.io/github/downloads/Accompany-cc/AGY-Proxy-Manager/total?label=Downloads&amp;color=00897B" alt="累计下载量"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.1-64748B" alt="MITNC-1.1"></a>
</p>

<p align="center">
  <strong><a href="https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/latest">下载最新版本</a></strong> ·
  <a href="https://github.com/Accompany-cc/AGY-Proxy-Manager/releases">更新记录</a> ·
  <a href="https://github.com/Accompany-cc/AGY-Proxy-Manager/issues">问题反馈</a>
</p>

## 项目介绍

如果 Antigravity（AGY）在本机能使用 AI 功能，连上 SSH 服务器后却无法访问相关服务，原因之一是远端没有可用的代理。

AGY Proxy Manager 让你继续在 **AGY 原生 SSH 界面**中连接服务器。你确认授权后，管理器通过反向隧道把远端请求转发到 Windows 上已有的代理，无需在服务器上另装代理客户端。

本工具不提供代理服务，不修改 AGY 程序文件，也不更改 Windows 全局代理。

## 功能特性

| 功能 | 说明 |
| --- | --- |
| 本机代理 | 优先检测 Aurora，也支持 Windows 静态本机代理和手动指定端口 |
| 智能按需 | 发起 SSH 连接时才准备隧道，同一会话中相同目标复用授权 |
| 设备预设 | 按主机、用户和 SSH 端口区分目标，可单独设置远端代理端口 |
| 连接维护 | 定期检查隧道和 API 网络连通性，断线后尝试恢复，支持手动诊断 |
| 托盘运行 | 收起窗口后继续维护隧道，不打断当前工作 |

## 软件截图

![智能按需模式下的主界面：已识别 Aurora，SSH 设备显示环境已验证](docs/images/agy-proxy-manager-v3.png)

*图中 SSH 用户名和局域网地址已替换为示例值。*

## 下载安装

| Windows x64 · v0.3.0 | 大小 | 使用方式 |
| --- | ---: | --- |
| **[下载安装版（推荐）](https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/download/v0.3.0/AGY-Proxy-Manager-V3_0.3.0_x64-setup.exe)** | 2.53 MiB | 双击安装，缺少 WebView2 时自动下载安装 |
| [下载独立 EXE](https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/download/v0.3.0/agy-proxy-manager.exe) | 10.29 MiB | 直接运行，需要系统已安装 WebView2 |

两种版本都不需要 .NET Desktop Runtime。当前版本未签名，Windows 可能显示 SmartScreen 提示。请从 [GitHub Releases](https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/tag/v0.3.0) 下载，并对照发布说明中的 SHA256 校验文件。

## 快速开始

1. 启动支持 HTTP CONNECT 的本机代理工具，保存工作并完全退出已运行的 AGY。
2. 打开管理器，确认已识别代理端口和 Antigravity。未识别时可在**设置**里手动指定。
3. 选择启动模式，点击**启动 AGY**。
   - **仅本机（LOCAL）**：只为本次启动的 AGY 设置代理，不接管 SSH，也不修改远端环境。
   - **智能按需（SMART）**：在 AGY 内照常连接 SSH，首次连接时核对目标和端口映射，再确认授权。无需预先添加设备。

SMART 需要 Windows OpenSSH 客户端，远端 Linux 需要支持 Bash 和 SSH 反向端口转发。

> **远程开发提示：** 授权后，管理器可能备份并更新远端 `~/.bashrc` 中的 AGY 托管区块。要保持隧道，请选择**收起到托盘**。退出管理器会停止自建隧道，不会强制关闭 AGY 或自动删除远端配置。

## 更多说明

<details>
<summary><strong>工作原理</strong></summary>

管理器使用 Windows 系统 OpenSSH 建立反向隧道。以本机端口 `29290`、远端端口 `17890` 为例：

```text
远端 AGY Server → 远端 127.0.0.1:17890 → SSH 反向隧道 → 本机 127.0.0.1:29290
```

远端代理端口只绑定回环地址。管理器检查隧道、核心 API 网络连通性和登录环境，准备就绪后才放行本次 SSH 连接。远端 Server 的安装和升级仍由 AGY 负责。

</details>

<details>
<summary><strong>详细配置</strong></summary>

- **本机端口**：留空时先读取 Aurora 配置，读不到有效端口时尝试 `29290`。Aurora 探测失败后，再尝试已启用的 Windows 静态本机代理。手动填写端口后不会自动切换。
- **代理类型**：使用 HTTP 或支持 HTTP CONNECT 的混合端口，不支持纯 SOCKS、需要认证的 HTTP 代理或 PAC 脚本。
- **设备预设**：远端代理端口默认为 `17890`。添加预设不会自动连接，移除本地预设也不会修改远端文件。
- **健康检查**：默认每 5 分钟一次，可改为每 1 分钟一次。当前会话的端口和映射保持不变，修改后需重新启动 AGY。
- **远端清理**：先结束 SMART 会话，再从设备菜单选择**清理远端托管区块**。只移除匹配的区块并保留备份。

</details>

<details>
<summary><strong>常见问题（FAQ）</strong></summary>

**为什么要通过管理器启动 AGY？**

已运行的进程不会继承新的代理环境。请先完全退出 AGY，再从管理器启动。

**SSH 能登录，但远端 AI 功能仍不可用怎么办？**

先检查本机代理是否能转发请求，再从设备菜单运行**只读诊断**。确认 SSH 服务端允许反向转发，远端端口未被占用。若远端 Server 仍使用旧环境，请在 AGY 内重新连接。

**显示 API 可达就代表模型可用吗？**

不代表。网络连通性检查无法验证账号权限、模型额度或服务状态。

</details>

<details>
<summary><strong>技术架构与源码编译</strong></summary>

V3 使用 Rust、Tauri 2 和 React。当前构建脚本面向 Ubuntu，通过 cargo-xwin 交叉编译 Windows x64 应用，再用 NSIS 打包。

先准备 Rust、Windows MSVC x64 目标、Node.js、npm、cargo-xwin、Windows SDK/CRT、LLVM、NSIS 和 Tauri 构建依赖。请克隆完整仓库，新版构建时仍会嵌入共用的 PowerShell 脚本。

```bash
git clone https://github.com/Accompany-cc/AGY-Proxy-Manager.git
cd AGY-Proxy-Manager/agy-proxy-next
./build-windows.sh
```

</details>

## 历史版本

| 版本 | 技术栈 | 状态 |
| --- | --- | --- |
| [v0.3.0](https://github.com/Accompany-cc/AGY-Proxy-Manager/releases/tag/v0.3.0) | Rust + Tauri 2 + React | 当前版本 |
| [v0.2.0-beta.2](https://github.com/Accompany-cc/AGY-Proxy-Manager/tree/d7d6b4ab9bacf8ed3fc4baa5bbc861aa92a19dd2) | .NET 10 + WPF | 历史源码，保留供回退 |

V3 和 Beta 2 使用独立的安装及配置目录，可同时保留。通过**设置 → 导入 Beta 2** 预览并确认迁移，旧配置不会被覆盖。

## 问题反馈

欢迎在 [GitHub Issues](https://github.com/Accompany-cc/AGY-Proxy-Manager/issues) 提交复现步骤、软件版本、Windows 版本和启动模式。请先隐藏截图和日志中的服务器地址、用户名、密钥及令牌。

## 许可证

本项目采用 [MIT + No Capture License（MITNC-1.1）](LICENSE)。本工具由第三方独立开发，与 Antigravity 官方无隶属关系。
