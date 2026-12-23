# RustDesk MCP 增量更新说明（v1.5.0-mcp.20261223.1）

本版本基于 `v1.5.0-mcp.20261223` 发布，带来一批面向稳定性、安全性与接口一致性的增量改进。完整功能介绍与首次配置教程请见上一版本 Release 说明及仓库 [README.md](https://github.com/kanadeblisst00/rustdesk/blob/master/README.md)。

> 本次发布包含 **Windows x64**、**macOS Apple Silicon（arm64）**、**Linux x64 / ARM64**、**Android ARM64** 及辅助工具包 `rustdesk-mcp-toolkit.zip`，已跳过 Intel Mac（`macos-x64`）构建。

---

## 一、重要变更（升级前请注意）

- **移除两个重复的旧工具别名**：
  - 移除 `find_element`，请改用 `find_ui_element`；
  - 移除 `disconnect_session`，请改用 `disconnect_device`。
  - 清理后默认构建提供 **78 个 MCP 工具**，启用 `mcp-local` 后提供 **81 个工具**。如果你的 AI 提示词、工作流或自动化脚本中固定写了旧工具名，请同步替换。
- **移除旧版兼容特判与静默降级重发**：
  - `read_process_output` 遇到明确拒绝、断线或超时时，不再自动删去 `include_base64` 参数并重试，改为如实返回结果与错误，避免行为与调用预期不一致。
  - 使用远程持久化后台命令任务和构建工作区时，建议控制端与被控端同步升级到本版本。

---

## 二、连接、能力协商与超时体验优化

- **自动协商远端作业能力**：首次调用及断线重连后会自动查询远端能力，同一连接上的并发调用共用已成功的协商结果，无需手动预查询。
  - 若远端声明的能力不支持当前请求的操作或参数，控制端会直接返回未发送提示；
  - 主动刷新远端能力失败时会立即停用过期缓存，避免继续误用旧能力。
- **协调全链路请求超时**：统一优化 MCP 服务端、客户端与 `stdio.py` 转发代理之间的超时预算（覆盖 `connect_device`、`recover_processes`、`wait_for_process` 等耗时操作），减少因代理层超时过短导致的误报失败。

---

## 三、远程后台任务与日志读取稳定性

- **状态与日志输出严格一致**：作业日志读取现在与当次状态观察及实际日志文件绑定，降低任务状态变化、日志轮转或重建时读到不匹配内容的风险。
- **Windows 日志快照校验加固**：在 Windows 上通过系统文件标识（File ID）校验作业日志快照，防止日志文件被替换后误读其他文件内容。

---

## 四、权限与协议安全加固

- **排队与协商后重新核验权限**：在连接排队等待及远端作业能力协商完成后，会再次核验当前发送权限。等待期间若关闭 MCP 服务、开启只读模式或收紧设备白名单，新操作会被立即拦截。
- **协议校验收紧**：严格校验远端返回的操作能力定义，并拒绝单条私有协议消息中同时携带多个 MCP 请求的异常报文。

---

## 五、其他一致性改进

- 统一文件会话分发、目录分页与终端字节输出处理逻辑，并缓存 MCP 工具目录与路由索引，提升接口行为一致性与响应体验。

---

## 六、下载与安装提醒

| 平台 | 文件 | 说明 |
| --- | --- | --- |
| Windows x64 | `rustdesk-mcp-windows-x64-install.exe` | **请勿重命名**，保持 `install.exe` 后缀双击进入安装 |
| macOS Apple Silicon | `rustdesk-mcp-macos-arm64.app.zip` | 解压后拖入「应用程序」，固定证书签名覆盖升级免重复授权 |
| Linux x64 / ARM64 | `rustdesk-mcp-1.5.0-amd64.deb` / `arm64.deb`（及 `.tar.gz`） | 使用 `sudo apt install ./<deb 文件>` 安装，命令入口为 `rustdeskmcp` |
| Android ARM64 | `rustdesk-mcp-android-arm64.apk` | 仅作常规端使用，不支持 MCP 控制端 |
| 辅助工具包 | `rustdesk-mcp-toolkit.zip` | **建议同步更新**（包含本次优化超时计算后的 `stdio.py`） |

- 发布包未经发行公证、不走官方自动更新；下载后可使用附件中的 `SHA256SUMS.txt` 校验文件完整性。
