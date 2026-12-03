# Bug 与安全检查记录

日期：2026-11-30。检查对象为当前工作区，包括开始时已有的未提交修改。

本轮检查了账号与凭据、HTTP/TLS 和线路切换、局域网配对、iCloud 合并、下载、播放生命周期、调试接口及构建配置。保留已有修改，未升级第三方库、提交代码或连接用户的真实媒体账号。

## 已修复的问题

| 优先级 | 问题与影响 | 修复位置 |
| --- | --- | --- |
| P1 | 配对发起端在核对数字前就发送已有同步组密钥，假设备可在用户确认前取得密钥 | `LANSync.swift`、`LANPairingAuthorization.swift` |
| P1 | 同域名下的其他反代路径会收到媒体令牌；路径大小写与编码形式的 `..` 也没有正确隔离 | `MediaRequestAuth.swift` |
| P1 | 同址多账号覆盖令牌；删除账号后鉴权登记仍存在，迟到的旧客户端也可能覆盖新令牌 | `MediaRequestAuth.swift`、`AppModel.swift` 与媒体客户端登记点 |
| P1 | 多个域名共用 IP 时，全局 IP→域名映射会串用 Host 和证书身份 | `DirectDNS.swift` |
| P2 | 调试 HTTP 接口解析空 Content-Length 时下标越界；缺少长度上限与不完整请求超时 | `ControlHTTP.swift`、`ControlServer.swift` |
| P2 | 本机调试接口未检查 Origin、Host 和 Fetch Metadata，存在浏览器跨站调用及 DNS rebinding 风险 | `ControlHTTP.swift` |
| P2 | 关闭同步期间删除的服务器，重新开启 KVS 同步后未向旧远端记录上传删除墓碑 | `CloudSync.swift` |
| P2 | 自动下一集、旧媒体失败通知、续播跳转完成回调可能在关闭或换集后继续操作播放器 | `NativePlayerController.swift` |
| P2 | 主线路与备用线路反代路径不同，播放、字幕、下载仍沿用旧路径 | `DirectDNS.swift`、`PlayerPresenter.swift`、`AppModel.swift` |
| P2 | 迟到的下载进度通知可能把暂停状态改回下载中；证书例外按整个主机登记，未区分线路 | `DownloadManager.swift`、`MediaRequestAuth.swift` |
| P2 | 钥匙串同步写入失败被本机写入成功掩盖，状态可能误报成功 | `Keychain.swift` |

配对改为双端确认后交换密钥，并以发送方角色和消息用途作为 AEAD 附加认证数据，拒绝确认反射和 reveal/offer/done 密文替换。配对协议升级至 v2，旧版本设备需要更新后才能重新配对。

域名保留在 URL 中，由系统处理 DNS、IPv4/IPv6、代理、SNI 与证书验证。用户直接填写的字面 IP 继续保留绕代理连接。

图片 URL 使用本机账号标识隔离同址多账号缓存；该标识位于 fragment，构造网络请求时移除。无法确认所属账号的歧义 URL 不再猜测令牌。下载使用记录中的服务器标识明确选择凭据。

## 本轮文件职责

| 文件 | 修改职责 |
| --- | --- |
| `Origin/Core/Services/MediaRequestAuth.swift` | 路径与账号隔离、令牌生命周期、URL 本机账号标记 |
| `Origin/Core/Services/DirectDNS.swift` | 域名身份保留、备用线路资源路径转换 |
| `Origin/Core/Services/JellyfinClient.swift` | 账号鉴权登记、封面归属标记 |
| `Origin/Core/Services/PlexClient.swift` | 账号鉴权登记、封面归属标记 |
| `Origin/Core/Services/MediaServerClient.swift` | 连接准备时登记所属账号 |
| `Origin/Core/Services/Keychain.swift` | 返回真实的同步写入结果 |
| `Origin/Core/Stores/AppModel.swift` | 撤销与激活鉴权、转换下载线路 |
| `Origin/Core/Stores/CloudSync.swift` | 上传本机删除墓碑 |
| `Origin/Core/Stores/DownloadManager.swift` | 按任务所属账号鉴权、保护暂停状态 |
| `Origin/Core/Stores/LANSync.swift` | 双端确认、版本检查与密钥交换流程 |
| `Origin/Core/Stores/LANPairingAuthorization.swift`（新增） | 密钥交换的授权和消息认证边界 |
| `Origin/Features/Player/NativePlayerController.swift` | 拒绝过期媒体与会话回调 |
| `Origin/Features/Player/PlayerPresenter.swift` | 凭据归属、播放与字幕线路转换 |
| `OriginMac/Debug/ControlServer.swift` | 请求异常响应与连接超时 |
| `OriginMac/Debug/ControlHTTP.swift`（新增） | 有界 HTTP 解析、来源检查和响应编码 |
| `OriginCoreTests/*.swift`（新增 4 文件） | 真实生产辅助代码的安全与线路回归测试 |
| `OriginUITests/OfflineSmokeTests.swift`（新增） | 无真实服务器依赖的启动和添加页验证 |
| `project.yml` | 增加独立 macOS 核心测试目标 |

原有大文件已超过 200 行，本轮保留局部修改以避免无关重构；新增 Swift 文件均小于 200 行。

## 验证

- `git diff --check`：通过。
- `OriginCoreTests`：14 个测试方法，含参数化用例；覆盖双端确认、反射/消息替换、无关路径、编码穿越、同址账号、删除后迟到任务、旧令牌、HTTP 格式/来源/大小、域名保留和线路路径转换。
- `OriginUITests/OfflineSmokeTests`：独立 iPhone 17 Pro / iOS 26.5 模拟器执行 1 项，通过；已导出并查看页面截图。
- iOS Debug 应用与原有 UI 测试目标编译通过；macOS Debug 编译通过。
- Release 打包结果与最终测试结果见本记录末尾的最终验证补记。
- 项目未配置 SwiftLint 或独立 lint 命令，使用编译诊断和 diff 检查；没有为通过检查引入新的 lint 工具。

测试日志保存在 `build/bug-review-*`，测试结果包保存在 `build/bug-review-tests/Logs/Test/` 和 `build/audit-ios/Logs/Test/`。

## 保留的风险与验证边界

- 当前应用支持用户指定的 HTTP 媒体服务器，并允许用户主动打开自签名证书选项。使用 HTTP 或关闭证书校验时，网络上的密码和令牌仍可能被截获；本轮保留这些 NAS 兼容功能。
- 项目没有 `PrivacyInfo.xcprivacy`，生产代码使用 UserDefaults。若准备通过 App Store 分发，需要补齐 Required Reason API 隐私声明，并审查第三方库清单。
- KSPlayer/FFmpegKit 仍有既有的并发、弃用 API 与二进制链接警告。本轮未升级或全面审计第三方解码器，也没有据此断言存在可利用的特定 CVE。
- 未使用真实 Jellyfin、Emby、Plex、飞牛服务器账号，也未进行两台真机配对、iCloud 跨设备传播、后台下载恢复和真实音视频播放端到端测试；这些场景仍需真实设备与服务环境回归。
- 开始检查时已有 19 个已修改文件。工作期间还检测到搜索页面与签名脚本出现其他改动；这些文件不是本轮编辑内容，予以保留。

以上检查不能证明项目不存在其他缺陷。
