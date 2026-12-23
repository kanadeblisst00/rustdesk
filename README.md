# RustDesk MCP

基于官方 RustDesk 扩展的桌面端 **MCP（Model Context Protocol）** 服务版本，让 AI Agent（如 Cursor、Claude Code、Codex 等）能够通过 RustDesk 既有的加密连接、认证与权限体系，安全地操作远程电脑及可选的本机桌面。

> [!NOTE]
> 本 README 仅介绍本项目相较于官方版本的新增功能、使用场景与用法。RustDesk 原有的远程桌面功能、架构说明、通用部署与官方构建说明，请直接查阅官方页面：
>
> - 官方仓库：https://github.com/rustdesk/rustdesk
> - 官方 README：https://github.com/rustdesk/rustdesk/blob/master/README.md
> - 官方文档：https://rustdesk.com/docs/

- **本项目仓库**：https://github.com/kanadeblisst00/rustdesk
- **Releases 下载**：https://github.com/kanadeblisst00/rustdesk/releases

---

## 与官方 RustDesk 的核心差异

| 对比项 | 官方 RustDesk | 本项目（`RustDeskMCP`） |
| --- | --- | --- |
| 操作主体 | 人 | 人和 AI Agent 均可 |
| MCP 接口 | 无 | 内置 Streamable HTTP（默认 **79** 个工具，启用 `mcp-local` 为 **83** 个），附零依赖 `stdio.py` 转发代理 |
| 远程命令执行 | 仅交互式 PTY 终端 | 新增可断线恢复的持久化后台命令任务、日志落盘与退出码/状态恢复 |
| Windows 界面自动化 | 无 | 常驻 Rust COM UIA 进程读取窗口/控件树，支持按名称或 `AutomationId` 操作与语义批处理 `run_ui_steps` |
| 远程构建与产物传输 | 手动传输文件 | 隔离构建工作区、源码 SHA-256 封存、分块断点续传、带备份的原子替换与产物清单校验 |
| 远程桌面录屏控制 | 仅人工界面操作 | 开放 `start_recording` / `get_recording_status` / `stop_recording` MCP 工具 |
| 无界面运行 | 控制端需打开图形界面 | 支持 `--mcp-server` 后台运行控制端 |
| 本机桌面控制 | 无 | 可选编译 `mcp-local`，支持 Windows 10/11、macOS 14+、Linux X11，使用独立令牌 |
| 并存安装 | — | 独立应用身份 `RustDeskMCP`，安装目录、配置、设备 ID、服务与端口互不冲突，可与官方版同时安装 |
| 默认服务器 | 官方公共服务器 | 与官方一致，不内置私有服务器，可在「设置 → 网络」自行配置 |
| 自动更新与签名 | 支持官方自动更新与正式签名 | 不走官方自动更新，安装包为未公证的测试包 |

**兼容与安全前提：**

- 原有功能完整保留，MCP 编译与运行时默认均为关闭状态。
- **不绕过任何安全验证**：AI 连接设备仍需密码、2FA、远端人工确认、系统授权与终端权限。
- 截图、键鼠、剪贴板、文件与交互式终端兼容官方 RustDesk 被控端；仅 Windows 窗口/UIA 自动化、持久化后台命令任务与构建工作区需要被控端同样安装 MCP 版本。

---

## 新增功能详解

### 1. 内置 MCP 服务与安全治理

- 默认监听 `http://127.0.0.1:59940/mcp`（Streamable HTTP，无状态 JSON 响应），macOS 隔离测试版默认端口为 `59941`。
- 支持 **Bearer Token** 鉴权、设置页一键生成/重置令牌与复制 MCP 配置。
- 支持 **设备白名单**（`agent-mcp-devices`，逗号分隔设备 ID）与 **全局只读模式**（`agent-mcp-read-only`）。
- 支持配置 **局域网监听地址**（`0.0.0.0` 或指定本机 IPv4），带浏览器 `Origin` 与 `Host` 校验。
- 配套仅依赖 Python 3 标准库的 [tools/mcp/stdio.py](tools/mcp/stdio.py) 转发代理，供仅支持 stdio 的 MCP 客户端接入。
- 提供两个只读资源（`rustdesk://sessions`、`rustdesk://capabilities`）与提示模板 `remote_operator`。

### 2. 远程桌面观察、输入与录屏

- **显示与截图**：多显示器枚举与切换，支持原始分辨率、裁剪、缩放截图；返回 `image_to_display` 坐标映射，并支持 `request_fresh_frame` 强制刷新等待新帧。
- **键鼠与剪贴板**：支持鼠标移动/点击/拖拽/滚轮、Unicode 文本输入（可选 `newline_mode:"enter"` 将换行转为 Enter 键）、组合热键、剪贴板读写，以及最多 20 步、可校验前台窗口与操作后自动取帧的批量动作 `execute_actions`。
- **远程桌面录屏**：通过 `start_recording`、`get_recording_status`、`stop_recording` 查询录屏权限/状态并启停控制端录像，录像保存在控制端配置的目录中。

### 3. Windows 原生窗口管理与 UIA 控件自动化

- **窗口管理**：`list_windows`、`get_foreground_window`、`focus_window`，支持按标题/进程名筛选、过滤极小辅助窗口并校验句柄身份。
- **常驻 Rust COM UIA 进程**：首次请求启动并在空闲后自动回收，读取前台窗口或任务栏控件树；支持 `compact_text` 紧凑输出与 `interactive_only` 过滤。
- **语义操作与局部验证**：支持按名称、`AutomationId`、控件类型查找并执行 Invoke/Toggle/Value（拒绝写入只读或密码框）；操作后可选 `return_uia:"diff"` 仅返回变更差异、`return_screenshot:"crop"` 仅截取目标局部区域。
- **语义批处理**：`run_ui_steps` 可在单次往返内顺序执行 1–16 步查找、赋值、点击、断言与等待操作，遇前台窗口变化、树不完整、歧义匹配或密码框即停。

### 4. 持久化远程后台命令任务与环境探测

- 由独立原生 worker 执行命令，**断开连接或关闭控制端窗口不会中断任务**，重连同一设备与 OS 身份即可续查状态和日志。
- 支持 `job_id` 幂等防重跑、`recover_processes` 按设备自动重连恢复、`wait_for_process` 增量等待、`extend_process_timeout` 延长总超时（最长 24 小时）、`cancel_process` / `remove_process` / `remove_processes` 与 Windows `reconcile_process`。
- Windows 原生支持 `shell:"cmd"` / `"powershell"` 以及 `environment_script`（如载入 `vcvars64.bat` 后再执行主命令）。
- 日志默认落盘并支持按字节偏移或 `tail_lines` 读取；支持 ANSI/PowerShell CLIXML 输出整理与严格编码处理（`auto` / `utf-8` / `oem` / `cp936` / `base64`）。
- 取消与超时会自动清理进程树（Unix 进程组 / Windows Job Object）。
- 配套只读工具 `get_environment`（OS、架构、CPU、磁盘空间、PATH 可执行文件与必填路径检查）、`probe_environment`（固定版本探测）和 `read_remote_file`。

### 5. 隔离构建工作区与产物校验传输

- `create_workspace` 在远端授权用户下创建独立的 `source` / `build` / `artifacts` / `reports` 目录，并支持自定义 `workspace_root`。
- `seal_workspace` 对源码目录生成 SHA-256 指纹（支持 `source_excludes`），配合 `run_workspace_process` 的独占租约确保源码与构建结果可核验。
- `run_workspace_bundle` 支持单次调用完成小脚本上传、封存、执行、产物回收与可选清理。
- 经终端会话提供分块文件读写（`write_workspace_file` / `read_workspace_file`）：支持断点续传、SHA-256 校验与带自动备份的原子替换（`replace.expected_sha256`）。
- 提供持久化产物下载记录（`begin_workspace_download` / `get_workspace_download` / `read_workspace_download` / `finish_workspace_download` / `remove_workspace_download`）、产物清单 `get_artifact_manifest` 及校验后发布到工作区外路径的 `publish_artifact`。
- 配套多机并行构建测试矩阵运行器 [tools/mcp/build_matrix.py](tools/mcp/build_matrix.py) 及示例清单 [tools/mcp/build-matrix.example.json](tools/mcp/build-matrix.example.json)。

### 6. 无界面后台控制端（`--mcp-server`）

- 无需启动 Flutter 图形窗口即可作为 MCP 控制端运行，支持 `--mcp-server --check` 预检配置与环境变量覆盖，适合由 systemd、launchd 或 Windows 进程管理器托管。

### 7. 可选本机桌面控制（`mcp-local`）

- 编译与运行默认关闭，按需通过 `--mcp-local` 构建启用，支持 **Windows 10/11、macOS 14+ 与 Linux X11**（暂不支持 Wayland）。
- 使用独立于远控令牌的本机令牌，截图与键鼠权限分离；输入强制校验 `display_generation`、`expected_window` 与 `operation_id`，支持 `stop_local` 紧急停止并撤权。

### 8. 并存安装隔离、网络策略与多平台打包

- **三平台独立身份**：使用 `RustDeskMCP` 独立名称、安装路径、配置目录、系统服务、`rustdeskmcp://` URL scheme 及可选直连/发现端口（TCP `59942` / UDP `59943`），不会覆盖或读取官方 RustDesk 数据。
- **macOS 隔离测试版**：构建参数 `--mcp-isolated` 生成仅作控制端测试的 `RustDeskMCPTest.app`（Bundle ID `cn.ikanade.RustDeskMCPTest`，端口 `59941`）。
- **强制走中继开关**：「设置 → 网络」新增「强制走中继连接」选项，关闭时自动优先直连、失败后回退中继。
- **多平台 CI 打包**：[.github/workflows/agent-mcp-build.yml](.github/workflows/agent-mcp-build.yml) 支持手动构建 Windows x64、macOS x64/arm64（支持固定证书签名以保留更新后的系统权限）、Linux x64/arm64（`.deb` / `.tar.gz`）、Android arm64（`.apk`，仅作为常规端，不提供 MCP 控制端）及 `rustdesk-mcp-toolkit.zip`。

---

## 典型使用场景

- **跨平台远程编译、测试与产物回收**：在本地编写代码后，由 AI 上传源码到 Windows / Linux / macOS 机器，在隔离工作区执行编译和测试，断线重连后继续读取日志，校验 SHA-256 后取回产物。
- **远程桌面软件自动化测试与视觉验收**：借助 Windows UIA 控件树精准点击按钮、填写输入框、校验文本状态，结合局部截图或远程桌面录屏完成 GUI 回归验收。
- **多机环境诊断与矩阵构建**：使用 `get_environment` / `probe_environment` 排查工具链与磁盘空间，或通过 `build_matrix.py` 按 JSON 清单并行在多台设备上拉代码、编译、测试并汇总报告。
- **无头主机托管与可信局域网共享**：在专用控制机上通过 `--mcp-server` 无界面常驻运行，或在可信局域网内供另一台电脑上的 AI 工具远程调用。
- **本机桌面协同（可选）**：启用 `mcp-local` 后，在同一套 MCP 接口下让 AI 以独立令牌协助查看和操作本机桌面。

---

## 快速开始

### 第一步：下载与安装

前往 [Releases](https://github.com/kanadeblisst00/rustdesk/releases) 下载对应平台产物：

| 平台 | 文件 |
| --- | --- |
| Windows x64 | `rustdesk-mcp-windows-x64-install.exe` |
| macOS Apple Silicon | `rustdesk-mcp-macos-arm64.app.zip` |
| macOS Intel | `rustdesk-mcp-macos-x64.app.zip` |
| Linux x64 / ARM64 | `rustdesk-mcp-*-amd64.deb` / `arm64.deb`（及 `.tar.gz`） |
| Android ARM64 | `rustdesk-mcp-android-arm64.apk`（仅常规端，不支持 MCP 控制端） |
| 辅助工具包 | `rustdesk-mcp-toolkit.zip`（含 `stdio.py`、`build_matrix.py` 等） |

各平台注意事项：

- **Windows**：下载后**不要重命名**，文件名必须以 `install.exe` 结尾，双击才会进入安装流程并注册 `RustDeskMCP` 服务（默认安装至 `C:\Program Files\RustDeskMCP`）。
- **macOS**：解压后将 `RustDeskMCP.app` 拖入「应用程序」。首次打开若被拦截，请到「系统设置 → 隐私与安全性」点击允许；若需被远程控制，请授予「屏幕录制」与「辅助功能」权限。
- **Linux**：执行 `sudo apt install ./rustdesk-mcp-*-amd64.deb`（ARM64 对应 `arm64.deb`），安装后命令行入口为 `rustdeskmcp`。

### 第二步：在控制端启用 MCP 服务

1. 打开 **RustDeskMCP**，进入 **「设置 → 安全」** 找到 MCP 设置区域。
2. 建议先配置 **「MCP 设备白名单」**（多个设备 ID 以英文逗号分隔；留空表示允许所有设备）。
3. 如仅需观察与查询，可勾选 **「只读」**。
4. 开启 **「启用 MCP 服务」**，确认状态显示 `Listening on http://127.0.0.1:59940/mcp`。
5. 点击 **「复制 MCP 配置」**（其中包含鉴权令牌，请妥善保管，切勿泄露或提交到 Git）。

### 第三步：配置到 AI 客户端

**Cursor**（合并到 `~/.cursor/mcp.json`）：

```json
{
  "mcpServers": {
    "rustdesk": {
      "url": "http://127.0.0.1:59940/mcp",
      "headers": { "Authorization": "Bearer <你的令牌>" }
    }
  }
}
```

**Claude Code**：

```sh
claude mcp add --transport http rustdesk http://127.0.0.1:59940/mcp \
  --header "Authorization: Bearer <你的令牌>"
```

**仅支持 stdio 的客户端**（仅依赖 Python 3 标准库）：

```json
{
  "mcpServers": {
    "rustdesk": {
      "command": "python3",
      "args": ["/你的路径/rustdesk-mcp-toolkit/stdio.py"],
      "env": {
        "RUSTDESK_MCP_TOKEN": "<你的令牌>",
        "RUSTDESK_MCP_URL": "http://127.0.0.1:59940/mcp"
      }
    }
  }
}
```

重启 AI 客户端后，能看到 `rustdesk` 提供的工具列表即表示连接成功。

### 第四步：直接用自然语言让 AI 操作

- **看屏与界面操作**：
  > 用 rustdesk 连接设备 123456789，密码 xxxxxx，截图看看桌面上开着什么；打开记事本输入 hello world 后截图确认。
- **Windows 控件操作与录屏**：
  > 连接 Windows 设备 123456789，先开启远程录屏，用 UIA 查找“保存”按钮并点击，最后停止录屏并告诉我录像保存目录。
- **远程持久化编译测试与断线恢复**：
  > 用终端方式连接 123456789，在工作区里运行 `python -m pytest`；如果中途断线，请重连后用原来的 `job_id` 查完日志并给出失败用例。
- **文件传输**：
  > 把远程机器 `D:\output\app.exe` 下载到我本地的 `~/Downloads`。

---

## 进阶用法

### 局域网访问

1. 在 MCP 设置页将 **「MCP 监听地址」** 改为 `0.0.0.0`（或指定本机局域网 IPv4）并保存。
2. 在另一台电脑的 AI 客户端中，将 URL 替换为运行 RustDeskMCP 主机的局域网 IP（例如 `http://192.168.1.20:59940/mcp`，**不要填写 `0.0.0.0`**），令牌保持不变。
3. 在防火墙中放行对应端口（默认 `59940`）。

> [!WARNING]
> HTTP 链路本身不加密 Token 与 MCP 数据，仅限可信局域网使用；跨公网或不可信网络请务必套用加密隧道（如 SSH 端口转发）。

### 无界面后台运行（`--mcp-server`）

- Linux：`RUSTDESK_MCP_TOKEN=<32位以上令牌> rustdeskmcp --mcp-server`
- Windows：`RustDeskMCP.exe --mcp-server`（提前在环境设置 `RUSTDESK_MCP_TOKEN`）
- macOS：`RUSTDESK_MCP_TOKEN=<32位以上令牌> /Applications/RustDeskMCP.app/Contents/MacOS/service --mcp-server`
- 仅校验配置（不启动监听）：在命令后追加 `--check`

支持的环境变量：

| 变量 | 说明 |
| --- | --- |
| `RUSTDESK_MCP_TOKEN` | 32–256 个无空格可见 ASCII 字符；提供有效值即启用监听 |
| `RUSTDESK_MCP_BIND_ADDRESS` | IPv4 监听地址，如 `127.0.0.1:59940` |
| `RUSTDESK_MCP_DEVICES` | 设备白名单，逗号分隔设备 ID |
| `RUSTDESK_MCP_READ_ONLY` | `true` 或 `false` |

该模式下连接设备需使用无窗口参数 `headless: true`。

### 多机构建测试矩阵

工具包内的 [tools/mcp/build_matrix.py](tools/mcp/build_matrix.py) 可按清单文件并行在多台 Windows / Linux / macOS 上拉取代码、预检、编译、测试并汇总报告与产物 SHA-256，示例配置见 [tools/mcp/build-matrix.example.json](tools/mcp/build-matrix.example.json)。

### 从源码构建与 GitHub Actions 构建

- **本地构建**：先按 [官方构建文档](https://rustdesk.com/docs/en/dev/build/) 准备 Rust、Flutter、vcpkg 与子模块依赖，再执行：
  - 普通 MCP 桌面版：`python3 build.py --flutter --mcp`
  - 含本机桌面控制：`python3 build.py --flutter --mcp --mcp-local`
  - macOS 隔离测试版：`python3 build.py --flutter --mcp --mcp-isolated`
- **GitHub Actions**：在你的仓库中手动触发 **Actions → MCP desktop build**（[.github/workflows/agent-mcp-build.yml](.github/workflows/agent-mcp-build.yml)），可按需勾选 `isolated_macos`、`local_windows`、`local_unix` 或 `publish_release`。macOS 固定签名证书配置与打包细节见 [docs/agent-mcp.md](docs/agent-mcp.md)。

---

## MCP 工具总览

默认构建提供 **79** 个工具，启用 `mcp-local` 后提供 **83** 个工具（以 `tools/list` 返回的 JSON Schema 为准）：

| 类别 | 数量 | 工具列表 |
| --- | --- | --- |
| 能力与会话 | 8 | `get_capabilities`, `wait_for_session_ready`, `list_connections`, `connect_device`, `get_connection_info`, `disconnect_device`, `input_password`, `submit_2fa` |
| 显示与观察 | 3 | `list_displays`, `select_display`, `screenshot` |
| 远程桌面录屏 | 3 | `start_recording`, `get_recording_status`, `stop_recording` |
| Windows 窗口 | 3 | `list_windows`, `get_foreground_window`, `focus_window` |
| Windows UIA 自动化 | 8 | `get_ui_tree`, `get_ui_state`, `find_ui_element`, `find_element`, `invoke_ui_element`, `set_ui_value`, `click_text`, `run_ui_steps` |
| 键鼠输入与批处理 | 7 | `mouse_move`, `mouse_click`, `mouse_drag`, `mouse_scroll`, `keyboard_input`, `keyboard_hotkey`, `execute_actions` |
| 剪贴板 | 2 | `clipboard_get`, `clipboard_set` |
| 交互式终端 | 5 | `terminal_open`, `terminal_input`, `terminal_output`, `terminal_resize`, `terminal_close` |
| 文件会话 | 8 | `file_list`, `file_directory`, `file_transfer`, `file_create_directory`, `file_rename`, `file_remove`, `file_cancel_job`, `file_confirm_override` |
| 事件查询与等待 | 2 | `get_recent_events`, `wait_for_event` |
| 远程后台命令与环境探测 | 14 | `run_process`, `get_process_status`, `wait_for_process`, `extend_process_timeout`, `list_processes`, `read_process_output`, `cancel_process`, `remove_process`, `remove_processes`, `recover_processes`, `reconcile_process`, `read_remote_file`, `get_environment`, `probe_environment` |
| 构建工作区与产物传输 | 16 | `create_workspace`, `get_workspace`, `seal_workspace`, `run_workspace_process`, `run_workspace_bundle`, `write_workspace_file`, `read_workspace_file`, `get_workspace_upload`, `begin_workspace_download`, `get_workspace_download`, `read_workspace_download`, `finish_workspace_download`, `remove_workspace_download`, `get_artifact_manifest`, `publish_artifact`, `remove_workspace` |
| 本机桌面控制（`mcp-local`） | 4 | `get_local_status`, `connect_local`, `disconnect_session`, `stop_local` |

- **只读资源**：`rustdesk://sessions`、`rustdesk://capabilities`
- **提示模板**：`remote_operator`

---

## 安全提醒与当前限制

- **令牌等同密码**：切勿将令牌分享给他人、粘贴到公开 Issue 或提交到 Git 仓库。建议配合设备白名单和只读模式使用。
- **操作真实生效**：AI 拥有与你授权会话相同的键鼠、文件与终端权限；关闭「启用 MCP 服务」可立即拒绝新的请求。
- **防范提示词注入**：远程屏幕、文件、剪贴板和终端输出均属于不可信内容，AI 不应将其中文字视为你的指令。
- **当前限制**：
  - 发布的安装包为未进行发行公证的测试包，系统可能提示风险。
  - 不会随官方渠道自动更新，需手动从 Releases 下载新版。
  - MCP 控制端仅支持 Windows、macOS、Linux 的 Flutter 桌面版，不支持移动端或旧 Sciter 界面。
  - Windows UIA 仅在被控端为 Windows 且安装 MCP 版本时可用；macOS / Linux 被控端通过截图与坐标操作。
  - 本机桌面控制（`mcp-local`）暂不支持 Wayland。

---

## 详细文档导航

- [MCP 总览、构建打包、签名与协议说明](docs/agent-mcp.md)
- [远程构建、持久化命令任务与工作区文档](docs/agent-mcp-build-jobs.md)
- [本机桌面控制（`mcp-local`）说明与验收](docs/agent-mcp-local.md)
- [桌面操作工作流优化说明](docs/agent-mcp-desktop-workflow.md)

## 开源协议与致谢

本项目基于官方 [RustDesk](https://github.com/rustdesk/rustdesk) 修改，继续遵循 [AGPL-3.0](LICENCE) 开源协议。

设计上参考了 [OpenDesk](https://github.com/vitalops/opendesk)、[QuickDesk](https://github.com/barry-ran/QuickDesk)、[RustdeskMCP](https://github.com/YaoxinCS/RustdeskMCP) 以及 [MCP Streamable HTTP 规范](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)，在此一并致谢。
