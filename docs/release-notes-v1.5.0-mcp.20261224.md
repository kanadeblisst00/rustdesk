# RustDesk MCP 增量更新说明（v1.5.0-mcp.20261224）

本版本基于 `v1.5.0-mcp.20261223.1` 发布，重点修复 **Windows、macOS 与 Linux 桌面端升级后自建服务器配置丢失** 的问题，确保在覆盖升级或系统服务重启后自动保留原先保存的网络服务器设置。完整功能介绍与首次配置教程请见基础版本 [v1.5.0-mcp.20261223](https://github.com/kanadeblisst00/rustdesk/releases/tag/v1.5.0-mcp.20261223)、上一版本 [v1.5.0-mcp.20261223.1](https://github.com/kanadeblisst00/rustdesk/releases/tag/v1.5.0-mcp.20261223.1) 及仓库 [README.md](https://github.com/kanadeblisst00/rustdesk/blob/master/README.md)。

> 本次发布包含 **Windows x64**、**macOS Apple Silicon（arm64）**、**Linux x64 / ARM64**、**Android ARM64** 及辅助工具包 `rustdesk-mcp-toolkit.zip`，已跳过 Intel Mac（`macos-x64`）构建。

---

## 一、核心修复：升级后保留自建服务器配置

本次修复覆盖「设置 → 网络」中的 **ID 服务器**、**中继服务器**、**API 服务器**与 **Key（公钥）** 四项配置：

- **macOS 与 Linux 覆盖升级自动补全并回传**：
  - 升级后当前用户首次启动应用并与系统服务同步时，若确认仍为同一台设备身份，但系统服务中缺失此前保存的自建服务器设置，会自动从本地已保存的配置中补齐缺项并同步回系统服务，避免升级后回退到默认服务器或需要重新手动填写。
- **Windows 升级合并保留较新偏好与服务器设置**：
  - 升级安装并由系统服务导入同一台设备的用户配置时，会按配置文件修改时间顺序合并用户端与服务端配置：在保留较新常规偏好设置的同时，自动补全任一侧缺失的自建服务器设置。
  - 若配置文件损坏或无法正常读取，会安全跳过导入，避免覆盖原有可用配置。
- **避免误覆盖新配置或混配密钥**：
  - 仅在设备身份一致且服务器配置无冲突时自动补齐缺项；
  - 若你已在新配置中手动更换了其他服务器地址，或主动清空了服务器配置，会保留当前设置，不会被旧配置覆盖；
  - 不会将旧配置中的 Key（公钥）与另一套服务器地址混配；
  - 若升级前未配置自建服务器，仍保持默认官方网络行为，不会注入任何额外配置。

---

## 二、升级建议与变更范围说明

- **桌面端用户（Windows / macOS / Linux）**：如果你使用了自建 ID / 中继 / API 服务器，建议升级到本版本，以提升后续版本覆盖升级与服务重启时的配置保留体验。
- **Android 端**：本版本未改动 Android 端功能或打包签名机制，已安装 `v1.5.0-mcp.20261223.1` 的用户无需专门更新。
- **辅助工具包**：`rustdesk-mcp-toolkit.zip` 与 `v1.5.0-mcp.20261223.1` 功能一致，仅随本次提交同步打包；如果你是从更早的 `v1.5.0-mcp.20261223` 跨版本升级，请同步更新该工具包，并留意上一版本移除的 `find_element`（改用 `find_ui_element`）与 `disconnect_session`（改用 `disconnect_device`）两个旧工具别名。

---

## 三、下载与安装提醒

| 平台 | 文件 | 说明 |
| --- | --- | --- |
| Windows x64 | `rustdesk-mcp-windows-x64-install.exe` | **请勿重命名**，保持 `install.exe` 后缀双击进入安装 |
| macOS Apple Silicon | `rustdesk-mcp-macos-arm64.app.zip` | 解压后拖入「应用程序」，固定证书签名覆盖升级免重复授权 |
| Linux x64 / ARM64 | `rustdesk-mcp-1.5.0-amd64.deb` / `arm64.deb`（及 `.tar.gz`） | 使用 `sudo apt install ./<deb 文件>` 安装，命令入口为 `rustdeskmcp` |
| Android ARM64 | `rustdesk-mcp-android-arm64.apk` | 仅作常规端使用，不支持 MCP 控制端（本版本无功能变更） |
| 辅助工具包 | `rustdesk-mcp-toolkit.zip` | 与 `v1.5.0-mcp.20261223.1` 功能一致（从 `20261223` 跨版本升级时建议同步更新） |

- 发布包未经发行公证、不走官方自动更新；下载后可使用附件中的 `SHA256SUMS.txt` 校验文件完整性。
