mod camera;
mod codec;
mod direct;
mod gain;
mod lang;
mod recording;
mod sink;
mod ui;

use anyhow::{bail, Context, Result};
use btleplug::api::{
    Central, Manager as _, Peripheral as _, ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use crossbeam_queue::ArrayQueue;
use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Instant};
use uuid::{uuid, Uuid};

const SERVICE: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45e");
const AUDIO: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45f");
const CONTROL: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb460");
const PROBE: &[u8] = b"PM3!\xff";
const RATE_TEST: &[u8] = b"PM3?\xff";
const METER_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
    Live,
    Paused,
}

enum Command {
    Capture(Capture),
    CameraSource(camera::Preference),
    CameraLens(camera::Lens),
    RefreshSources,
}

impl Capture {
    fn command(self) -> &'static [u8] {
        match self {
            Self::Live => b"RESUME",
            Self::Paused => b"PAUSE",
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Peaks {
    phone: f32,
    virtual_mic: f32,
}

#[derive(Clone, Copy, Default)]
struct Levels {
    packets: u64,
    dropped: u64,
    samples: u64,
    samples_per_second: u64,
    source_rate: u32,
    packet_bytes: usize,
    input_peak: f32,
    output_frames: u64,
    output_peak: f32,
}

impl Levels {
    fn input_text(self) -> String {
        format!(
            "手机 → 电脑：{} 个音频包，{} 个样本，峰值 {}，丢包 {}\n每包 {} 字节 · 当前接收 {} / {} 样本/秒",
            self.packets,
            self.samples,
            dbfs(self.input_peak),
            self.dropped,
            self.packet_bytes,
            self.samples_per_second,
            self.source_rate
        )
    }

    fn output_text(self) -> String {
        format!(
            "电脑 → PhoneMic：已输出 {} 帧，峰值 {}",
            self.output_frames,
            dbfs(self.output_peak)
        )
    }
}

#[derive(Clone, Copy)]
enum Feedback {
    Stage(&'static str),
    Audio(Levels),
    Meter(Peaks),
    Capture(Capture),
    ControlError(&'static str),
    CameraError(&'static str),
}

fn dbfs(peak: f32) -> String {
    if peak < 0.0001 {
        "无信号".into()
    } else {
        format!("{:.0} dBFS", 20.0 * peak.log10())
    }
}

fn release_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!("v{}", version.strip_suffix(".0").unwrap_or(version))
}

fn main() -> Result<()> {
    if let Some(command) = std::env::args().nth(1) {
        if command == "--version" {
            println!("PhoneMic {}", release_version());
            return Ok(());
        }
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(terminal(&command));
    }
    ui::run()
}

async fn terminal(command: &str) -> Result<()> {
    if command == "status" {
        let route = sink::probe();
        println!("{}", route.state.label());
        if let Some(default) = route.default_input {
            println!("系统默认输入：{default}");
        }
        return Ok(());
    }
    if command == "test-output" {
        let (frames, peak) = test_output(|_| {}).await?;
        println!("已向 PhoneMic 输出 {frames} 帧测试音，峰值 {}", dbfs(peak));
        return Ok(());
    }
    if command != "scan" && command != "connect" {
        bail!("用法：phone-mic [--version | scan | connect | status | test-output]");
    }
    println!("请在手机上打开 PhoneMic，然后开始广播。正在查找附近的手机…");
    let phones = scan().await?;
    if phones.is_empty() {
        bail!("没有发现正在广播 PhoneMic 服务的手机。请保持手机 App 在前台再试。");
    }
    for (index, (name, _)) in phones.iter().enumerate() {
        println!("{}  {name}", index + 1);
    }
    if command == "scan" {
        return Ok(());
    }
    let index = if phones.len() == 1 {
        0
    } else {
        read_line("输入设备编号：")?
            .parse::<usize>()?
            .checked_sub(1)
            .filter(|&index| index < phones.len())
            .context("设备编号超出范围")?
    };
    let (name, phone) = &phones[index];
    let code = read_line("输入手机上的六位配对码：")?;
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        bail!("配对码需要是六位数字。");
    }

    println!("正在连接 {name}。若系统弹出蓝牙配对确认，请核对后确认。");
    let (_sender, receiver) = mpsc::channel(1);
    connect(
        phone,
        &code,
        &gain::Gain::default(),
        Arc::new(camera::Inbox::default()),
        receiver,
        |event| match event {
            Feedback::Stage(status) => println!("{status}"),
            Feedback::Audio(levels) => {
                println!("{}\n{}", levels.input_text(), levels.output_text())
            }
            Feedback::Meter(_) => {}
            Feedback::Capture(Capture::Paused) => println!("麦克风已暂停。"),
            Feedback::Capture(Capture::Live) => println!("麦克风已开启。"),
            Feedback::ControlError(message) | Feedback::CameraError(message) => {
                println!("{message}")
            }
        },
        &mut std::future::pending(),
    )
    .await
}

async fn connect(
    phone: &Peripheral,
    code: &str,
    gain: &gain::Gain,
    camera: Arc<camera::Inbox>,
    commands: mpsc::Receiver<Command>,
    report: impl Fn(Feedback),
    cancel: &mut (impl std::future::Future<Output = ()> + Unpin),
) -> Result<()> {
    let route = sink::probe().state;
    if !route.available() {
        bail!("{}", route.label());
    }
    let result = tokio::select! {
        _ = cancel => Ok(()),
        result = run_connected(phone, code, gain, camera, commands, report) => result,
    };
    if let Some(control) = phone
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == CONTROL)
    {
        let _ = timeout(
            Duration::from_secs(2),
            phone.write(&control, b"STOP", WriteType::WithResponse),
        )
        .await;
    }
    let _ = timeout(Duration::from_secs(2), phone.disconnect()).await;
    result
}

async fn run_connected(
    phone: &Peripheral,
    code: &str,
    gain: &gain::Gain,
    camera: Arc<camera::Inbox>,
    commands: mpsc::Receiver<Command>,
    report: impl Fn(Feedback),
) -> Result<()> {
    report(Feedback::Stage("正在建立蓝牙连接并读取手机服务…"));
    timeout(Duration::from_secs(45), phone.connect())
        .await
        .context("蓝牙连接超时")??;
    stream(phone, code, gain, camera, commands, report).await
}

async fn test_output(show_peak: impl Fn(f32)) -> Result<(u64, f32)> {
    let samples = Arc::new(ArrayQueue::new(3200));
    let meter = Arc::new(sink::OutputMeter::default());
    let _mic = sink::VirtualMic::start(samples.clone(), meter.clone(), codec::RATE)?;
    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let cycle = std::f32::consts::TAU * 440.0 / codec::RATE as f32;
    let mut peak: f32 = 0.0;
    for block in 0..150 {
        ticker.tick().await;
        if meter.failed() {
            bail!("PhoneMic 输出设备已中断");
        }
        for index in 0..320 {
            samples.force_push(((block * 320 + index) as f32 * cycle).sin() * 0.08);
        }
        if block % 4 == 3 {
            let (_, recent_peak) = meter.snapshot();
            show_peak(recent_peak);
            peak = peak.max(recent_peak);
        }
    }
    sleep(Duration::from_millis(200)).await;
    let (frames, last_peak) = meter.snapshot();
    let peak = peak.max(last_peak);
    if frames == 0 || peak < 0.01 {
        bail!("PhoneMic 输出未收到测试信号。请重新检测驱动并检查系统输入。");
    }
    Ok((frames, peak))
}

fn read_line(prompt: &str) -> Result<String> {
    use std::io::{self, Write};
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

async fn discover(adapter: &Adapter) -> Result<Vec<(String, Peripheral)>> {
    let started = timeout(
        Duration::from_secs(5),
        adapter.start_scan(ScanFilter {
            services: vec![SERVICE],
        }),
    )
    .await
    .context("蓝牙搜索超时，请重新搜索。");
    let found = async {
        started??;
        sleep(Duration::from_secs(5)).await;
        let mut phones = Vec::new();
        for phone in adapter.peripherals().await? {
            let Some(properties) = phone.properties().await? else {
                continue;
            };
            if properties.services.contains(&SERVICE) {
                phones.push((
                    properties.local_name.unwrap_or_else(|| "手机麦克风".into()),
                    phone,
                ));
            }
        }
        Ok::<_, anyhow::Error>(phones)
    };
    let result = timeout(Duration::from_secs(10), found).await;
    let stopped = timeout(Duration::from_secs(2), adapter.stop_scan()).await;
    let mut phones = result.context("读取附近的手机超时，请重新搜索。")??;
    stopped.context("蓝牙扫描未能结束，请重新搜索。")??;
    phones.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(phones)
}

async fn scan() -> Result<Vec<(String, Peripheral)>> {
    let adapter = system_adapter().await?;
    discover(&adapter).await
}

async fn system_adapter() -> Result<Adapter> {
    let manager = Manager::new().await.context("无法访问系统蓝牙")?;
    manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .context("找不到蓝牙适配器")
}

async fn stream(
    phone: &Peripheral,
    code: &str,
    gain: &gain::Gain,
    camera: Arc<camera::Inbox>,
    mut commands: mpsc::Receiver<Command>,
    report: impl Fn(Feedback),
) -> Result<()> {
    report(Feedback::Stage("蓝牙链路已建立，正在发现手机的音频服务…"));
    timeout(Duration::from_secs(10), phone.discover_services())
        .await
        .context("查询手机的 BLE 服务超时")??;
    let characteristics = phone.characteristics();
    let audio = characteristics
        .iter()
        .find(|c| c.uuid == AUDIO)
        .context("手机缺少音频通道")?;
    let control = characteristics
        .iter()
        .find(|c| c.uuid == CONTROL)
        .context("手机缺少控制通道")?;
    let mut notifications = phone.notifications().await?;
    report(Feedback::Stage(
        "正在订阅加密音频。如果出现系统配对提示，请确认。",
    ));
    timeout(Duration::from_secs(30), phone.subscribe(audio))
        .await
        .context("等待系统蓝牙配对超时")??;
    report(Feedback::Stage("正在向手机验证配对码…"));
    timeout(
        Duration::from_secs(8),
        phone.write(
            control,
            format!("PM3:{code}").as_bytes(),
            WriteType::WithResponse,
        ),
    )
    .await
    .context("等待手机确认配对码超时")?
    .context("手机拒绝了配对码。请核对六位数字和两端的版本。")?;
    report(Feedback::Stage("配对码已通过，正在测量蓝牙音频包大小…"));
    let packet_bytes = timeout(Duration::from_secs(7), async {
        while let Some(item) = notifications.next().await {
            if item.uuid == AUDIO
                && (20..=codec::MAX_PACKET).contains(&item.value.len())
                && item.value.starts_with(PROBE)
            {
                return Ok(item.value.len());
            }
        }
        bail!("蓝牙通道在测量音频包时关闭");
    })
    .await
    .context("未收到手机的音频包大小测试")??;
    report(Feedback::Stage("正在实测蓝牙速度，选择合适的语音采样率…"));
    let test = format!("TEST:{packet_bytes}");
    let (_, capacity) = tokio::try_join!(
        async {
            timeout(
                Duration::from_secs(8),
                phone.write(control, test.as_bytes(), WriteType::WithResponse),
            )
            .await
            .context("等待手机开始测速超时")??;
            Ok(())
        },
        measure_throughput(&mut notifications, packet_bytes),
    )?;
    let source_rate = [codec::RATE, 12000, 8000, 6000, 4000]
        .into_iter()
        .find(|&rate| f64::from(rate) <= capacity * 0.86)
        .with_context(|| format!("蓝牙实测速率约 {capacity:.0} 样本/秒，无法连续传送语音。"))?;
    let samples = Arc::new(ArrayQueue::new((source_rate * 3 / 10) as usize));
    let meter = Arc::new(sink::OutputMeter::default());
    let _mic = sink::VirtualMic::start(samples.clone(), meter.clone(), source_rate)?;
    timeout(
        Duration::from_secs(8),
        phone.write(
            control,
            format!("RATE:{source_rate}").as_bytes(),
            WriteType::WithResponse,
        ),
    )
    .await
    .context("等待手机开启麦克风超时")?
    .context("手机无法开启麦克风。请查看手机状态。")?;
    camera.recordings.set_sample_rate(source_rate);
    report(Feedback::Stage("手机麦克风已开启，正在等待第一批音频…"));
    let mut capture = Capture::Live;
    report(Feedback::Capture(capture));

    let spare = ((capacity * 0.90 - f64::from(source_rate)) / 2.0).clamp(0.0, 4000.0) as u32;
    let (budget, paused_budget) = if packet_bytes >= 40 {
        (
            if spare >= 96 { spare } else { 0 },
            (capacity * 0.42).min(8000.0) as u32,
        )
    } else {
        (0, 0)
    };
    let lan = camera::LanCamera::open(Arc::clone(&camera)).await.ok();
    let mut direct = direct::Link::new(Arc::clone(&camera));
    let mut wifi_offer = lan.as_ref().map_or_else(Vec::new, |lan| lan.offer(None));
    let refresh_camera = |offer| refresh_camera(phone, control, offer, budget, paused_budget);
    let mut refresh = Some(Box::pin(refresh_camera(wifi_offer.clone())));
    let mut refresh_requested = false;
    let mut checked_wifi = Instant::now();
    camera.enable_bluetooth(budget > 0);
    let mut fragments = camera::Fragments::default();

    let mut expected = None;
    let mut levels = Levels {
        packet_bytes,
        source_rate,
        ..Levels::default()
    };
    let mut last_audio = Instant::now();
    let mut last_ping = last_audio;
    let mut measured_at = last_audio;
    let mut measured_samples = 0;
    let mut input_peak: f32 = 0.0;
    let mut heartbeat = tokio::time::interval_at(last_audio + METER_INTERVAL, METER_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                signal?;
                return Ok(());
            }
            _ = async { refresh.as_mut().unwrap().await }, if refresh.is_some() => {
                refresh = None;
            }
            Some(command) = commands.recv() => {
                match command {
                    Command::Capture(command) => {
                        if timeout(Duration::from_secs(4), phone.write(control, command.command(), WriteType::WithResponse))
                            .await.is_ok_and(|result| result.is_ok())
                        {
                            last_audio = Instant::now();
                        } else {
                            report(Feedback::ControlError("手机未完成麦克风操作。请查看手机端状态。"));
                        }
                    }
                    Command::CameraSource(preference) => {
                        if camera_command(phone, control, preference.command()).await {
                            direct.select(preference);
                            camera.clear_picture();
                        } else {
                            report(Feedback::CameraError("手机未切换摄像头通路。"));
                        }
                    }
                    Command::CameraLens(lens) => {
                        if !camera_command(phone, control, lens.command()).await {
                            report(Feedback::CameraError("手机未切换镜头。"));
                        }
                    }
                    Command::RefreshSources => {
                        refresh_requested = true;
                        direct.retry();
                    }
                }
            }
            _ = heartbeat.tick() => {
                if meter.failed() {
                    bail!("PhoneMic 音频输出中断。请点击重新检测音频设备。");
                }
                if last_audio.elapsed() > Duration::from_secs(8) {
                    bail!("8 秒未收到手机信号。请检查手机端连接状态。");
                }
                if capture == Capture::Paused && last_ping.elapsed() >= Duration::from_secs(3) {
                    last_ping = Instant::now();
                    let _ = timeout(Duration::from_secs(2), phone.write(control, b"PING", WriteType::WithResponse)).await;
                }
                if refresh.is_none() {
                    direct.poll(phone, control).await;
                    if !direct.negotiating()
                        && (refresh_requested || checked_wifi.elapsed() >= Duration::from_secs(3))
                    {
                        checked_wifi = Instant::now();
                        let offer = lan.as_ref().map_or_else(Vec::new, |lan| lan.offer(direct.excluded_address()));
                        if refresh_requested || offer != wifi_offer {
                            refresh_requested = false;
                            wifi_offer = offer;
                            refresh = Some(Box::pin(refresh_camera(wifi_offer.clone())));
                        }
                    }
                }
                if levels.packets == 0 {
                    continue;
                }
                let (frames, output_peak) = meter.snapshot();
                report(Feedback::Meter(Peaks { phone: input_peak, virtual_mic: output_peak }));
                levels.input_peak = levels.input_peak.max(input_peak);
                levels.output_peak = levels.output_peak.max(output_peak);
                levels.output_frames = frames;
                input_peak = 0.0;

                let now = Instant::now();
                if now.duration_since(measured_at) >= Duration::from_secs(1) {
                    levels.samples_per_second = ((levels.samples - measured_samples) as f64
                        / now.duration_since(measured_at).as_secs_f64()).round() as u64;
                    measured_samples = levels.samples;
                    measured_at = now;
                    report(Feedback::Audio(levels));
                    levels.input_peak = 0.0;
                    levels.output_peak = 0.0;
                }
            }
            notification = notifications.next() => {
                let item = notification.context("蓝牙音频通道已关闭")?;
                if item.uuid != AUDIO {
                    continue;
                }
                if direct.notification(&item.value).await {
                    continue;
                }
                if item.value.starts_with(camera::BLE_PREFIX) {
                    if let Some(jpeg) = fragments.accept(&item.value) {
                        camera.publish(camera::Source::Bluetooth, jpeg);
                    }
                    continue;
                }
                if item.value == b"PMVOFF" {
                    fragments = camera::Fragments::default();
                    camera.lens_closed();
                    camera.recordings.stop(recording::Kind::Video);
                    continue;
                }
                if item.value == b"PMVSW" {
                    fragments = camera::Fragments::default();
                    camera.clear_picture();
                    continue;
                }
                if let [b'P', b'M', b'V', b':', facing @ (b'F' | b'R'), b':', lenses @ b'1'..=b'3'] = item.value.as_slice() {
                    let lens = if *facing == b'F' { camera::Lens::Front } else { camera::Lens::Rear };
                    camera.lens_ready(lens, *lenses - b'0');
                    continue;
                }
                let next_capture = match item.value.as_slice() {
                    b"PM3LIVE" => Some(Capture::Live),
                    b"PM3PAUSE" => Some(Capture::Paused),
                    _ => None,
                };
                if let Some(next) = next_capture {
                    last_audio = Instant::now();
                    if next != capture {
                        capture = next;
                        camera.enable_bluetooth(if capture == Capture::Paused { paused_budget } else { budget } > 0);
                        expected = None;
                        if capture == Capture::Paused {
                            while samples.pop().is_some() {}
                            input_peak = 0.0;
                            meter.snapshot();
                            report(Feedback::Meter(Peaks::default()));
                        }
                    }
                    report(Feedback::Capture(next));
                    continue;
                }
                if capture == Capture::Paused || item.value.len() != packet_bytes {
                    continue;
                }
                let multiplier = gain.multiplier();
                let mut recording = camera.recordings.wants_audio().then(Vec::new);
                let Some(sequence) = codec::decode(&item.value, |pcm| {
                    let level = f32::from(pcm) / 32768.0;
                    levels.samples += 1;
                    input_peak = input_peak.max(level.abs());
                    let output = gain::amplify(level, multiplier);
                    samples.force_push(output);
                    if let Some(pcm) = &mut recording {
                        pcm.push((output * 32768.0).clamp(-32768.0, 32767.0) as i16);
                    }
                }) else {
                    continue;
                };
                if let Some(pcm) = recording {
                    camera.recordings.audio(pcm);
                }
                if let Some(next) = expected {
                    let gap = sequence.wrapping_sub(next);
                    if gap < 0x8000 {
                        levels.dropped += u64::from(gap);
                    }
                }
                expected = Some(sequence.wrapping_add(1));
                if levels.packets == 0 {
                    report(Feedback::Stage("已收到手机音频。在会议软件中选择 PhoneMic 输入。"));
                }
                levels.packets += 1;
                last_audio = Instant::now();
            }
        }
    }
}

async fn refresh_camera(
    phone: &Peripheral,
    control: &btleplug::api::Characteristic,
    offer: Vec<Vec<u8>>,
    budget: u32,
    paused_budget: u32,
) {
    let budget = format!("VCAP:{budget}:{paused_budget}");
    if !camera_command(phone, control, budget.as_bytes()).await {
        return;
    }
    for packet in offer {
        if !camera_command(phone, control, &packet).await {
            break;
        }
    }
}

async fn camera_command(
    phone: &Peripheral,
    control: &btleplug::api::Characteristic,
    value: &[u8],
) -> bool {
    timeout(
        Duration::from_millis(1300),
        phone.write(control, value, WriteType::WithResponse),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

async fn measure_throughput(
    notifications: &mut (impl futures::Stream<Item = ValueNotification> + Unpin),
    packet_bytes: usize,
) -> Result<f64> {
    let mut arrivals = Vec::with_capacity(13);
    let _ = timeout(Duration::from_secs(7), async {
        while let Some(item) = notifications.next().await {
            if item.uuid == AUDIO
                && item.value.len() == packet_bytes
                && item.value.starts_with(RATE_TEST)
            {
                arrivals.push(Instant::now());
                if arrivals.len() == 13 {
                    break;
                }
            }
        }
    })
    .await;
    if arrivals.len() < 4 {
        bail!("蓝牙测速收到的测试包太少。请让手机保持在电脑附近再试。");
    }
    let elapsed = arrivals
        .last()
        .unwrap()
        .duration_since(arrivals[0])
        .as_secs_f64()
        .max(0.001);
    Ok((2 * (packet_bytes - codec::HEADER) * (arrivals.len() - 1)) as f64 / elapsed)
}
