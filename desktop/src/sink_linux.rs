use super::{AudioRoute, OutputMeter, Route, Samples, OUTPUT_NAME};
use anyhow::{anyhow, bail, Context as _, Result};
use libpulse_binding::{
    context::{Context, FlagSet, State},
    def::BufferAttr,
    mainloop::standard::{IterateResult, Mainloop},
    sample::{Format, Spec},
    stream::Direction,
};
use libpulse_simple_binding::Simple;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct VirtualMic {
    pulse: Pulse,
    modules: Vec<u32>,
    playback: Option<Playback>,
}

pub struct Monitor {
    _playback: Playback,
}

struct Playback {
    stopped: Arc<AtomicBool>,
    writer: Option<thread::JoinHandle<()>>,
}

pub fn probe() -> AudioRoute {
    AudioRoute {
        state: Route::CreatedOnConnect,
        default_input: None,
    }
}

impl VirtualMic {
    pub fn start(samples: Samples, meter: Arc<OutputMeter>, rate: u32) -> Result<Self> {
        let mut mic = Self {
            pulse: Pulse::connect()?,
            modules: Vec::new(),
            playback: None,
        };
        let suffix = std::process::id();
        let sink = format!("phonemic_playback_{suffix}");
        let source = format!("phonemic_input_{suffix}");
        mic.modules.push(mic.pulse.load(
            "module-null-sink",
            &format!("sink_name={sink} rate={rate} channels=1 channel_map=mono sink_properties=device.description=PhoneMic-Playback"),
        )?);
        mic.modules.push(mic.pulse.load(
            "module-remap-source",
            &format!("master={sink}.monitor source_name={source} channels=1 channel_map=mono source_properties=device.description={OUTPUT_NAME}"),
        )?);

        mic.playback = Some(Playback::start(sink, samples, meter, rate)?);
        Ok(mic)
    }
}

impl Drop for VirtualMic {
    fn drop(&mut self) {
        drop(self.playback.take());
        for module in self.modules.drain(..).rev() {
            let _ = self.pulse.unload(module);
        }
    }
}

impl Monitor {
    pub fn start(samples: Samples, meter: Arc<OutputMeter>, rate: u32) -> Result<Self> {
        let sink = Pulse::connect()?.default_output()?;
        if sink.starts_with("phonemic_playback_") {
            bail!("请将系统声音输出切换到扬声器或耳机。");
        }
        Ok(Self {
            _playback: Playback::start(sink, samples, meter, rate)?,
        })
    }
}

impl Playback {
    fn start(sink: String, samples: Samples, meter: Arc<OutputMeter>, rate: u32) -> Result<Self> {
        let (ready, status) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let running = stopped.clone();
        let writer =
            thread::spawn(move || write_audio(&sink, samples, meter, running, ready, rate));
        let playback = Self {
            stopped,
            writer: Some(writer),
        };
        status
            .recv_timeout(Duration::from_secs(5))
            .context("等待 Linux 音频输出超时")??;
        Ok(playback)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.writer.take() {
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

fn write_audio(
    sink: &str,
    samples: Samples,
    meter: Arc<OutputMeter>,
    stopped: Arc<AtomicBool>,
    ready: mpsc::SyncSender<Result<()>>,
    rate: u32,
) {
    let spec = Spec {
        format: Format::S16le,
        channels: 1,
        rate,
    };
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: rate / 10,
        prebuf: u32::MAX,
        minreq: 320,
        fragsize: u32::MAX,
    };
    let playback = Simple::new(
        None,
        OUTPUT_NAME,
        Direction::Playback,
        Some(sink),
        "PhoneMic",
        &spec,
        None,
        Some(&attr),
    );
    let playback = match playback {
        Ok(stream) => {
            let _ = ready.send(Ok(()));
            stream
        }
        Err(error) => {
            let _ = ready.send(Err(anyhow!("无法启动 PipeWire/PulseAudio 输入：{error}")));
            return;
        }
    };

    let mut playing = false;
    let mut bytes = vec![0u8; (rate / 100 * 2) as usize];
    while !stopped.load(Ordering::Relaxed) {
        // The server's playback clock paces each 10 ms block.
        if !playing && samples.frames.len() >= samples.preroll() {
            playing = true;
        }
        let mut frames = 0;
        let mut peak: f32 = 0.0;
        for frame in bytes.chunks_exact_mut(2) {
            let mut value = 0;
            if playing {
                if let Some(sample) = samples.frames.pop() {
                    value = (sample * 32768.0) as i16;
                    frames += 1;
                    peak = peak.max(sample.abs());
                } else {
                    playing = false;
                }
            }
            frame.copy_from_slice(&value.to_le_bytes());
        }
        if let Err(error) = playback.write(&bytes) {
            meter.fail();
            eprintln!("PhoneMic PipeWire/PulseAudio: {error}");
            break;
        }
        meter.report(frames, peak);
    }
}

struct Pulse {
    context: Context,
    mainloop: Mainloop,
}

impl Pulse {
    fn default_output(&mut self) -> Result<String> {
        let result = Rc::new(Cell::new(None));
        let callback = result.clone();
        let _operation = self.context.introspect().get_server_info(move |info| {
            callback.set(Some(
                info.default_sink_name
                    .as_deref()
                    .map(str::to_owned)
                    .context("未找到系统声音输出设备。"),
            ));
        });
        self.wait(|_| result.take())
    }

    fn connect() -> Result<Self> {
        let mainloop = Mainloop::new().context("无法创建 PulseAudio 事件循环")?;
        let mut context =
            Context::new(&mainloop, OUTPUT_NAME).context("无法创建 PulseAudio 客户端")?;
        context
            .connect(None, FlagSet::NOAUTOSPAWN, None)
            .map_err(|e| anyhow!("无法连接 Linux 音频服务器：{e}"))?;
        let mut pulse = Self { context, mainloop };
        pulse.wait(|context| match context.get_state() {
            State::Ready => Some(Ok(())),
            State::Failed | State::Terminated => Some(Err(anyhow!("PulseAudio 连接失败"))),
            _ => None,
        })?;
        Ok(pulse)
    }

    fn wait<T>(&mut self, mut check: impl FnMut(&Context) -> Option<Result<T>>) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(result) = check(&self.context) {
                return result;
            }
            match self.mainloop.iterate(false) {
                IterateResult::Success(_) => thread::sleep(Duration::from_millis(5)),
                _ => bail!("Linux 音频服务器已停止"),
            }
        }
        bail!("等待 Linux 音频服务器超时")
    }

    fn load(&mut self, module: &str, args: &str) -> Result<u32> {
        let result = Rc::new(Cell::new(None));
        let callback = result.clone();
        let _operation = self
            .context
            .introspect()
            .load_module(module, args, move |index| {
                callback.set(Some(index));
            });
        self.wait(|_| {
            result.get().map(|index| {
                (index != u32::MAX)
                    .then_some(index)
                    .context("系统音频服务器拒绝创建 PhoneMic 虚拟设备")
            })
        })
    }

    fn unload(&mut self, index: u32) -> Result<()> {
        let result = Rc::new(Cell::new(None));
        let callback = result.clone();
        let _operation = self
            .context
            .introspect()
            .unload_module(index, move |success| {
                callback.set(Some(success));
            });
        self.wait(|_| {
            result.get().map(|success| {
                if success {
                    Ok(())
                } else {
                    Err(anyhow!("无法移除 PhoneMic 音频设备"))
                }
            })
        })
    }
}
