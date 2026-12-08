mod movie;

use anyhow::{bail, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Cursor, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Video,
}

impl Kind {
    pub fn index(self) -> usize {
        match self {
            Self::Audio => 0,
            Self::Video => 1,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Audio => "wav",
            Self::Video => "mov",
        }
    }
}

enum Packet {
    Audio(Instant, Vec<i16>),
    Video(Instant, Vec<u8>),
}

struct Tap {
    packets: SyncSender<Packet>,
    skipped: Arc<AtomicU64>,
    duration: Arc<AtomicU32>,
    start: Instant,
}

impl Tap {
    fn send(&self, packet: Packet) {
        if let Err(TrySendError::Full(_)) = self.packets.try_send(packet) {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn stop(self) {
        self.duration
            .store(millis(self.start, Instant::now()).max(1), Ordering::Release);
    }
}

#[derive(Default)]
struct Taps {
    audio: Option<Tap>,
    video: Option<Tap>,
}

impl Taps {
    fn for_kind(&mut self, kind: Kind) -> &mut Option<Tap> {
        match kind {
            Kind::Audio => &mut self.audio,
            Kind::Video => &mut self.video,
        }
    }
}

#[derive(Default)]
pub struct Recorder {
    taps: Mutex<Taps>,
    rate: AtomicU32,
}

pub struct Saved {
    pub path: PathBuf,
    pub skipped: u64,
}

pub type Task = JoinHandle<Result<Saved>>;

impl Recorder {
    pub fn active(&self, kind: Kind) -> bool {
        self.taps.lock().unwrap().for_kind(kind).is_some()
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.rate.store(rate, Ordering::Relaxed);
    }

    pub fn wants_audio(&self) -> bool {
        let taps = self.taps.lock().unwrap();
        taps.audio.is_some() || taps.video.is_some()
    }

    pub fn audio(&self, samples: Vec<i16>) {
        let taps = self.taps.lock().unwrap();
        let now = Instant::now();
        match (&taps.audio, &taps.video) {
            (Some(audio), Some(video)) => {
                audio.send(Packet::Audio(now, samples.clone()));
                video.send(Packet::Audio(now, samples));
            }
            (Some(tap), None) | (None, Some(tap)) => tap.send(Packet::Audio(now, samples)),
            (None, None) => {}
        }
    }

    pub fn video(&self, picture: &[u8]) {
        if let Some(tap) = &self.taps.lock().unwrap().video {
            tap.send(Packet::Video(Instant::now(), picture.to_vec()));
        }
    }

    pub fn start(&self, kind: Kind) -> Result<Task> {
        let mut taps = self.taps.lock().unwrap();
        let slot = taps.for_kind(kind);
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || slot.is_some() {
            bail!("录制尚未就绪。");
        }
        let directory = recordings_directory()?;
        fs::create_dir_all(&directory).context("无法创建录制文件夹。")?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let name = format!(
            "PhoneMic-{}-{:09}.{}",
            now.as_secs(),
            now.subsec_nanos(),
            kind.extension()
        );
        let path = directory.join(name);
        let pending = path.with_extension(format!("{}.part", kind.extension()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pending)?;
        let (packets, input) = mpsc::sync_channel(96);
        let start = Instant::now();
        let skipped = Arc::new(AtomicU64::new(0));
        let duration = Arc::new(AtomicU32::new(0));
        let tap = Tap {
            packets,
            skipped: Arc::clone(&skipped),
            duration: Arc::clone(&duration),
            start,
        };
        let task = thread::Builder::new()
            .name("PhoneMic recording".into())
            .spawn(move || {
                let result = write_file(kind, file, rate, start, &duration, input);
                if let Err(error) = result {
                    if fs::metadata(&pending).is_ok_and(|file| file.len() <= 44) {
                        let _ = fs::remove_file(&pending);
                    }
                    return Err(error);
                }
                fs::rename(&pending, &path)?;
                Ok(Saved {
                    path,
                    skipped: skipped.load(Ordering::Relaxed),
                })
            })?;
        *slot = Some(tap);
        Ok(task)
    }

    pub fn stop(&self, kind: Kind) {
        if let Some(tap) = self.taps.lock().unwrap().for_kind(kind).take() {
            tap.stop();
        }
    }

    pub fn stop_all(&self) {
        self.stop(Kind::Audio);
        self.stop(Kind::Video);
    }
}

fn write_file(
    kind: Kind,
    file: File,
    rate: u32,
    start: Instant,
    duration: &AtomicU32,
    input: Receiver<Packet>,
) -> Result<()> {
    let mut output = BufWriter::new(file);
    match kind {
        Kind::Audio => {
            output.write_all(&[0; 44])?;
            let mut size = 0_u32;
            for packet in input {
                if let Packet::Audio(_, samples) = packet {
                    let block = samples
                        .iter()
                        .flat_map(|value| value.to_le_bytes())
                        .collect::<Vec<_>>();
                    size = size
                        .checked_add(u32::try_from(block.len())?)
                        .context("录音超过 WAV 大小限制。")?;
                    output.write_all(&block)?;
                }
            }
            if size == 0 {
                bail!("录制期间没有收到麦克风音频。");
            }
            output.seek(SeekFrom::Start(0))?;
            wav_header(&mut output, rate, size)?;
            output.flush()?;
        }
        Kind::Video => {
            let mut movie = movie::Movie::new(output, rate)?;
            for packet in input {
                match packet {
                    Packet::Audio(at, samples) => movie.audio(&samples, millis(start, at))?,
                    Packet::Video(at, picture) => {
                        let frame = jpeg(picture)?;
                        movie.video(&frame, millis(start, at))?;
                    }
                }
            }
            let end = duration.load(Ordering::Acquire).max(1);
            movie.finish(end)?;
        }
    }
    Ok(())
}

fn wav_header(output: &mut impl Write, rate: u32, size: u32) -> Result<()> {
    let length = size.checked_add(36).context("录音超过 WAV 大小限制。")?;
    output.write_all(b"RIFF")?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
    output.write_all(&rate.to_le_bytes())?;
    output.write_all(&(rate * 2).to_le_bytes())?;
    output.write_all(b"\x02\0\x10\0data")?;
    output.write_all(&size.to_le_bytes())?;
    Ok(())
}

fn jpeg(picture: Vec<u8>) -> Result<Vec<u8>> {
    let width = u32::from(movie::WIDTH);
    let height = u32::from(movie::HEIGHT);
    if picture.starts_with(b"\xff\xd8")
        && image::ImageReader::with_format(Cursor::new(&picture), image::ImageFormat::Jpeg)
            .into_dimensions()
            .ok()
            == Some((width, height))
    {
        return Ok(picture);
    }
    let pixels = crate::camera::decode(picture).context("无法编码录制画面。")?;
    let image = image::DynamicImage::ImageRgba8(pixels)
        .resize_exact(width, height, image::imageops::FilterType::Triangle)
        .into_rgb8();
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 75).encode_image(&image)?;
    Ok(encoded)
}

fn millis(start: Instant, at: Instant) -> u32 {
    at.saturating_duration_since(start)
        .as_millis()
        .min(u128::from(u32::MAX - 2)) as u32
}

fn recordings_directory() -> Result<PathBuf> {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let folder = if cfg!(target_os = "macos") {
        "Movies"
    } else {
        "Videos"
    };
    Ok(
        PathBuf::from(std::env::var_os(home).context("无法找到用户的录制目录。")?)
            .join(folder)
            .join("PhoneMic"),
    )
}

pub fn show_folder(path: &Path) {
    let Some(folder) = path.parent() else { return };
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(folder).spawn();
}

#[cfg(test)]
mod tests {
    use super::wav_header;

    #[test]
    fn wav_header_describes_mono_pcm_at_the_negotiated_sample_rate() {
        let mut bytes = Vec::new();
        wav_header(&mut bytes, 12000, 2400).unwrap();
        assert_eq!(bytes.len(), 44);
        assert_eq!(&bytes[..12], b"RIFF\x84\x09\0\0WAVE");
        assert_eq!(&bytes[20..24], &[1, 0, 1, 0]);
        assert_eq!(&bytes[24..28], &12000_u32.to_le_bytes());
        assert_eq!(&bytes[32..36], &[2, 0, 16, 0]);
        assert_eq!(&bytes[36..44], b"data\x60\x09\0\0");
    }
}
