# KomiraChat

基于 **`matrix-rust-sdk` (`0.20.0`)** 与 **`Slint` (`1.19.1`)** 构建的现代 Matrix 桌面客户端，面向自部署 **Tuwunel**（以及所有支持 MSC4186 Simplified Sliding Sync 的 Matrix Homeserver）打造。

## 核心特性

- **双消息布局一键切换**（顶部工具栏与设置面板实时切换并自动持久化）：
  - **气泡模式（Bubble）**：类 Element X / Telegram，现代圆角气泡、本人靠右、对方靠左、连续消息合并。
  - **紧凑模式（Compact）**：类 Cinny / Discord，高信息密度左对齐信息流、悬停高亮与快捷操作。
- **深浅双主题与完整应用设置**：内置双栏 Apple 极简风应用设置（账户昵称与头像管理、深浅主题、四档消息字号实时缩放、12/24 小时制、连续消息合并与状态事件过滤、Markdown/历史分页/图片自动加载、正在输入与已读回执隐私控制、E2EE 设备指纹与密钥恢复状态、本地存储与缓存清理），所有偏好自动持久化。
- **Tuwunel & Matrix 2.0 同步**：
  - 使用 `matrix-sdk-ui` 的 `SyncService` + `RoomListService`（原生 MSC4186 Simplified Sliding Sync）与 `Timeline`。
  - 支持用户名/密码登录、本地 SQLite 状态与加密存储、会话自动持久化恢复。
  - 独立后台 Tokio 多线程 Runtime 与 Slint 主事件循环完全解耦，零卡顿。
- **完整日常聊天与 E2EE 支持**：
  - 房间搜索、按「全部 / 未读 / 邀请」筛选、接受/拒绝邀请、加入公开房间、创建加密/非加密房间、离开房间。
  - 收发 Markdown 文本消息、回复（Reply）、表情回应（Reaction）、撤回（Redact）、历史消息分页加载。
  - 头像与图片消息异步下载解码与内存缓存。
  - 内置端到端加密（Olm/Megolm）与 **恢复密钥（Recovery Key）** 解锁弹窗。

- **托盘与后台运行**：
  - 系统托盘图标（左键显示主窗口，菜单含「显示主窗口 / 退出」）；关闭窗口可最小化到托盘并在后台持续同步。
  - 设置 →「通用与启动」提供三个开关：**关闭窗口时最小化到托盘**、**开机自启动**、**静默启动**（启动时仅驻留托盘）。
  - 单实例保护：重复启动会唤起已运行实例的主窗口。Linux 下若桌面无托盘宿主（如未装 AppIndicator 扩展的 GNOME），将自动回退为「关闭即退出」且忽略静默启动。

## 编译与运行

已提供一键脚本 `./build.sh`（自动读取 `Cargo.toml` 中的版本号）：

```bash
# 编译优化后的 release 可执行文件（默认 Skia 渲染器）
./build.sh

# 编译 release 并直接运行
./build.sh -r

# 运行 Clippy 静态检查与单元测试
./build.sh -t

# 查看全部脚本选项
./build.sh --help
```

## 数据与配置目录

遵循 XDG 标准目录规范：
- **配置偏好**（主题、布局、字号、时间格式、消息与隐私开关等）：`~/.config/komirachat/preferences.json`
- **登录会话与 SQLite 加密存储**：`~/.local/share/komirachat/`
