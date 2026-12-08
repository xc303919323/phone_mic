use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes128Gcm, Nonce,
};
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use std::{
    collections::HashSet,
    io::{Cursor, Read},
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};

pub const MAX_JPEG: usize = 512 * 1024;
const MAX_BLE_JPEG: usize = 16 * 1024;
const FRAGMENT_HEADER: usize = 11;
pub const BLE_PREFIX: &[u8] = b"PMV!\xff";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    Auto,
    Wifi,
    DirectWifi,
    Bluetooth,
}

impl Preference {
    pub fn command(self) -> &'static [u8] {
        match self {
            Self::Auto => b"VSEL:A",
            Self::Wifi => b"VSEL:W",
            Self::DirectWifi => b"VSEL:D",
            Self::Bluetooth => b"VSEL:B",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Wifi,
    DirectWifi,
    Bluetooth,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Wifi => "Wi‑Fi",
            Self::DirectWifi => "点对点 Wi‑Fi（蓝牙配对）",
            Self::Bluetooth => "蓝牙",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DirectStatus {
    DesktopUnavailable,
    PhoneUnavailable,
    Ready,
    Starting,
    Joining,
    AwaitingFrames,
    Failed,
}

impl Default for DirectStatus {
    fn default() -> Self {
        if cfg!(any(target_os = "windows", target_os = "linux")) {
            Self::PhoneUnavailable
        } else {
            Self::DesktopUnavailable
        }
    }
}

impl DirectStatus {
    pub fn can_select(self) -> bool {
        !matches!(self, Self::DesktopUnavailable | Self::PhoneUnavailable)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DesktopUnavailable => "macOS 不支持此点对点 Wi‑Fi 模式",
            Self::PhoneUnavailable => "此手机不支持并行点对点 Wi‑Fi",
            Self::Ready => "点对点 Wi‑Fi 可尝试",
            Self::Starting => "正在建立独立的 Wi‑Fi 链路",
            Self::Joining => "等待手机加入直连网络",
            Self::AwaitingFrames => "正在验证点对点视频通路",
            Self::Failed => "点对点 Wi‑Fi 未建立",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lens {
    Front,
    Rear,
}

impl Lens {
    pub fn command(self) -> &'static [u8] {
        match self {
            Self::Front => b"VLENS:F",
            Self::Rear => b"VLENS:R",
        }
    }

    pub fn bit(self) -> u8 {
        match self {
            Self::Front => 1,
            Self::Rear => 2,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Status {
    pub wifi: bool,
    pub wifi_direct: bool,
    pub direct: DirectStatus,
    pub bluetooth: bool,
    pub live: Option<Source>,
    pub lens: Option<Lens>,
    pub lenses: u8,
    pub fps: Option<f32>,
}

#[derive(Default)]
pub struct Inbox {
    state: Mutex<InboxState>,
    pub recordings: crate::recording::Recorder,
}

#[derive(Default)]
struct InboxState {
    status: Status,
    last_frame: Option<Instant>,
    frame: Option<Vec<u8>>,
}

impl Inbox {
    pub fn clear(&self) {
        *self.state.lock().unwrap() = InboxState::default();
    }

    pub fn clear_picture(&self) {
        self.state.lock().unwrap().clear_picture();
    }

    fn clear_source_picture(&self, source: Source) {
        let mut state = self.state.lock().unwrap();
        if state.status.live == Some(source) {
            state.clear_picture();
        }
    }

    pub fn lens_ready(&self, lens: Lens, available: u8) {
        let mut state = self.state.lock().unwrap();
        if state.status.lens != Some(lens) {
            state.clear_picture();
        }
        state.status.lens = Some(lens);
        state.status.lenses = available;
    }

    pub fn lens_closed(&self) {
        let mut state = self.state.lock().unwrap();
        state.status.lens = None;
        state.clear_picture();
    }

    pub fn enable_bluetooth(&self, enabled: bool) {
        self.state.lock().unwrap().status.bluetooth = enabled;
    }

    fn set_network(&self, source: Source, connected: bool) {
        let mut state = self.state.lock().unwrap();
        match source {
            Source::Wifi => state.status.wifi = connected,
            Source::DirectWifi => state.status.wifi_direct = connected,
            Source::Bluetooth => return,
        }
        if !connected && state.status.live == Some(source) {
            state.clear_picture();
        }
    }

    pub fn set_direct(&self, status: DirectStatus) {
        self.state.lock().unwrap().status.direct = status;
    }

    pub fn status(&self) -> Status {
        let state = self.state.lock().unwrap();
        let mut status = state.status;
        let expiry = match status.live {
            Some(Source::Wifi | Source::DirectWifi) => Duration::from_secs(3),
            _ => Duration::from_secs(12),
        };
        if state.last_frame.is_some_and(|last| last.elapsed() > expiry) {
            status.live = None;
            status.fps = None;
        }
        status
    }

    pub fn take_frame(&self) -> Option<Vec<u8>> {
        self.state.lock().unwrap().frame.take()
    }

    pub fn publish(&self, source: Source, picture: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        if state.status.lens.is_none() {
            return;
        }
        let now = Instant::now();
        state.status.fps = if state.status.live == Some(source) {
            state.last_frame.map(|last| {
                let rate = 1.0 / now.duration_since(last).as_secs_f32().max(0.001);
                state
                    .status
                    .fps
                    .map_or(rate, |old| old * 0.75 + rate * 0.25)
            })
        } else {
            None
        };
        state.last_frame = Some(now);
        state.status.live = Some(source);
        self.recordings.video(&picture);
        state.frame = Some(picture);
    }
}

impl InboxState {
    fn clear_picture(&mut self) {
        self.status.live = None;
        self.status.fps = None;
        self.last_frame = None;
        self.frame = None;
    }
}

pub fn decode(picture: Vec<u8>) -> Option<image::RgbaImage> {
    if let Some(thumbnail) = picture.strip_prefix(b"PMB2") {
        return decode_radio(thumbnail);
    }
    let mut reader =
        image::ImageReader::with_format(Cursor::new(picture), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1280);
    limits.max_image_height = Some(1280);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok().map(image::DynamicImage::into_rgba8)
}

fn decode_radio(picture: &[u8]) -> Option<image::RgbaImage> {
    let (dimensions, compressed) = picture.split_at_checked(2)?;
    let width = u32::from(dimensions[0]);
    let height = u32::from(dimensions[1]);
    if !(32..=128).contains(&width) || width % 16 != 0 || height * 16 != width * 9 {
        return None;
    }
    let luma_len = (width * height / 2) as usize;
    let expected = luma_len + (width / 4 * height.div_ceil(4)) as usize;
    let mut packed = Vec::with_capacity(expected);
    ZlibDecoder::new(compressed)
        .take((expected + 1) as u64)
        .read_to_end(&mut packed)
        .ok()?;
    if packed.len() != expected {
        return None;
    }
    let (luma, chroma) = packed.split_at(luma_len);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let pair = luma[((y * width + x) / 2) as usize];
            let lum = if x % 2 == 0 { pair >> 4 } else { pair & 15 };
            let uv = chroma[((y / 4) * (width / 4) + x / 4) as usize];
            let luma = (i32::from(lum) * 17 - 16).max(0) * 298;
            let cb = i32::from(uv >> 4) * 16 - 128;
            let cr = i32::from(uv & 15) * 16 - 128;
            let byte = |value: i32| ((value + 128) >> 8).clamp(0, 255) as u8;
            pixels.extend_from_slice(&[
                byte(luma + 409 * cr),
                byte(luma - 100 * cb - 208 * cr),
                byte(luma + 516 * cb),
                255,
            ]);
        }
    }
    image::RgbaImage::from_raw(width, height, pixels)
}

#[derive(Default)]
pub struct Fragments {
    id: u16,
    total: usize,
    bytes: Vec<u8>,
}

impl Fragments {
    pub fn accept(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        if packet.len() <= FRAGMENT_HEADER || !packet.starts_with(BLE_PREFIX) {
            return None;
        }
        let id = u16::from_le_bytes([packet[5], packet[6]]);
        let offset = usize::from(u16::from_le_bytes([packet[7], packet[8]]));
        let total = usize::from(u16::from_le_bytes([packet[9], packet[10]]));
        let data = &packet[FRAGMENT_HEADER..];
        if total == 0 || total > MAX_BLE_JPEG || offset + data.len() > total {
            return None;
        }
        if offset == 0 {
            self.id = id;
            self.total = total;
            self.bytes.clear();
        }
        if self.id != id || self.total != total || self.bytes.len() != offset {
            return None;
        }
        self.bytes.extend_from_slice(data);
        (self.bytes.len() == total).then(|| std::mem::take(&mut self.bytes))
    }
}

pub struct LanCamera {
    port: u16,
    key: [u8; 16],
    task: JoinHandle<()>,
    inbox: Arc<Inbox>,
    source: Source,
}

impl LanCamera {
    pub async fn open(inbox: Arc<Inbox>) -> Result<Self> {
        Self::listen(inbox, Ipv4Addr::UNSPECIFIED, Source::Wifi).await
    }

    pub async fn open_direct(inbox: Arc<Inbox>, address: Ipv4Addr) -> Result<Self> {
        Self::listen(inbox, address, Source::DirectWifi).await
    }

    async fn listen(inbox: Arc<Inbox>, address: Ipv4Addr, source: Source) -> Result<Self> {
        let key = random_key()?;
        let listener = TcpListener::bind(SocketAddrV4::new(address, 0)).await?;
        let port = listener.local_addr()?.port();
        let frames = Arc::clone(&inbox);
        let task = tokio::spawn(async move {
            let cipher = Aes128Gcm::new(&key.into());
            let mut seen = HashSet::new();
            while let Ok((socket, _)) = listener.accept().await {
                let Ok(Ok((socket, prefix))) = timeout(
                    Duration::from_secs(3),
                    authenticate(socket, &cipher, &mut seen),
                )
                .await
                else {
                    continue;
                };
                frames.set_network(source, true);
                let _ = receive(socket, &cipher, prefix, source, &frames).await;
                frames.set_network(source, false);
            }
        });
        Ok(Self {
            port,
            key,
            task,
            inbox,
            source,
        })
    }

    pub fn offer(&self, direct_address: Option<Ipv4Addr>) -> Vec<Vec<u8>> {
        let mut addresses = Vec::new();
        if let Ok(interfaces) = if_addrs::get_if_addrs() {
            for interface in interfaces {
                let std::net::IpAddr::V4(ip) = interface.ip() else {
                    continue;
                };
                if Some(ip) != direct_address
                    && (ip.is_private() || ip.is_link_local())
                    && !addresses.contains(&ip)
                {
                    addresses.push(ip);
                }
            }
        }
        if addresses.is_empty() {
            return Vec::new();
        }
        let mut packets = vec![[b"VKEY".as_slice(), &self.key].concat()];
        for address in addresses.into_iter().take(8) {
            packets.push(
                [
                    b"VNET".as_slice(),
                    &address.octets(),
                    &self.port.to_be_bytes(),
                ]
                .concat(),
            );
        }
        packets.push(b"VDIAL".to_vec());
        packets
    }

    pub fn direct_offer(&self) -> [u8; 18] {
        let mut offer = [0; 18];
        offer[..2].copy_from_slice(&self.port.to_be_bytes());
        offer[2..].copy_from_slice(&self.key);
        offer
    }
}

impl Drop for LanCamera {
    fn drop(&mut self) {
        self.task.abort();
        self.inbox.set_network(self.source, false);
    }
}

fn random_key() -> Result<[u8; 16]> {
    let mut key = [0; 16];
    getrandom::fill(&mut key).map_err(|err| anyhow::anyhow!("无法生成摄像头会话密钥：{err}"))?;
    Ok(key)
}

fn nonce(prefix: [u8; 8], sequence: u32) -> [u8; 12] {
    let mut bytes = [0; 12];
    bytes[..8].copy_from_slice(&prefix);
    bytes[8..].copy_from_slice(&sequence.to_be_bytes());
    bytes
}

async fn authenticate(
    mut socket: TcpStream,
    cipher: &Aes128Gcm,
    seen: &mut HashSet<[u8; 8]>,
) -> Result<(TcpStream, [u8; 8])> {
    socket.set_nodelay(true)?;
    let mut hello = [0; 12];
    socket.read_exact(&mut hello).await?;
    if &hello[..4] != b"PMV1" {
        bail!("未知的摄像头协议");
    }
    let prefix: [u8; 8] = hello[4..].try_into()?;
    if read_record(&mut socket, cipher, prefix, 0, 17).await? != [0] || !seen.insert(prefix) {
        bail!("摄像头会话认证失败");
    }
    acknowledge(&mut socket, cipher, prefix, u32::MAX).await?;
    Ok((socket, prefix))
}

async fn receive(
    mut socket: TcpStream,
    cipher: &Aes128Gcm,
    prefix: [u8; 8],
    source: Source,
    inbox: &Inbox,
) -> Result<()> {
    for sequence in 1..i32::MAX as u32 {
        let record = timeout(
            Duration::from_secs(5),
            read_record(&mut socket, cipher, prefix, sequence, MAX_JPEG + 17),
        )
        .await
        .context("局域网摄像头连接超时")??;
        match record.split_first() {
            Some((&0, [])) => {}
            Some((&1, jpeg)) if !jpeg.is_empty() => inbox.publish(source, jpeg.to_vec()),
            Some((&2, [])) => inbox.clear_source_picture(source),
            _ => bail!("无效的摄像头帧"),
        }
        timeout(
            Duration::from_secs(2),
            acknowledge(&mut socket, cipher, prefix, sequence | 0x8000_0000),
        )
        .await??;
    }
    Ok(())
}

async fn acknowledge(
    socket: &mut TcpStream,
    cipher: &Aes128Gcm,
    prefix: [u8; 8],
    sequence: u32,
) -> Result<()> {
    let ack = cipher
        .encrypt(&Nonce::from(nonce(prefix, sequence)), &[0_u8][..])
        .map_err(|_| anyhow::anyhow!("摄像头会话确认失败"))?;
    let mut packet = [0_u8; 21];
    packet[..4].copy_from_slice(&17_u32.to_be_bytes());
    packet[4..].copy_from_slice(&ack);
    socket.write_all(&packet).await?;
    Ok(())
}

async fn read_record(
    socket: &mut TcpStream,
    cipher: &Aes128Gcm,
    prefix: [u8; 8],
    sequence: u32,
    maximum: usize,
) -> Result<Vec<u8>> {
    let length = socket.read_u32().await? as usize;
    if !(17..=maximum).contains(&length) {
        bail!("摄像头帧长度无效");
    }
    let mut encrypted = vec![0; length];
    socket.read_exact(&mut encrypted).await?;
    cipher
        .decrypt(&Nonce::from(nonce(prefix, sequence)), encrypted.as_ref())
        .map_err(|_| anyhow::anyhow!("摄像头帧认证失败"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fragment(offset: u16, data: &[u8]) -> Vec<u8> {
        [
            BLE_PREFIX,
            &1_u16.to_le_bytes(),
            &offset.to_le_bytes(),
            &4_u16.to_le_bytes(),
            data,
        ]
        .concat()
    }

    #[test]
    fn bluetooth_thumbnail_keeps_color_and_landscape_dimensions() {
        let mut packed = vec![0x88_u8; 32 * 18 / 2];
        packed.extend([0xc8; 8 * 5]);
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&packed).unwrap();
        let mut frame = b"PMB2\x20\x12".to_vec();
        frame.extend(encoder.finish().unwrap());
        let picture = decode(frame).unwrap();
        assert_eq!(picture.dimensions(), (32, 18));
        let [r, g, b, _] = picture.get_pixel(12, 8).0;
        assert!(b > r && r > g);
    }

    #[tokio::test]
    async fn lan_authenticates_and_receives_color_landscape_frames() -> Result<()> {
        verify_network_video(Source::Wifi).await
    }

    #[tokio::test]
    async fn direct_video_has_its_own_source_and_clears_it_after_disconnect() -> Result<()> {
        verify_network_video(Source::DirectWifi).await
    }

    async fn verify_network_video(source: Source) -> Result<()> {
        let inbox = Arc::new(Inbox::default());
        inbox.lens_ready(Lens::Front, 3);
        let server = if source == Source::DirectWifi {
            LanCamera::open_direct(Arc::clone(&inbox), Ipv4Addr::LOCALHOST).await?
        } else {
            LanCamera::open(Arc::clone(&inbox)).await?
        };
        let cipher = Aes128Gcm::new(&server.key.into());
        let prefix = [12_u8; 8];
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).await?;
        socket.set_nodelay(true)?;
        let mut landscape = Vec::new();
        let rgba = image::RgbImage::from_pixel(1280, 720, image::Rgb([45, 150, 215]));
        image::codecs::jpeg::JpegEncoder::new(&mut landscape).encode_image(&rgba)?;
        let frame = [vec![1], landscape].concat();
        timeout(Duration::from_secs(4), async {
            socket
                .write_all(&[b"PMV1".as_slice(), &prefix].concat())
                .await?;
            for sequence in 0..25_u32 {
                let record = if sequence == 0 { &[0][..] } else { &frame };
                let encrypted = cipher
                    .encrypt(&Nonce::from(nonce(prefix, sequence)), record)
                    .unwrap();
                socket.write_u32(encrypted.len() as u32).await?;
                socket.write_all(&encrypted).await?;
                let ack = if sequence == 0 {
                    u32::MAX
                } else {
                    sequence | 0x8000_0000
                };
                assert_eq!(
                    read_record(&mut socket, &cipher, prefix, ack, 17).await?,
                    [0]
                );
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let state = inbox.status();
        assert_eq!(state.wifi, source == Source::Wifi);
        assert_eq!(state.wifi_direct, source == Source::DirectWifi);
        assert!(state.live == Some(source));
        let decoded = decode(inbox.take_frame().unwrap()).unwrap();
        assert_eq!(decoded.dimensions(), (1280, 720));
        let [r, g, b, _] = decoded.get_pixel(300, 270).0;
        assert!(b > g && g > r);
        assert!(inbox.take_frame().is_none());
        drop(server);
        assert!(!inbox.status().wifi && !inbox.status().wifi_direct);
        assert!(inbox.status().live.is_none());
        Ok(())
    }

    #[test]
    fn reassembles_only_contiguous_camera_packets() {
        let mut fragments = Fragments::default();
        assert_eq!(fragments.accept(&fragment(2, b"cd")), None);
        assert_eq!(fragments.accept(&fragment(0, b"ab")), None);
        assert_eq!(
            fragments.accept(&fragment(2, b"cd")),
            Some(b"abcd".to_vec())
        );
    }
}
