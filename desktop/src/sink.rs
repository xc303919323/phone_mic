use crossbeam_queue::ArrayQueue;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc,
};

pub const OUTPUT_NAME: &str = "PhoneMic";
pub type Samples = Arc<ArrayQueue<f32>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Available,
    CreatedOnConnect,
    Missing,
    InstalledButUnloaded,
}

impl Route {
    pub fn available(self) -> bool {
        matches!(self, Self::Available | Self::CreatedOnConnect)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "PhoneMic 虚拟输入已就绪",
            Self::CreatedOnConnect => "PhoneMic 输入将在连接时创建",
            Self::Missing => "未找到 PhoneMic 输入。请运行当前平台的 PhoneMic 安装包。",
            Self::InstalledButUnloaded => "PhoneMic 驱动已安装。请重启 Mac 以加载音频设备。",
        }
    }
}

pub struct AudioRoute {
    pub state: Route,
    pub default_input: Option<String>,
}

#[derive(Default)]
pub struct OutputMeter {
    frames: AtomicU64,
    peak: AtomicU32,
    failed: AtomicBool,
}

impl OutputMeter {
    pub fn report(&self, frames: u64, peak: f32) {
        self.frames.fetch_add(frames, Ordering::Relaxed);
        self.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (u64, f32) {
        (
            self.frames.load(Ordering::Relaxed),
            f32::from_bits(self.peak.swap(0, Ordering::Relaxed)),
        )
    }

    pub fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod system {
    use super::*;
    use anyhow::{bail, Context, Result};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{FromSample, Sample, SizedSample};

    pub struct VirtualMic {
        _stream: cpal::Stream,
    }

    fn is_phone_mic(device: &cpal::Device) -> bool {
        device.name().is_ok_and(|name| {
            name == OUTPUT_NAME || (cfg!(target_os = "windows") && name.ends_with(" (PhoneMic)"))
        })
    }

    pub fn probe() -> AudioRoute {
        let host = cpal::default_host();
        let healthy = host
            .input_devices()
            .is_ok_and(|mut devices| devices.any(|d| is_phone_mic(&d)))
            && host
                .output_devices()
                .is_ok_and(|mut devices| devices.any(|d| is_phone_mic(&d)));
        let installed = cfg!(target_os = "macos")
            && std::path::Path::new("/Library/Audio/Plug-Ins/HAL/PhoneMic.driver").is_dir();
        let state = if healthy {
            Route::Available
        } else if installed {
            Route::InstalledButUnloaded
        } else {
            Route::Missing
        };
        AudioRoute {
            state,
            default_input: host.default_input_device().and_then(|d| d.name().ok()),
        }
    }

    impl VirtualMic {
        pub fn start(samples: Samples, meter: Arc<OutputMeter>, source_rate: u32) -> Result<Self> {
            let route = probe();
            if !route.state.available() {
                bail!("{}", route.state.label());
            }
            let host = cpal::default_host();
            let device = host
                .output_devices()?
                .find(is_phone_mic)
                .context("找不到 PhoneMic 虚拟音频设备。请安装包含系统音频驱动的本机安装包。")?;
            let supported = device.default_output_config()?;
            let config = supported.config();
            let stream = match supported.sample_format() {
                cpal::SampleFormat::F32 => {
                    output::<f32>(&device, config, samples, meter, source_rate)?
                }
                cpal::SampleFormat::I16 => {
                    output::<i16>(&device, config, samples, meter, source_rate)?
                }
                cpal::SampleFormat::U16 => {
                    output::<u16>(&device, config, samples, meter, source_rate)?
                }
                other => bail!("PhoneMic 输出格式不受支持：{other:?}"),
            };
            stream.play()?;
            Ok(Self { _stream: stream })
        }
    }

    fn output<T>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        samples: Samples,
        meter: Arc<OutputMeter>,
        source_rate: u32,
    ) -> Result<cpal::Stream>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = usize::from(config.channels);
        let step = f64::from(source_rate) / f64::from(config.sample_rate.0);
        let preroll = (source_rate * 8 / 100) as usize;
        let target = f64::from(source_rate) / 10.0;
        let mut phase = 0.0;
        let mut current = 0.0;
        let mut next = 0.0;
        let mut playing = false;
        let faults = meter.clone();

        Ok(device.build_output_stream(
            &config,
            move |buffer: &mut [T], _| {
                if !playing && samples.len() >= preroll {
                    current = samples.pop().unwrap_or_default();
                    next = samples.pop().unwrap_or_default();
                    phase = 0.0;
                    playing = true;
                }
                let correction = ((samples.len() as f64 - target) / 100_000.0).clamp(-0.005, 0.005);
                let mut frames = 0;
                let mut peak: f32 = 0.0;
                for frame in buffer.chunks_mut(channels) {
                    let value = if playing {
                        frames += 1;
                        current + (next - current) * phase as f32
                    } else {
                        0.0
                    };
                    frame.fill(Sample::from_sample(value));
                    peak = peak.max(value.abs());
                    if !playing {
                        continue;
                    }
                    phase += step * (1.0 + correction);
                    while phase >= 1.0 {
                        phase -= 1.0;
                        current = next;
                        let Some(sample) = samples.pop() else {
                            playing = false;
                            break;
                        };
                        next = sample;
                    }
                }
                meter.report(frames, peak);
            },
            move |e| {
                faults.fail();
                eprintln!("PhoneMic Core Audio/WASAPI: {e}");
            },
            None,
        )?)
    }
}

#[cfg(target_os = "linux")]
#[path = "sink_linux.rs"]
mod system;

pub use system::{probe, VirtualMic};
