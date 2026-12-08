use anyhow::{ensure, Result};
use std::io::{Seek, SeekFrom, Write};

pub const WIDTH: u16 = 1280;
pub const HEIGHT: u16 = 720;
const MOVIE_SCALE: u32 = 1000;

#[derive(Default)]
struct Bytes(Vec<u8>);

impl Bytes {
    fn raw(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    fn u16(&mut self, v: u16) {
        self.raw(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.raw(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.raw(&v.to_be_bytes());
    }
    fn atom(&mut self, name: &[u8; 4], payload: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        self.u32(0);
        self.raw(name);
        payload(self);
        let length = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&length.to_be_bytes());
    }

    fn matrix(&mut self) {
        for word in [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000] {
            self.u32(word);
        }
    }
}

struct VideoSample {
    offset: u64,
    bytes: u32,
    time: u32,
}

struct AudioChunk {
    offset: u64,
    samples: u32,
}

pub struct Movie<W> {
    data: W,
    media_start: u64,
    audio_rate: u32,
    video: Vec<VideoSample>,
    audio: Vec<AudioChunk>,
    audio_samples: u32,
}

impl<W: Write + Seek> Movie<W> {
    pub fn new(mut data: W, audio_rate: u32) -> Result<Self> {
        let mut part = Bytes::default();
        part.atom(b"ftyp", |p| p.raw(b"qt  \0\0\0\0qt  "));
        data.write_all(&part.0)?;
        let media_start = data.stream_position()?;
        data.write_all(b"\0\0\0\x01mdat\0\0\0\0\0\0\0\0")?;
        Ok(Self {
            data,
            media_start,
            audio_rate,
            video: Vec::new(),
            audio: Vec::new(),
            audio_samples: 0,
        })
    }

    pub fn video(&mut self, jpeg: &[u8], time: u32) -> Result<()> {
        let offset = self.data.stream_position()?;
        let bytes = u32::try_from(jpeg.len())?;
        let time = self.video.last().map_or(0, |last| time.max(last.time + 1));
        self.data.write_all(jpeg)?;
        self.video.push(VideoSample {
            offset,
            bytes,
            time,
        });
        Ok(())
    }

    pub fn audio(&mut self, pcm: &[i16], time: u32) -> Result<()> {
        let end = u64::from(time) * u64::from(self.audio_rate) / u64::from(MOVIE_SCALE);
        let start = end.saturating_sub(pcm.len() as u64);
        let missing = start.saturating_sub(u64::from(self.audio_samples));
        if missing > u64::from(self.audio_rate / 15) {
            self.silence(u32::try_from(missing)?)?;
        }
        let bytes = pcm
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect::<Vec<_>>();
        self.audio_chunk(&bytes)
    }

    fn silence(&mut self, mut samples: u32) -> Result<()> {
        let zeros = [0; 8192];
        while samples > 0 {
            let count = samples.min((zeros.len() / 2) as u32);
            self.audio_chunk(&zeros[..(count as usize * 2)])?;
            samples -= count;
        }
        Ok(())
    }

    fn audio_chunk(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let samples = u32::try_from(bytes.len() / 2)?;
        let offset = self.data.stream_position()?;
        self.audio_samples = self
            .audio_samples
            .checked_add(samples)
            .ok_or_else(|| anyhow::anyhow!("录制文件过长。"))?;
        self.data.write_all(bytes)?;
        self.audio.push(AudioChunk { offset, samples });
        Ok(())
    }

    pub fn finish(mut self, elapsed: u32) -> Result<()> {
        ensure!(!self.video.is_empty(), "录制期间没有收到摄像头画面。");
        let last = self.video.last().unwrap().time;
        let duration = elapsed.max(last + 1);
        if self.audio_samples > 0 {
            let target = u64::from(duration) * u64::from(self.audio_rate) / u64::from(MOVIE_SCALE);
            self.silence(u32::try_from(
                target.saturating_sub(u64::from(self.audio_samples)),
            )?)?;
        }
        let end = self.data.stream_position()?;
        self.data.seek(SeekFrom::Start(self.media_start + 8))?;
        self.data
            .write_all(&(end - self.media_start).to_be_bytes())?;
        self.data.seek(SeekFrom::Start(end))?;

        let mut atoms = Bytes::default();
        atoms.atom(b"moov", |movie| {
            movie.atom(b"mvhd", |p| {
                p.zeros(12);
                p.u32(MOVIE_SCALE);
                p.u32(duration);
                p.u32(0x10000);
                p.u16(0x100);
                p.zeros(10);
                p.matrix();
                p.zeros(24);
                p.u32(3);
            });
            track(movie, true, duration, MOVIE_SCALE, duration, |table| {
                table.atom(b"stsd", |p| {
                    p.u32(0);
                    p.u32(1);
                    p.atom(b"jpeg", |entry| {
                        entry.zeros(6);
                        entry.u16(1);
                        entry.zeros(16);
                        entry.u16(WIDTH);
                        entry.u16(HEIGHT);
                        entry.u32(0x480000);
                        entry.u32(0x480000);
                        entry.u32(0);
                        entry.u16(1);
                        entry.zeros(32);
                        entry.u16(24);
                        entry.u16(0xffff);
                    });
                });
                table.atom(b"stts", |p| {
                    let times = self
                        .video
                        .iter()
                        .map(|frame| frame.time)
                        .zip(
                            self.video
                                .iter()
                                .skip(1)
                                .map(|frame| frame.time)
                                .chain([duration]),
                        )
                        .map(|(start, end)| end - start);
                    let counts = runs(times);
                    p.u32(0);
                    p.u32(counts.len() as u32);
                    for (count, time) in counts {
                        p.u32(count);
                        p.u32(time);
                    }
                });
                table.atom(b"stsc", |p| {
                    for value in [0, 1, 1, 1, 1] {
                        p.u32(value);
                    }
                });
                table.atom(b"stsz", |p| {
                    p.u32(0);
                    p.u32(0);
                    p.u32(self.video.len() as u32);
                    for sample in &self.video {
                        p.u32(sample.bytes);
                    }
                });
                offsets(
                    table,
                    self.video.len(),
                    self.video.iter().map(|sample| sample.offset),
                );
            });
            if !self.audio.is_empty() {
                track(
                    movie,
                    false,
                    duration,
                    self.audio_rate,
                    self.audio_samples,
                    |table| {
                        table.atom(b"stsd", |p| {
                            p.u32(0);
                            p.u32(1);
                            p.atom(b"sowt", |entry| {
                                entry.zeros(6);
                                entry.u16(1);
                                entry.zeros(8);
                                entry.u16(1);
                                entry.u16(16);
                                entry.zeros(4);
                                entry.u32(self.audio_rate << 16);
                            });
                        });
                        table.atom(b"stts", |p| {
                            for value in [0, 1, self.audio_samples, 1] {
                                p.u32(value);
                            }
                        });
                        table.atom(b"stsc", |p| {
                            let groups = runs(self.audio.iter().map(|chunk| chunk.samples));
                            p.u32(0);
                            p.u32(groups.len() as u32);
                            let mut first = 1;
                            for (count, size) in groups {
                                p.u32(first);
                                p.u32(size);
                                p.u32(1);
                                first += count;
                            }
                        });
                        table.atom(b"stsz", |p| {
                            for value in [0, 2, self.audio_samples] {
                                p.u32(value);
                            }
                        });
                        offsets(
                            table,
                            self.audio.len(),
                            self.audio.iter().map(|chunk| chunk.offset),
                        );
                    },
                );
            }
        });
        self.data.write_all(&atoms.0)?;
        self.data.flush()?;
        Ok(())
    }
}

fn offsets(bytes: &mut Bytes, count: usize, values: impl Iterator<Item = u64>) {
    bytes.atom(b"co64", |p| {
        p.u32(0);
        p.u32(count as u32);
        for offset in values {
            p.u64(offset);
        }
    });
}

fn runs(values: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut groups: Vec<(u32, u32)> = Vec::new();
    for value in values {
        if let Some((count, last)) = groups.last_mut().filter(|(_, last)| *last == value) {
            debug_assert_eq!(*last, value);
            *count += 1;
        } else {
            groups.push((1, value));
        }
    }
    groups
}

fn track(
    movie: &mut Bytes,
    video: bool,
    duration: u32,
    scale: u32,
    media_duration: u32,
    description: impl FnOnce(&mut Bytes),
) {
    movie.atom(b"trak", |track| {
        track.atom(b"tkhd", |p| {
            p.u32(3);
            p.zeros(8);
            p.u32(if video { 1 } else { 2 });
            p.u32(0);
            p.u32(duration);
            p.zeros(12);
            p.u16(if video { 0 } else { 0x100 });
            p.u16(0);
            p.matrix();
            p.u32(if video { u32::from(WIDTH) << 16 } else { 0 });
            p.u32(if video { u32::from(HEIGHT) << 16 } else { 0 });
        });
        track.atom(b"mdia", |mdia| {
            mdia.atom(b"mdhd", |p| {
                p.zeros(12);
                p.u32(scale);
                p.u32(media_duration);
                p.zeros(4);
            });
            mdia.atom(b"hdlr", |p| {
                p.u32(0);
                p.raw(b"mhlr");
                p.raw(if video { b"vide" } else { b"soun" });
                p.zeros(13);
            });
            mdia.atom(b"minf", |minf| {
                if video {
                    minf.atom(b"vmhd", |p| {
                        p.u32(1);
                        p.zeros(8);
                    });
                } else {
                    minf.atom(b"smhd", |p| p.zeros(8));
                }
                minf.atom(b"dinf", |dinf| {
                    dinf.atom(b"dref", |p| {
                        p.u32(0);
                        p.u32(1);
                        p.atom(b"url ", |url| url.u32(1));
                    });
                });
                minf.atom(b"stbl", description);
            });
        });
    });
}
