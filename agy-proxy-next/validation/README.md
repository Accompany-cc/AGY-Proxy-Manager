# AGY Proxy Manager V3 v0.3.0 候选版 · Windows 验收清单

Windows 仅运行 Ubuntu 产出的安装包和独立验证夹具，不在 Windows 编译源码。

## 1. 在 Ubuntu 生成测试夹具（不入安装包）

```bash
cd agy-proxy-next
./build-windows.sh
./validation/build-fixtures.sh
```

仅生成无窗口离线验收夹具（不读取 release、dist 或基线归档，不包含候选 EXE/Probe/GUI 夹具，且启用 `CARGO_NET_OFFLINE=true`）：

```bash
./validation/build-fixtures.sh --offline-only
```

`--offline-only` 只在 `src-tauri/target/fixtures-*` 输出 `PipeServerTests.exe` 和 `OfflineAcceptance.ps1`（测试程序由 `cargo xwin test --no-run --locked` 单独构建，需父目录存在 `start-chinese-proxy.ps1`、`AGY-Proxy-Manager/src/SmartWorker.ps1` 供测试程序编译期 `include_str!`）。完整夹具模式（不带参数）仍生成 `BetaEcho.exe`、`Probe.exe`、`RustEcho.exe`、`PipeServerTests.exe` 以及 `TrayProbe.ps1`、`Continuity.ps1`、`README.md`、`OfflineAcceptance.ps1`。

## 1.1 无窗口自动离线验收（PipeServerTests 单测）

仅适用于 Ubuntu 产出的 `PipeServerTests.exe`。虚拟机/宿主机调用方先在 Windows 新建唯一目录 `%TEMP%\agy-offline-<32hex>`（32 位小写或大写十六进制，建议用 `[guid]::NewGuid().ToString('N')` 即小写），只放入 `OfflineAcceptance.ps1` 和 `PipeServerTests.exe`，用绝对路径传已知 SHA-256 执行：

```powershell
$dir = Join-Path $env:TEMP ('agy-offline-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $dir | Out-Null
Copy-Item <ubuntu-output>\OfflineAcceptance.ps1,<ubuntu-output>\PipeServerTests.exe $dir
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "$dir\OfflineAcceptance.ps1" -TestExe "$dir\PipeServerTests.exe" -ExpectedSha256 <Ubuntu已知SHA256>
```

控制器脚本自身负责清理：仅当停止 watchdog/测试子进程并完成 `wd.child` 与同名进程核验且确认无残留（`cleanupFailed=False`）后，才删除专属目录；清理前先核对目录内仅含四个已核准的普通文件（`OfflineAcceptance.ps1`、`PipeServerTests.exe`、`wd.ready`、`wd.child`），遇未知文件、目录或重解析点一律拒绝并保留（不删除未知内容），只删除这四个普通文件后用非递归空目录删除（`Directory.Delete(root,$false)`）移除目录。若进程回收、状态核验或目录核验失败（`cleanupFailed=True`）则保留目录并由调用方人工处理，不在控制器外盲目删目录。运行期间目录内只允许出现上述两个文件及 `wd.ready`/`wd.child`；若出现其他文件或目录/重解析点，控制器立即停止并回收自建进程。

脚本校验顺序与约束：

- 目录必须是 `[IO.Path]::GetTempPath()` 的直接子目录、名称严格匹配 `agy-offline-<32hex>`、目录及其内文件不得是重解析点、不得含子目录，目录内仅允许 `OfflineAcceptance.ps1`、`PipeServerTests.exe`（watchdog 角色额外允许 `wd.ready`、`wd.child`）；`-TestExe` 必须是该专属目录下的 `PipeServerTests.exe` 且 SHA-256 匹配。
- 控制器以当前 `powershell.exe` 自身路径启动独立隐藏 watchdog 子进程（`UseShellExecute=$false`、`CreateNoWindow=$true`、隐藏窗口、重定向标准流并关闭标准输入），等待 `wd.ready` 内写入的 PID 与 watchdog 进程 PID 一致（最多 10 秒）后才进入监控；watchdog 未先就位、身份不匹配或提前退出即停止并判失败。
- watchdog 作为测试进程父进程，设置临时 `USERPROFILE/HOME/APPDATA/LOCALAPPDATA` 到专属目录并移除代理/会话相关环境变量，无窗口运行 `PipeServerTests.exe --test-threads=1`（单次预算 20 秒），完整结果必须同时满足：退出码 0、未超时、`test result: ok.` 且至少 2 个 passed、0 failed、输出中明确出现 `identity::tests::identity_matrix ... ok` 与 `session::tests::win_pipe_tests::concurrent_pipe_requests_single_flight_and_identity_isolation ... ok`；成功后才以 `--exact --test-threads=1` 精确复跑该并发用例 2 次（每次预算 6 秒），每次只要求退出码 0、未超时、`1 passed; 0 failed` 且测试名正确（允许其他项被 filtered）。
- 全部子进程运行共享 watchdog 约 45 秒硬期限（每次等待取 `Min(单项预算, 剩余期限)`），控制器另有 45 秒墙钟监控，超时或异常立即终止。
- 任何子进程在启动前后使用 `PID + UTC 启动时间 + 专属目录内精确冲突检查路径 (+ 已知参数)` 核验后才允许回收，PS 5.1 使用无参 `Kill()` 并等待退出；启动后在写入 `wd.child` 前若发生异常，通过枚举同名进程并以精确路径与 `>= 运行开始时间` 启动时间核验后回收，避免残留。`wd.child` 存在但不可读/格式损坏时不会误报已清理（输出 `CLEANUP FAIL` 并保留目录）。
- 失败只输出脱敏断言摘要（`FULL_SUITE`/`CONCURRENCY_n`/`SUITE_ERROR`/`CLEANUP FAIL`/`SUMMARY`，路径与超长行被截断/替换），不启动产品候选 EXE、GUI、安装器、真实 AGY 或真实 SSH；不访问真实设置。旧 `TrayProbe.ps1`/`Continuity.ps1` 等 GUI 脚本不是自动入口，不得在无界面自动验收中运行。
- 当前仅完成 Ubuntu 的 PowerShell 7 AST 语法检查与合成失效场景验证，未在 Windows PowerShell 5.1 实测；执行前仍需主代理审码并遵守交接的 Windows 安全门槛。

可选编译本地 Go 回环服务端：
```bash
(cd validation/loopback && GOOS=windows GOARCH=amd64 go build -trimpath -ldflags='-s -w' -o Loopback.exe .)
```

## 2. Windows 离线与回环检查

1. **安装与卸载**：
   - 运行 `AGY Proxy Manager V3_0.3.0_x64-setup.exe`（当前用户安装，预期体积 < 20 MiB）。
   - 验证有 WebView2 时直接启动；缺失 WebView2 时走官方引导或明确报错。
   - 确认配置路径为 `%LOCALAPPDATA%\AGY-Proxy-Manager-V3\settings.json`，未改动 Beta 2（`%LOCALAPPDATA%\AGY-Proxy-Manager\beta-0.2\settings.json`）哈希。

2. **新版 Rust 服务端回环测试**：
   - 在 Windows 运行 `PipeServerTests.exe`（包含 16 并发单飞去重、`Host/User/Port` 身份隔离、超长/畸形帧拒绝、关闭取消等待管道请求等 Windows 真实命名管道测试）。无窗口自动入口仅见 1.1 节 `OfflineAcceptance.ps1`。

3. **SSH 入口兼容与二进制流对照**：
   - 运行 `SmokeTests.exe --beta <安装后 agy-proxy-manager.exe>`（仅记录实际命中新版 EXE 的用例）。
   - 运行 `Probe.exe <Beta2.exe> <Candidate.exe> <BetaEcho.exe> <RustEcho.exe>` 验证 `-V`/`-G`/`-Q`、拒绝路径与 16 MiB 二进制流回显。
   - 运行 PowerShell 函数离线检查：`AGY-Proxy-Manager/tests/HealthTests.ps1`。

4. **轻量托盘与 OpenSSH 反向转发连续性（仅人工/有界面验收，不是自动入口）**：
   - 在干净测试目录放入 `Candidate\agy-proxy-manager.exe`、`Loopback.exe`、`TrayProbe.ps1`、`Continuity.ps1`：
     - `.\TrayProbe.ps1 -Mode gui -Rounds 5`
     - `.\TrayProbe.ps1 -Mode continuity`

5. **代理优先级、导入与双模式检查**：
   - 验证手动无效端口不回退、407/SOCKS 端口被 HTTP 代理能力校验拒绝、Aurora 不可用时回退已启用的 Windows 静态本机代理。
   - 验证 Beta 2 导入预览（取消零写入、冲突保留、`AUTO`/`REMOTE` 显式选模式、损坏文件不覆盖）。
   - 验证 `LOCAL` 模式仅设置本次启动进程代理并保留窗口。

## 3. 授权后的真实主机验收

仅在用户明确指定测试主机与操作范围后执行：
1. 只读诊断（`更多 -> 只读诊断`）与临时测试隧道（`更多 -> 临时测试隧道`，验证结束即释放且不改 `~/.bashrc`）。
2. `SMART` 启动 AGY，确认首次连接原生弹窗授权、`~/.bashrc` 备份与更新、`AGY` 内打开远程项目并验证模型回复、托盘收起/重建、活动会话点 `×` 确认与退出清理。
3. 回退检查：退出并卸载候选版，直接启动原 Beta 2 安装包与配置即可，无需反向迁移。
