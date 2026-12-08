mod audio;
mod ble;
mod camera;
mod codec;
mod direct;
mod gain;
mod lang;
mod recording;
mod sink;
mod ui;

use anyhow::{bail, Context, Result};
use btleplug::api::{Central, Manager as _, Peripheral as _, WriteType};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout, Instant};
use uuid::{uuid, Uuid};

const SERVICE: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45e");
const AUDIO: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45f");
const CONTROL: Uuid = uuid!("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb460");
const PROBE: &[u8] = b"PM5!\xff";
const RATE_TEST: &[u8] = b"PM5?\xff";
const FAST_START: u8 = 1;
const METER_INTERVAL: Duration = Duration::from_millis(80);
const PROBE_INTERVAL: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
enum LinkUpdate {
    Apply(audio::Settings),
    Measure,
    Ping,
}

#[derive(Debug)]
struct LinkLost;

impl std::fmt::Display for LinkLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("手机蓝牙连接已中断。")
    }
}

impl std::error::Error for LinkLost {}

#[derive(Debug)]
enum StartupRejected {
    Pairing,
    PausedLegacy,
}

impl std::fmt::Display for StartupRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pairing => "手机拒绝了配对码。请核对六位数字和两端的版本。",
            Self::PausedLegacy => "请更新手机 App 后重新连接已暂停的麦克风。",
        })
    }
}

impl std::error::Error for StartupRejected {}

struct ConnectionTarget {
    phone: Peripheral,
    adapter: Adapter,
    preparation: Option<ble::Preparation>,
    scan: Option<watch::Receiver<bool>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
    Live,
    Paused,
}

enum Command {
    Capture(Capture),
    Monitor(bool),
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
    source_rate: u16,
    packet_bytes: usize,
    input_peak: f32,
    output_frames: u64,
    output_peak: f32,
}

impl Levels {
    fn input_text(self) -> String {
        format!(
            "手机 → 电脑：{} 个音频包，{} 个样本，峰值 {}，丢包 {}\n每包 {} 字节 · {} Hz 采样 · 实收 {} 样本/秒",
            self.packets,
            self.samples,
            dbfs(self.input_peak),
            self.dropped,
            self.packet_bytes,
            self.source_rate,
            self.samples_per_second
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
    Reconnecting,
    Audio(Levels),
    Meter(Peaks),
    Capture(Capture),
    Monitor(Result<bool, &'static str>),
    ControlError(&'static str),
    CameraError(&'static str),
}

struct Listening {
    _stop: std::sync::mpsc::Sender<()>,
    started: Option<oneshot::Receiver<bool>>,
    samples: sink::Samples,
    meter: Arc<sink::OutputMeter>,
}

impl Listening {
    fn start() -> Self {
        let samples = Arc::new(sink::PlaybackBuffer::new(
            (codec::PCM_RATE / 2) as usize,
            codec::PCM_RATE,
        ));
        let meter = Arc::new(sink::OutputMeter::default());
        let (stop, stopped) = std::sync::mpsc::channel();
        let (ready, started) = oneshot::channel();
        let audio = samples.clone();
        let output_meter = meter.clone();
        std::thread::spawn(move || {
            match sink::Monitor::start(audio, output_meter, codec::PCM_RATE) {
                Ok(_output) => {
                    if ready.send(true).is_ok() {
                        let _ = stopped.recv();
                    }
                }
                Err(error) => {
                    eprintln!("PhoneMic monitor: {error:#}");
                    let _ = ready.send(false);
                }
            }
        });
        Self {
            _stop: stop,
            started: Some(started),
            samples,
            meter,
        }
    }

    fn startup_result(&mut self) -> Option<bool> {
        let result = match self.started.as_mut()?.try_recv() {
            Ok(ready) => ready,
            Err(oneshot::error::TryRecvError::Closed) => false,
            Err(oneshot::error::TryRecvError::Empty) => return None,
        };
        self.started = None;
        Some(result)
    }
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
    let adapter = system_adapter().await?;
    let mut phones = Vec::new();
    ble::discover(
        &adapter,
        |name, phone| phones.push((name, phone)),
        &mut std::future::pending(),
    )
    .await?;
    phones.sort_by(|left, right| left.0.cmp(&right.0));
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
        ConnectionTarget {
            phone: phone.clone(),
            adapter,
            preparation: None,
            scan: None,
        },
        &code,
        &gain::Gain::default(),
        Arc::new(camera::Inbox::default()),
        receiver,
        |event| match event {
            Feedback::Stage(status) => println!("{status}"),
            Feedback::Reconnecting => println!("蓝牙连接已中断，正在重连原手机…"),
            Feedback::Audio(levels) => {
                println!("{}\n{}", levels.input_text(), levels.output_text())
            }
            Feedback::Meter(_) => {}
            Feedback::Monitor(Ok(_)) => {}
            Feedback::Capture(Capture::Paused) => println!("麦克风已暂停。"),
            Feedback::Capture(Capture::Live) => println!("麦克风已开启。"),
            Feedback::ControlError(message)
            | Feedback::CameraError(message)
            | Feedback::Monitor(Err(message)) => {
                println!("{message}")
            }
        },
        &mut std::future::pending(),
    )
    .await
}

async fn connect(
    target: ConnectionTarget,
    code: &str,
    gain: &gain::Gain,
    camera: Arc<camera::Inbox>,
    mut commands: mpsc::Receiver<Command>,
    report: impl Fn(Feedback),
    cancel: &mut (impl std::future::Future<Output = ()> + Unpin),
) -> Result<()> {
    let route = sink::probe().state;
    if !route.available() {
        bail!("{}", route.label());
    }
    let ConnectionTarget {
        mut phone,
        adapter,
        mut preparation,
        mut scan,
    } = target;
    let id = phone.id();
    let mut capture = Capture::Live;
    let mut recovering = false;
    let mut connected_before = false;
    let mut attempts = 0;
    loop {
        let mut opened = false;
        let mut gatt_ready = false;
        let mut authorised = None;
        let mut started = false;
        if !recovering {
            report(Feedback::Stage("正在建立蓝牙连接并读取手机服务…"));
        }
        let result = tokio::select! {
            _ = &mut *cancel => Ok(()),
            result = async {
                let channels = if let Some(prepared) = preparation.take() {
                    prepared.claim().await?
                } else {
                    ble::wait_for_scan(scan.take()).await;
                    opened = true;
                    ble::prepare(&phone).await?
                };
                opened = true;
                gatt_ready = true;
                stream(&phone, &adapter, &channels, code, gain, &camera, &mut commands,
                    &report, &mut capture, &mut authorised, &mut started).await
            } => result,
        };
        if started {
            attempts = 0;
            connected_before = true;
        }
        let link_lost = result.as_ref().is_err_and(|error| error.is::<LinkLost>());
        let attempt_limit = if connected_before { 5 } else { 1 };
        let retry = result
            .as_ref()
            .is_err_and(|error| !error.is::<StartupRejected>())
            && (link_lost || recovering || !gatt_ready)
            && attempts < attempt_limit;
        if opened {
            if !retry && !link_lost {
                if let Some(control) = authorised {
                    let _ = timeout(
                        Duration::from_secs(1),
                        phone.write(&control, b"STOP", WriteType::WithResponse),
                    )
                    .await;
                }
            }
            let _ = timeout(Duration::from_secs(1), phone.disconnect()).await;
        }
        if !retry {
            return result;
        }
        recovering = true;
        camera.clear();
        if connected_before {
            report(Feedback::Reconnecting);
        } else {
            report(Feedback::Stage("正在重新查找选中的手机…"));
        }
        loop {
            attempts += 1;
            let observed = tokio::select! {
                _ = &mut *cancel => {
                    let _ = timeout(Duration::from_secs(1), adapter.stop_scan()).await;
                    return Ok(());
                }
                result = async {
                    sleep(Duration::from_millis(300)).await;
                    ble::rediscover(&adapter, &id).await
                } => result,
            };
            match observed {
                Ok(found) => {
                    phone = found;
                    break;
                }
                Err(error) if attempts >= attempt_limit => return Err(error),
                Err(_) => {}
            }
        }
    }
}

async fn test_output(show_peak: impl Fn(f32)) -> Result<(u64, f32)> {
    let block_size = codec::PCM_RATE / 50;
    let samples = Arc::new(sink::PlaybackBuffer::new(
        (block_size * 10) as usize,
        codec::PCM_RATE,
    ));
    let meter = Arc::new(sink::OutputMeter::default());
    let _mic = sink::VirtualMic::start(samples.clone(), meter.clone(), codec::PCM_RATE)?;
    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let cycle = std::f32::consts::TAU * 440.0 / codec::PCM_RATE as f32;
    let mut peak: f32 = 0.0;
    for block in 0..150 {
        ticker.tick().await;
        if meter.failed() {
            bail!("PhoneMic 输出设备已中断");
        }
        for index in 0..block_size {
            samples
                .frames
                .force_push(((block * block_size + index) as f32 * cycle).sin() * 0.08);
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
    adapter: &Adapter,
    channels: &ble::Channels,
    code: &str,
    gain: &gain::Gain,
    camera: &Arc<camera::Inbox>,
    commands: &mut mpsc::Receiver<Command>,
    report: &impl Fn(Feedback),
    previous_capture: &mut Capture,
    authorised: &mut Option<btleplug::api::Characteristic>,
    started: &mut bool,
) -> Result<()> {
    let audio = &channels.audio;
    let control = &channels.control;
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
            format!("PM5:{code}").as_bytes(),
            WriteType::WithResponse,
        ),
    )
    .await
    .context("等待手机确认配对码超时")?
    .context(StartupRejected::Pairing)?;
    *authorised = Some(control.clone());
    report(Feedback::Stage("配对码已通过，正在测量蓝牙音频包大小…"));
    let (packet_bytes, fast_start) = timeout(Duration::from_secs(7), async {
        while let Some(item) = notifications.next().await {
            if item.uuid == AUDIO
                && (20..=codec::MAX_PACKET).contains(&item.value.len())
                && item.value.starts_with(PROBE)
            {
                return Ok((
                    item.value.len(),
                    item.value.get(PROBE.len()) == Some(&FAST_START),
                ));
            }
        }
        bail!("蓝牙通道在测量音频包时关闭");
    })
    .await
    .context("未收到手机的音频包大小测试")??;
    let mut link = audio::Link::new(packet_bytes, 0.0);
    let mut settings = link.preferred();
    let mut desired_settings = settings;
    let samples = Arc::new(sink::PlaybackBuffer::new(
        (codec::PCM_RATE / 2) as usize,
        codec::PCM_RATE,
    ));
    let meter = Arc::new(sink::OutputMeter::default());
    let mut capture = *previous_capture;
    let (size, command) = capture_start_commands(packet_bytes, fast_start, settings, capture)?;
    let start = async {
        if let Some(size) = size {
            timeout(
                Duration::from_secs(4),
                phone.write(control, size.as_bytes(), WriteType::WithResponse),
            )
            .await
            .context("等待手机确认音频包大小超时")??;
        }
        timeout(
            Duration::from_secs(8),
            phone.write(control, command.as_bytes(), WriteType::WithResponse),
        )
        .await
        .context("等待手机开启麦克风超时")?
        .context("手机无法开启麦克风。请查看手机状态。")
    };
    let (_, _mic) = tokio::try_join!(biased; start, async {
        sink::VirtualMic::start(samples.clone(), meter.clone(), codec::PCM_RATE)
    })?;
    #[cfg(target_os = "macos")]
    let _awake = ble::IdleSleepGuard::start();
    *started = true;
    camera.recordings.set_sample_rate(codec::PCM_RATE);
    if capture == Capture::Live {
        report(Feedback::Stage("手机麦克风已开启，正在等待第一批音频…"));
    }
    report(Feedback::Capture(capture));

    let lan = camera::LanCamera::open(Arc::clone(camera)).await.ok();
    let mut direct = direct::Link::new(Arc::clone(camera));
    let mut wifi_offer = lan.as_ref().map_or_else(Vec::new, |lan| lan.offer(None));
    let refresh_camera = |offer| refresh_camera(phone, control, offer);
    let mut refresh = Some(Box::pin(refresh_camera(wifi_offer.clone())));
    let mut refresh_requested = false;
    let mut checked_wifi = Instant::now();

    let send_link_update = |update| async move {
        let command = match update {
            LinkUpdate::Apply(settings) => settings.command(),
            LinkUpdate::Measure => String::from("MEASURE"),
            LinkUpdate::Ping => String::from("PING"),
        };
        (
            update,
            camera_command(phone, control, command.as_bytes()).await,
        )
    };
    let mut link_update = None;
    let mut probe: Option<audio::BandwidthProbe> = None;
    let mut playback = audio::Playback::default();
    let mut listening: Option<Listening> = None;
    let mut levels = Levels {
        packet_bytes: codec::packet_bytes(settings.rate, packet_bytes),
        source_rate: settings.rate,
        ..Levels::default()
    };
    let started_at = Instant::now();
    let mut health = ble::Heartbeat::new(started_at);
    let mut measured_at = started_at;
    let mut measured_samples = 0;
    let mut measured_drops = 0;
    let mut received_bytes = 0;
    let mut next_probe = started_at + Duration::from_millis(700);
    let mut measure_delivery_after = started_at + Duration::from_secs(2);
    let mut input_peak: f32 = 0.0;
    let mut heartbeat = tokio::time::interval_at(started_at + METER_INTERVAL, METER_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let disconnected = ble::disconnected(adapter, phone.id());
    tokio::pin!(disconnected);
    loop {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                signal?;
                return Ok(());
            }
            _ = &mut disconnected => return Err(LinkLost.into()),
            _ = async { refresh.as_mut().unwrap().await }, if refresh.is_some() => {
                refresh = None;
            }
            (update, accepted) = async { link_update.as_mut().unwrap().await }, if link_update.is_some() => {
                link_update = None;
                match update {
                    LinkUpdate::Apply(next) if accepted => {
                        if next.rate != settings.rate {
                            measure_delivery_after = Instant::now() + Duration::from_secs(2);
                            link.reset_delivery();
                        }
                        settings = next;
                    }
                    LinkUpdate::Apply(_) => desired_settings = settings,
                    LinkUpdate::Measure if !accepted => probe = None,
                    LinkUpdate::Measure => {}
                    LinkUpdate::Ping => {
                        if !health.check_reply(Instant::now(), accepted) {
                            return Err(LinkLost.into());
                        }
                    }
                }
            }
            Some(command) = commands.recv() => {
                match command {
                    Command::Monitor(enabled) => {
                        if enabled && capture == Capture::Live {
                            if listening.is_none() {
                                listening = Some(Listening::start());
                            }
                        } else {
                            listening = None;
                            report(Feedback::Monitor(Ok(false)));
                        }
                    }
                    Command::Capture(command) => {
                        *previous_capture = command;
                        if timeout(Duration::from_secs(4), phone.write(control, command.command(), WriteType::WithResponse))
                            .await.is_ok_and(|result| result.is_ok())
                        {
                            health.activity(Instant::now());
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
                    return Err(anyhow::anyhow!("PhoneMic 音频输出中断。请点击重新检测音频设备。").context(LinkLost));
                }
                if let Some(ready) = listening.as_mut().and_then(Listening::startup_result) {
                    if ready {
                        report(Feedback::Monitor(Ok(true)));
                    } else {
                        listening = None;
                        report(Feedback::Monitor(Err("无法监听。请检查系统的扬声器或耳机输出。")));
                    }
                }
                if listening.as_ref().is_some_and(|output| output.meter.failed()) {
                    listening = None;
                    report(Feedback::Monitor(Err("监听已中断。请检查系统声音输出。")));
                }
                let now = Instant::now();
                if probe.as_ref().is_some_and(|probe| probe.expired(now)) {
                    probe = None;
                }
                if now.duration_since(measured_at) >= Duration::from_secs(1) {
                    let elapsed = now.duration_since(measured_at);
                    let actual_samples = levels.samples - measured_samples;
                    if capture == Capture::Live && now >= measure_delivery_after && link_update.is_none() {
                        if let Some(next) = link.record_delivery(levels.source_rate, actual_samples, elapsed, levels.dropped - measured_drops) {
                            desired_settings = next;
                            probe = None;
                            next_probe = now + PROBE_INTERVAL;
                        }
                    } else {
                        link.reset_delivery();
                    }
                    levels.samples_per_second = (actual_samples as f64 / elapsed.as_secs_f64()).round() as u64;
                    measured_samples = levels.samples;
                    measured_drops = levels.dropped;
                    measured_at = now;
                    report(Feedback::Audio(levels));
                    levels.input_peak = 0.0;
                    levels.output_peak = 0.0;
                }
                if refresh.is_none() && link_update.is_none() && health.needs_ping(now) {
                    health.sent_ping(now);
                    link_update = Some(Box::pin(send_link_update(LinkUpdate::Ping)));
                } else if refresh.is_none() && link_update.is_none() && desired_settings != settings {
                    link_update = Some(Box::pin(send_link_update(LinkUpdate::Apply(desired_settings))));
                } else if refresh.is_none() && link_update.is_none() && probe.is_none()
                    && capture == Capture::Live && now >= next_probe
                {
                    probe = Some(audio::BandwidthProbe::new(now));
                    next_probe = now + PROBE_INTERVAL;
                    link_update = Some(Box::pin(send_link_update(LinkUpdate::Measure)));
                }
                if refresh.is_none() && link_update.is_none() {
                    direct.poll(phone, control).await;
                    if !direct.negotiating()
                        && (refresh_requested || checked_wifi.elapsed() >= Duration::from_secs(3))
                    {
                        checked_wifi = Instant::now();
                        let offer = lan.as_ref().map_or_else(Vec::new, |lan| lan.offer(direct.excluded_address()));
                        let retry_wifi = refresh_requested && !camera.status().wifi;
                        refresh_requested = false;
                        if retry_wifi || offer != wifi_offer {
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
            }
            notification = notifications.next() => {
                let item = notification.context(LinkLost)?;
                if item.uuid != AUDIO {
                    continue;
                }
                received_bytes += item.value.len() as u64;
                if item.value.len() == packet_bytes && item.value.starts_with(RATE_TEST) {
                    if let Some(speed) = probe.as_mut().and_then(|probe| probe.receive(Instant::now(), received_bytes)) {
                        probe = None;
                        desired_settings = link.record_probe(speed, levels.source_rate);
                    }
                    continue;
                }
                if direct.notification(&item.value).await {
                    continue;
                }
                if item.value == b"PMVOFF" {
                    direct.camera_closed();
                    camera.lens_closed();
                    camera.recordings.stop(recording::Kind::Video);
                    continue;
                }
                if item.value == b"PMVSW" {
                    camera.clear_picture();
                    continue;
                }
                if let [b'P', b'M', b'V', b':', facing @ (b'F' | b'R'), b':', lenses @ b'1'..=b'3'] = item.value.as_slice() {
                    let lens = if *facing == b'F' { camera::Lens::Front } else { camera::Lens::Rear };
                    camera.lens_ready(lens, *lenses - b'0');
                    continue;
                }
                let next_capture = match item.value.as_slice() {
                    b"PM5LIVE" | b"PM5RESET" => Some(Capture::Live),
                    b"PM5PAUSE" => Some(Capture::Paused),
                    _ => None,
                };
                if let Some(next) = next_capture {
                    let now = Instant::now();
                    health.activity(now);
                    if next != capture || item.value == b"PM5RESET" {
                        capture = next;
                        *previous_capture = capture;
                        playback = audio::Playback::default();
                        link.reset_delivery();
                        probe = None;
                        next_probe = now + PROBE_INTERVAL;
                        measure_delivery_after = now + Duration::from_secs(2);
                        if capture == Capture::Paused {
                            if listening.take().is_some() {
                                report(Feedback::Monitor(Ok(false)));
                            }
                            while samples.frames.pop().is_some() {}
                            input_peak = 0.0;
                            meter.snapshot();
                            report(Feedback::Meter(Peaks::default()));
                        }
                    }
                    report(Feedback::Capture(next));
                    continue;
                }
                if capture == Capture::Paused {
                    continue;
                }
                let Some(packet) = codec::Packet::parse(&item.value, packet_bytes) else { continue; };
                let frames = (packet.frames() * codec::PCM_RATE as usize).div_ceil(usize::from(packet.rate));
                if levels.packets == 0 || levels.source_rate != packet.rate || levels.packet_bytes != item.value.len() {
                    samples.set_packet_size(frames, codec::PCM_RATE);
                }
                if let Some(output) = &listening {
                    output.samples.set_packet_size(frames, codec::PCM_RATE);
                }
                let multiplier = gain.multiplier();
                let mut recording = camera.recordings.wants_audio().then(Vec::new);
                let Some(dropped) = playback.decode(&packet, |level| {
                    input_peak = input_peak.max(level.abs());
                    let output = gain::amplify(level, multiplier);
                    samples.frames.force_push(output);
                    if let Some(listening) = &listening {
                        listening.samples.frames.force_push(output);
                    }
                    if let Some(pcm) = &mut recording {
                        pcm.push((output * 32768.0).clamp(-32768.0, 32767.0) as i16);
                    }
                }) else {
                    continue;
                };
                if let Some(pcm) = recording {
                    camera.recordings.audio(pcm);
                }
                levels.dropped += u64::from(dropped);
                levels.samples += packet.frames() as u64;
                levels.packet_bytes = item.value.len();
                levels.source_rate = packet.rate;
                if levels.packets == 0 {
                    report(Feedback::Stage("已收到手机音频。在会议软件中选择 PhoneMic 输入。"));
                }
                levels.packets += 1;
                health.activity(Instant::now());
            }
        }
    }
}

fn capture_start_commands(
    packet_bytes: usize,
    fast_start: bool,
    settings: audio::Settings,
    capture: Capture,
) -> Result<(Option<String>, String)> {
    if fast_start {
        let mode = if capture == Capture::Paused { 'P' } else { 'L' };
        return Ok((
            None,
            format!("START:{packet_bytes}:{}:{mode}", settings.rate),
        ));
    }
    if capture == Capture::Paused {
        return Err(StartupRejected::PausedLegacy.into());
    }
    Ok((Some(format!("TEST:{packet_bytes}")), settings.command()))
}

async fn refresh_camera(
    phone: &Peripheral,
    control: &btleplug::api::Characteristic,
    offer: Vec<Vec<u8>>,
) {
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

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn fast_pairing_starts_in_one_write_and_preserves_pause_on_recovery() {
        let settings = audio::Link::new(244, 0.0).preferred();
        assert_eq!(
            capture_start_commands(244, true, settings, Capture::Live).unwrap(),
            (None, "START:244:6000:L".into())
        );
        assert_eq!(
            capture_start_commands(244, true, settings, Capture::Paused).unwrap(),
            (None, "START:244:6000:P".into())
        );
        assert!(capture_start_commands(244, false, settings, Capture::Paused).is_err());
    }
}
