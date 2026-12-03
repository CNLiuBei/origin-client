# Origin

在 iPhone、iPad 和 Mac 上连接自己的媒体服务器，浏览片库并播放。支持 Jellyfin、Emby、Plex 和飞牛影视。

观看进度、已看和收藏由媒体服务器保存。Origin 自己保管的是服务器列表、登录状态和播放设置。

## 功能

- 局域网里可以发现 Jellyfin、Emby、飞牛影视和 Plex，选中后只需登录。没有出现的服务器，手动填写地址。
- 服务器页列出已添加的服务器。每张卡片显示当前线路、在线状态和延迟。点一张卡片就切换到这台服务器。
- 每台服务器可以单独关掉「在首页和媒体库显示」。关掉后，它不出现在首页、媒体库和搜索里。一台连不上或被关掉，不影响其他服务器。
- 首页同时展示打开了显示的服务器。
- 所有内容都用 FFmpeg 内核直接播放，MKV、DTS、ASS、PGS 字幕和外挂字幕都不用转码。FFmpeg 也解不了的格式（见下文）才请服务器转码。
- 可以记住播放位置、自动播下一集，并设置倍速、快进快退、音轨和字幕。FFmpeg 内核可以调整字幕字号、颜色、底边距和半透明背景。
- 影片信息可以用 TMDB 补充 Logo、预告片、标语和演员头像。
- 影片可以下载到本机离线看。下载的文件不参与同步。
- 服务器可以添加备用线路。也可以给服务器加上本机认证，打开前用 Face ID 或密码确认。
- 设置按播放、音频与字幕、元数据、同步、存储、关于分组。还没有添加服务器时也可以进入设置。

![Mac 首页：海报和继续观看](docs/mac-home.jpg)

![Mac 服务器：当前线路、在线状态和延迟](docs/mac-servers.png)

![iPhone 服务器](docs/iphone-servers.jpg)

![设置：播放、音频与字幕、元数据、同步、存储、关于](docs/iphone-settings.jpg)

## 同步

同一网络下的 iPhone、iPad、Mac 可以打开「局域网实时同步」。服务器、登录状态和播放设置的改动会马上送到其他设备，不经过 iCloud。每台设备第一次要配对：两台都打开这个开关，在「附近的设备」里点对方的名字，两边核对同一组 6 位数字后允许。退出配对后，这台设备离开同步组，其他设备之间照常同步。

已配对并且当前连着的设备之间可以接着播放。播放器里选「在其他设备上播放」，对方从当前这一秒继续，本机停止。对方需要有同一台服务器。iPhone 和 iPad 要开着 Origin 才能收到。

观看进度、已看和收藏仍由媒体服务器保存。

![同步：局域网实时同步、已连接的设备、附近的设备和 iCloud](docs/iphone-sync.jpg)

打开 iCloud 同步后，同一 Apple 账号下的设备也会同步服务器、登录令牌和播放设置。各设备仍各自选择当前服务器。没有 iCloud 键值存储权限时，同步改走 iCloud 钥匙串。系统设置里需要打开 iCloud 钥匙串，服务器和播放设置才会到其他设备。

## 下载

每次推送到 main，GitHub Actions 会编译一次，结果放在 Releases 的「最新构建」里。推送 `v` 开头的标签时发正式版。

- iPhone / iPad：`Origin-iOS.ipa` 没有签名，用爱思助手、Sideloadly 或 AltStore 签名安装。
- Mac：`Origin-macOS.zip` 是通用版，Intel 和 Apple 芯片都能用。解压后拖进「应用程序」。第一次打开如果被拦，到「系统设置 → 隐私与安全性」点「仍要打开」。

本机可以用 `scripts/ci-build.sh` 打出同样的包，放在 `build/dist`。

## 环境

- Xcode，以及 iOS 26、macOS 26 SDK
- [XcodeGen](https://github.com/yonaskolb/XcodeGen)
- [Rust](https://rustup.rs)，用来编译跨平台核心。缺的编译目标会自动安装
- 网络。首次执行会克隆 KSPlayer 2.3.4、FFmpegKit 6.1.4 和 FFmpeg 9.1 源码

## 编译

```sh
scripts/bootstrap.sh
open Origin.xcodeproj
```

工程文件由 `project.yml` 生成，不放进仓库。依赖在 `Vendor/`，同样不放进仓库。对 KSPlayer 的修改放在 `patches/KSPlayer.patch`，`bootstrap.sh` 会自动打上。

FFmpegKit 自带的是 FFmpeg 6.1，而且只编进了一部分格式。`scripts/build-ffmpeg.sh` 把它换成 FFmpeg 9.1（版本号写在脚本开头），打开自带的全部解码器和解封装器，重编后替换进 `Vendor/FFmpegKit`。`bootstrap.sh` 和安装脚本会自动调用，首次约需十几分钟。KSPlayer 为新版 FFmpeg 做的适配在 `patches/KSPlayer.patch`，对 FFmpeg 本身的修改在 `patches/ffmpeg.patch`。

H.266/VVC 由 FFmpeg 自带的解码器播放，AVS3 由 uavs3d 播放，8 位的 AVS2 由 davs2 播放。蓝光 ISO 通过 libbluray 直接读服务器上的镜像文件，只播正片，没有菜单，加密的原盘放不了；飞牛影视不提供镜像文件，Plex 不支持 ISO。10 位的 AVS2、AC-4、MPEG-H 3D 音频、DVD 镜像和原盘文件夹本机放不了，播放时会请服务器转码；服务器不支持转码（飞牛影视）时这几类仍然无法播放。

TMDB 的 Read Access Token 写在 `Config/Secrets.xcconfig`。这个文件被 git 忽略。没有它也能编译和播放，只是不会去拉 TMDB 的补充信息。示例在 `Config/Secrets.example.xcconfig`。

Xcode 里运行 Origin（iPhone / iPad）或 OriginMac。

## 跨平台核心

和界面、系统框架无关的逻辑放在 `core/origin-core`，用 Rust 写，以后别的平台可以直接复用。Swift 这边只剩界面和要靠系统才能做的事。

在核心里的：

- 数据模型，以及 Jellyfin、Emby、飞牛、Plex、TMDB 的全部接口：拼请求、解析返回、整理成统一的条目
- 服务器地址的判断和改写，登录请求头按服务器和路径的匹配，音轨与字幕语言的识别
- 服务器列表（`AccountStore`）：增删改、排序、当前服务器、默认首页、加密服务器的解锁状态
- 设置项（`SettingsStore`）：默认值、取值范围、每一项的修改时间
- iCloud 同步的整个流程（`SyncEngine`）：什么时候推、什么时候拉、怎么合并、令牌怎么存
- 局域网同步（`LanHub`）：配对握手、加密、消息格式，以及连谁、何时重连、何时广播的状态机。核心给出动作列表，平台照着执行
- 线路选择（`RouteTable`）、播放方式和起播位置的判断、下载文件的命名

换一个平台要写的：

- 界面和播放器
- 几个接口的实现：`KeyValueStore`（本地偏好）、`SecretStore`（钥匙串）、`CloudStore`（云端键值存储）、`HttpTransport`（发请求）、`RouteProber`（探测线路是否可达）
- 局域网的发现和连接：把发现的设备、收到的数据交给 `LanHub`，再执行它返回的动作
- 下载任务的排队和后台传输，目前还在 Swift 里（`DownloadManager`）
- 定时和防抖：核心不自己计时，时间由平台传进去

Apple 平台上这一层在 `PlatformStore.swift`、`CoreBridge.swift`、`CloudSync.swift`、`LANSync.swift`。核心自己不联网，请求交给平台发，证书和线路切换仍然走系统的网络栈。

同步数据和配对消息的格式与迁移之前一致，新旧版本可以互通，`OriginCoreTests` 里用 CryptoKit 和 Foundation 的编码器对过。

`scripts/build-core.sh` 把它编成 `core/apple/OriginCore/OriginCoreFFI.xcframework`，并用 [UniFFI](https://mozilla.github.io/uniffi-rs/) 生成 Swift 绑定。`bootstrap.sh` 和安装脚本会自动调用，Rust 源码没变时跳过。改了 `core/` 之后在 Xcode 里编译前，先手动跑一次这个脚本。

```sh
cd core && cargo test
xcodebuild -project Origin.xcodeproj -scheme OriginCoreTests -destination platform=macOS test
```

## 许可

播放使用 [KSPlayer](https://github.com/kingslay/KSPlayer) 和 FFmpeg，二者为 GPL-3.0。本仓库源码同样按 GPL-3.0 提供。

影片资料来自 TMDB。Origin 使用 TMDB API，但没有获得 TMDB 的认可或认证。

## 支持作者

Origin 免费使用。如果它帮你看完了一部片，可以用微信扫下面的码支持作者。

![微信赞赏，账户名喜欢可爱](打赏码.JPG)
