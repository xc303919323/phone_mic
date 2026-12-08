# 构建 PhoneMic

桌面端用 Rust 接收 Android 或 iPhone 的麦克风音频，并向会议、录音等应用提供系统输入 **PhoneMic**。麦克风通过加密的 BLE GATT 连接传输。摄像头在局域网可达时使用加密的本地 TCP 视频通路，也可使用蓝牙低清预览。音频和预览画面在内存中处理。

运行和诊断步骤见 [项目说明](../README.md)。从项目根目录运行以下构建命令。

| 平台 | 构建方式与依赖 |
| --- | --- |
| macOS 13+ | `./scripts/build-macos.sh`。需要 Rust、Python 3 和 Apple Command Line Tools。安装包同时安装桌面端和 PhoneMic HAL 驱动。Rust 装好两个 macOS 目标时会构建双架构桌面端。 |
| Linux | `./scripts/build-linux.sh`。运行依赖 BlueZ 和 PipeWire-Pulse 或 PulseAudio。Debian/Ubuntu 构建依赖 `libdbus-1-dev` 和 `libpulse-dev`。桌面端连接时创建虚拟输入，断开时移除。当前 x86_64 成品要求 glibc 2.36 或更新版本。 |
| Windows | 用 `desktop/Cargo.toml` 构建桌面端。`drivers/windows/Build-Driver.ps1` 用 WDK 和 Microsoft Windows Driver Samples 的 `bc620750290b6bd463a8168ade5e54255ab9cac7` 构建 WaveRT 驱动。发布安装包前还需要 Microsoft 驱动签名及 Windows 真机验证。 |
| Android 8+ | 在 Mac 上运行 `./scripts/build-android.sh`，使用 Android SDK Platform 35、Build-Tools 35.0.1 和 JDK 17 或更新版本。手机需支持 BLE Peripheral 广播。 |
| iPhone | 用 Xcode 打开 `mobile/ios/PhoneMic.xcodeproj`，选择开发团队，构建并试装到 iOS 16+ 真机。真机安装需要相应的 Apple 签名。 |

macOS 的当前 `.pkg` 供本机测试。公开分发前需要 Developer ID 签名和公证。Android 构建会复用 `.local/android/debug.keystore`，保留该文件可让新 APK 覆盖更新原有的本地版本。

桌面程序的 `scan`、`connect`、`status` 和 `test-output` 参数分别用于扫描、连接、检查虚拟输入和发送本地测试音。

在已安装对应平台构建依赖的环境中，可以运行桌面端测试。

```sh
cargo test --locked --manifest-path desktop/Cargo.toml
```

## 协议

BLE 服务 UUID 为 `a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45e`。结尾 `45f` 是加密通知音频特征，`460` 是加密写入控制特征。电脑先订阅，再写入 `PM3:<六位配对码>`。手机一次只发送给一台已通过配对码校验的电脑。连续五次错误会停止当前广播。

验证配对码后，手机发出以 `PM3!` 和 `0xff` 开头的探测通知，最大 512 字节。电脑通过 `TEST:<实际接收字节数>` 确认大小，随后用手机发来的 `PM3?` 测试通知测量实际传输速度，并以 `RATE:<采样率>` 从 4、6、8、12、16 kHz 中选择合适的语音采样率。手机收到采样率后启动麦克风。

音频包为单声道，携带小端 16 位序号、小端 16 位预测样本、8 位 IMA ADPCM 索引和低半字节在前的样本数据。各包可独立解码。暂停使用 `PAUSE`，恢复使用 `RESUME`，手机分别以 `PM3PAUSE` 和 `PM3LIVE` 回报状态。暂停期间以 `PING` 检查连接。手机切到后台时，麦克风保持当前状态。

桌面在已认证的 BLE 通道里发送局域网地址、会话密钥、信号源选择和蓝牙视频带宽配置。局域网连接使用 AES‑128‑GCM 验证和加密每条记录，视频采用独立的 1280×720 JPEG 帧。发送端只保留最新帧，以限制拥堵带来的延迟。蓝牙回退使用带色度的压缩缩略图，音频包优先发送。摄像头只有在手机端主动开启后才传画面。

桌面界面随程序提供 [Noto Sans CJK SC](../assets/fonts/OFL-NotoSans.txt)，用于统一不同平台上的中英文排版。
