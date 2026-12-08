use std::{env, fs, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Chinese,
    English,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    System,
    Chinese,
    English,
}

impl Preference {
    pub fn load() -> Self {
        match path()
            .and_then(|path| fs::read_to_string(path).ok())
            .as_deref()
            .map(str::trim)
        {
            Some("zh-Hans") => Self::Chinese,
            Some("en") => Self::English,
            _ => Self::System,
        }
    }

    pub fn save(self) {
        let Some(path) = path() else { return };
        let Some(directory) = path.parent() else {
            return;
        };
        if fs::create_dir_all(directory).is_ok() {
            let token = match self {
                Self::System => "system",
                Self::Chinese => "zh-Hans",
                Self::English => "en",
            };
            let _ = fs::write(path, token);
        }
    }

    pub fn language(self) -> Language {
        match self {
            Self::Chinese => Language::Chinese,
            Self::English => Language::English,
            Self::System => {
                let locale = sys_locale::get_locale().unwrap_or_default();
                match locale.split(['-', '_']).next() {
                    Some("zh") => Language::Chinese,
                    _ => Language::English,
                }
            }
        }
    }
}

fn path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let root = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(target_os = "windows")]
    let root = PathBuf::from(env::var_os("APPDATA")?);
    #[cfg(target_os = "linux")]
    let root = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| PathBuf::from(value).is_absolute())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(root.join("PhoneMic/language"))
}

impl Language {
    pub fn text<'a>(self, chinese: &'a str) -> &'a str {
        if self == Self::Chinese {
            return chinese;
        }
        match chinese {
            "跟随系统" => "System language",
            "手机麦克风与摄像头" => "Phone microphone and camera",
            "在手机上打开 PhoneMic，点击「开始广播」。" => "Open PhoneMic on your phone and tap Start broadcasting.",
            "没有发现正在广播的手机。" => "No phones are broadcasting nearby.",
            "输入手机上显示的六位配对码。" => "Enter the six-digit code shown on your phone.",
            "手机正在发送声音。" => "Receiving audio from your phone.",
            "麦克风已暂停，连接保持。" => "Microphone paused. Phone is still connected.",
            "连接已结束。" => "Phone disconnected.",
            "手机未切换镜头。请查看手机端的摄像头状态。" => "Could not switch cameras. Check PhoneMic on your phone.",
            "正在收音" => "Mic live",
            "已暂停" => "Paused",
            "连接中" => "Connecting",
            "未连接" => "Disconnected",
            "断开连接" => "Disconnect",
            "取消连接" => "Cancel",
            "正在断开…" => "Disconnecting…",
            "打开主窗口" => "Open PhoneMic",
            "退出 PhoneMic" => "Quit PhoneMic",
            "正在退出…" => "Quitting…",
            "暂停麦克风" => "Pause mic",
            "恢复麦克风" => "Resume mic",
            "连接手机" => "Connect phone",
            "附近设备" => "Nearby devices",
            "搜索手机" => "Find phones",
            "六位配对码" => "Six-digit pairing code",
            "输入手机上的数字" => "Enter the code on your phone",
            "麦克风电平" => "Microphone levels",
            "手机输入" => "Phone input",
            "电脑输出" => "Computer output",
            "输出增益" => "Output gain",
            "连接详情" => "Connection details",
            "摄像头信号源" => "Camera source",
            "Wi‑Fi 可用" => "Wi-Fi available",
            "Wi‑Fi 未连通" => "Wi-Fi unavailable",
            "点对点 Wi‑Fi" => "Direct Wi-Fi",
            "点对点 Wi‑Fi（蓝牙配对）" => "Direct Wi-Fi (Bluetooth paired)",
            "点对点 Wi‑Fi 可用" => "Direct Wi-Fi available",
            "macOS 不支持此点对点 Wi‑Fi 模式" => "This direct Wi-Fi mode is unavailable on macOS",
            "此手机不支持并行点对点 Wi‑Fi" => "This phone does not support concurrent direct Wi-Fi",
            "点对点 Wi‑Fi 可尝试" => "Ready to try direct Wi-Fi",
            "正在建立独立的 Wi‑Fi 链路" => "Starting a separate Wi-Fi link",
            "等待手机加入直连网络" => "Waiting for the phone to join direct Wi-Fi",
            "正在验证点对点视频通路" => "Checking the direct video link",
            "点对点 Wi‑Fi 未建立" => "Could not establish direct Wi-Fi",
            "自动" => "Auto",
            "蓝牙" => "Bluetooth",
            "正在检测…" => "Checking…",
            "刷新信号源" => "Refresh sources",
            "当前 Wi‑Fi 已通过验证。" => "The local Wi-Fi connection is ready.",
            "将手机和电脑连接到同一个 Wi‑Fi 后刷新。" => "Connect both devices to the same Wi-Fi network, then refresh.",
            "若同一 Wi‑Fi 仍未连通，可让电脑连接手机热点。" => "If devices cannot reach each other, connect the computer to the phone’s hotspot.",
            "重新检测音频设备" => "Recheck audio devices",
            "测试虚拟输入" => "Test virtual input",
            "复制诊断" => "Copy diagnostics",
            "未知" => "Unknown",
            "等待画面" => "Waiting for video",
            "请选择手机" => "Select a phone",
            "摄像头" => "Camera",
            "正在切换镜头…" => "Switching cameras…",
            "正在接收画面…" => "Waiting for video…",
            "摄像头需要 Wi‑Fi 连接" => "The camera requires a Wi-Fi connection",
            "请在手机端开启摄像头" => "Turn on the camera on your phone",
            "前置" => "Front",
            "后置" => "Rear",
            "录制音频" => "Record audio",
            "输出调试" => "Monitor output",
            "停止监听" => "Stop monitoring",
            "在电脑扬声器或耳机中监听手机麦克风" => "Listen to the phone microphone through your computer’s speakers or headphones",
            "无法监听。请检查系统的扬声器或耳机输出。" => "Could not start monitoring. Check your system’s speaker or headphone output.",
            "监听已中断。请检查系统声音输出。" => "Monitoring stopped. Check your system audio output.",
            "录制视频" => "Record video",
            "停止录音" => "Stop audio recording",
            "停止录像" => "Stop video recording",
            "正在保存…" => "Saving…",
            "录制已保存" => "Recording saved",
            "打开文件夹" => "Open folder",
            "录制意外中止。" => "Recording stopped unexpectedly.",
            "录制尚未就绪。" => "Recording is not ready.",
            "录制期间没有收到麦克风音频。" => "No microphone audio was received during the recording.",
            "录制期间没有收到摄像头画面。" => "No camera frames were received during the recording.",
            "无法创建录制文件夹。" => "Could not create the recordings folder.",
            "磁盘写入跟不上，录制缺少部分画面或声音。" => "Storage was too slow. Some video or audio was skipped.",
            "系统蓝牙未响应，请重新搜索。" => "Bluetooth did not respond. Search again.",
            "蓝牙搜索超时，请重新搜索。" => "Bluetooth scan timed out. Search again.",
            "读取附近的手机超时，请重新搜索。" => "The phone search timed out. Search again.",
            "蓝牙扫描未能结束，请重新搜索。" => "Could not finish the Bluetooth scan. Search again.",
            "正在搜索附近的 PhoneMic 手机…" => "Finding nearby phones running PhoneMic…",
            "正在连接…" => "Connecting…",
            "蓝牙连接已中断，正在重连原手机…" => "Bluetooth disconnected. Reconnecting to the same phone…",
            "持续未收到手机音频，正在恢复连接…" => "Phone audio has stopped arriving. Reconnecting…",
            "暂未收到手机音频包" => "No phone audio packets are arriving",
            "正在重新查找选中的手机…" => "Looking for the selected phone again…",
            "正在发送 3 秒测试音。请观察电脑输出电平。" => "Playing a three-second test tone. Watch the computer output level.",
            "无信号" => "No signal",
            "PhoneMic 虚拟输入已就绪" => "PhoneMic virtual input is ready",
            "PhoneMic 输入将在连接时创建" => "PhoneMic input will appear when a phone connects",
            "未找到 PhoneMic 输入。请运行当前平台的 PhoneMic 安装包。" => "PhoneMic input was not found. Run the PhoneMic installer for this computer.",
            "PhoneMic 驱动已安装。请重启 Mac 以加载音频设备。" => "The PhoneMic driver is installed. Restart your Mac to load the input.",
            "找不到 PhoneMic 虚拟音频设备。请安装包含系统音频驱动的本机安装包。" => "PhoneMic virtual audio is missing. Run the installer that includes the audio driver.",
            "正在建立蓝牙连接并读取手机服务…" => "Connecting over Bluetooth…",
            "蓝牙连接超时，请重新搜索手机。" => "Bluetooth connection timed out. Search for the phone again.",
            "蓝牙连接准备已结束。" => "The prepared Bluetooth connection has closed.",
            "手机缺少 PhoneMic 音频服务。" => "The phone’s PhoneMic audio service is missing.",
            "正在等待原手机重新广播。" => "Waiting for the original phone to advertise again.",
            "PhoneMic 输出设备已中断" => "PhoneMic output disconnected",
            "PhoneMic 输出未收到测试信号。请重新检测驱动并检查系统输入。" => "PhoneMic received no test signal. Recheck the driver and system input.",
            "手机麦克风" => "Phone microphone",
            "无法访问系统蓝牙" => "Cannot access Bluetooth",
            "找不到蓝牙适配器" => "No Bluetooth adapter found",
            "蓝牙链路已建立，正在发现手机的音频服务…" => "Bluetooth connected. Finding the phone’s audio service…",
            "查询手机的 BLE 服务超时" => "The phone’s Bluetooth service did not respond",
            "手机缺少音频通道" => "The phone’s audio channel is missing",
            "手机缺少控制通道" => "The phone’s control channel is missing",
            "正在订阅加密音频。如果出现系统配对提示，请确认。" => "Opening the encrypted audio channel. Approve the system pairing prompt if it appears.",
            "等待系统蓝牙配对超时" => "System Bluetooth pairing timed out",
            "正在向手机验证配对码…" => "Verifying the pairing code…",
            "等待手机确认配对码超时" => "The phone did not confirm the pairing code",
            "手机拒绝了配对码。请核对六位数字和两端的版本。" => "The phone rejected the pairing code. Check the six digits and both app versions.",
            "配对码已通过，正在测量蓝牙音频包大小…" => "Pairing code accepted. Measuring Bluetooth packet size…",
            "蓝牙通道在测量音频包时关闭" => "Bluetooth disconnected during the packet test",
            "未收到手机的音频包大小测试" => "The phone’s packet test did not arrive",
            "正在测量蓝牙带宽，估算音频采样率…" => "Measuring Bluetooth bandwidth to estimate the audio sample rate…",
            "等待手机开始测速超时" => "The phone did not start the Bluetooth test in time",
            "等待手机开启麦克风超时" => "The phone did not start the microphone in time",
            "等待手机确认音频包大小超时" => "The phone did not confirm the audio packet size in time",
            "请更新手机 App 后重新连接已暂停的麦克风。" => "Update the phone app to reconnect while the microphone is paused.",
            "手机无法开启麦克风。请查看手机状态。" => "The phone could not start the microphone. Check PhoneMic on your phone.",
            "手机麦克风已开启，正在等待第一批音频…" => "The phone microphone is on. Waiting for audio…",
            "手机未完成麦克风操作。请查看手机端状态。" => "The phone could not change the microphone state. Check PhoneMic on your phone.",
            "手机未切换摄像头通路。" => "The phone could not switch camera sources.",
            "手机未切换镜头。" => "The phone could not switch cameras.",
            "PhoneMic 音频输出中断。请点击重新检测音频设备。" => "PhoneMic audio output stopped. Recheck the audio devices.",
            "手机蓝牙连接已中断。" => "The phone’s Bluetooth connection dropped.",
            "已收到手机音频。在会议软件中选择 PhoneMic 输入。" => "Receiving phone audio. Select PhoneMic in your meeting app.",
            other => other,
        }
    }

    pub fn message(self, value: &str) -> String {
        value
            .split(": ")
            .map(|part| self.text(part))
            .collect::<Vec<_>>()
            .join(": ")
    }
}
