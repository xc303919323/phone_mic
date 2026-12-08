use crate::{
    camera::{DirectStatus, Inbox, LanCamera, Preference},
    camera_command,
};
use anyhow::Result;
use btleplug::{api::Characteristic, platform::Peripheral};
use std::{
    collections::{HashSet, VecDeque},
    net::{IpAddr, Ipv4Addr},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::time::Instant;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

type Started = SyncSender<Result<Option<Ipv4Addr>>>;

struct Credentials {
    ssid: String,
    password: String,
}

impl Credentials {
    fn generate() -> Result<Self> {
        let mut random = [0; 20];
        getrandom::fill(&mut random).map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(Self {
            ssid: format!(
                "DIRECT-PM-{:08X}",
                u32::from_be_bytes(random[..4].try_into()?)
            ),
            password: format!("{:032x}", u128::from_be_bytes(random[4..].try_into()?)),
        })
    }

    fn to_offer(&self) -> Vec<u8> {
        [
            &[self.ssid.len() as u8],
            self.ssid.as_bytes(),
            self.password.as_bytes(),
        ]
        .concat()
    }
}

struct Host {
    ready: Receiver<Result<Option<Ipv4Addr>>>,
    worker: JoinHandle<()>,
    cancel: Arc<AtomicBool>,
    previous_ips: HashSet<Ipv4Addr>,
}

impl Host {
    fn start(credentials: Credentials) -> Result<Self> {
        let previous_ips = local_addresses()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&cancel);
        let (result, ready) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("PhoneMic direct Wi-Fi".into())
            .spawn(move || {
                if let Err(error) = host_network(credentials, &stopped, &result) {
                    let _ = result.try_send(Err(error));
                }
            })?;
        Ok(Self {
            ready,
            worker,
            cancel,
            previous_ips,
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn local_addresses() -> std::io::Result<HashSet<Ipv4Addr>> {
    Ok(if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) => Some(ip),
            _ => None,
        })
        .collect())
}

#[cfg(target_os = "linux")]
use linux::host_network;
#[cfg(target_os = "windows")]
use windows::host_network;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn host_network(_: Credentials, _: &AtomicBool, _: &Started) -> Result<()> {
    anyhow::bail!("此电脑系统不支持点对点 Wi‑Fi")
}

enum Stage {
    Idle,
    Starting(Vec<u8>, Instant),
    Joining(Option<Ipv4Addr>, Instant),
    Streaming(Instant),
    Failed,
}

pub struct Link {
    inbox: Arc<Inbox>,
    stage: Stage,
    preference: Preference,
    phone_supported: bool,
    camera_requested: bool,
    token: u16,
    writes: VecDeque<Vec<u8>>,
    host: Option<Host>,
    camera: Option<LanCamera>,
    address: Option<(Ipv4Addr, Instant)>,
}

impl Link {
    pub fn new(inbox: Arc<Inbox>) -> Self {
        Self {
            inbox,
            stage: Stage::Idle,
            preference: Preference::Auto,
            phone_supported: false,
            camera_requested: false,
            token: 0,
            writes: VecDeque::new(),
            host: None,
            camera: None,
            address: None,
        }
    }

    pub fn select(&mut self, preference: Preference) {
        self.preference = preference;
        if preference == Preference::Wifi {
            self.camera_requested = false;
        }
        self.retry();
    }

    pub fn retry(&mut self) {
        if self.phone_supported && self.preference == Preference::DirectWifi {
            self.camera_requested = true;
        }
        if matches!(self.stage, Stage::Failed) {
            self.stage = Stage::Idle;
            self.inbox.set_direct(DirectStatus::Ready);
        }
    }

    pub fn negotiating(&self) -> bool {
        matches!(self.stage, Stage::Starting(..) | Stage::Joining(..)) || !self.writes.is_empty()
    }

    pub fn camera_closed(&mut self) {
        self.camera_requested = false;
    }

    pub fn excluded_address(&self) -> Option<Ipv4Addr> {
        self.address.and_then(|(ip, expires)| {
            (self.host.is_some() || Instant::now() < expires).then_some(ip)
        })
    }

    fn stop(&mut self, failed: bool) {
        self.writes.clear();
        if matches!(self.stage, Stage::Joining(..) | Stage::Streaming(..)) {
            self.writes
                .push_back([b"DEND".as_slice(), &self.token.to_le_bytes()].concat());
        }
        self.camera.take();
        self.host.take();
        if let Some((_, expires)) = &mut self.address {
            *expires = Instant::now() + Duration::from_secs(4);
        }
        self.stage = if failed { Stage::Failed } else { Stage::Idle };
        self.inbox.set_direct(if failed {
            DirectStatus::Failed
        } else {
            DirectStatus::Ready
        });
    }

    pub async fn poll(&mut self, phone: &Peripheral, control: &Characteristic) {
        if !self.phone_supported {
            return;
        }
        let status = self.inbox.status();
        let wanted = (self.camera_requested || status.lens.is_some())
            && match self.preference {
                Preference::Auto => !status.wifi,
                Preference::DirectWifi => true,
                Preference::Wifi => false,
            };
        if !wanted && self.host.is_some() {
            self.stop(false);
        }
        if let Some(write) = self.writes.pop_front() {
            if !camera_command(phone, control, &write).await && self.host.is_some() {
                self.stop(true);
            }
            return;
        }
        if !wanted {
            return;
        }
        if self
            .host
            .as_ref()
            .is_some_and(|host| host.worker.is_finished())
        {
            self.stop(true);
            return;
        }
        match &mut self.stage {
            Stage::Idle => {
                let started = Credentials::generate().and_then(|credentials| {
                    let offer = credentials.to_offer();
                    Ok((offer, Host::start(credentials)?))
                });
                match started {
                    Ok((offer, host)) => {
                        self.token = self.token.wrapping_add(1);
                        self.stage =
                            Stage::Starting(offer, Instant::now() + Duration::from_secs(18));
                        self.host = Some(host);
                        self.inbox.set_direct(DirectStatus::Starting);
                    }
                    Err(_) => self.stop(true),
                }
            }
            Stage::Starting(offer, deadline) => {
                let Some(host) = &self.host else { return };
                match host.ready.try_recv() {
                    Ok(Ok(ip)) => {
                        self.writes = fragments(b"DTMP", self.token, offer);
                        self.stage = Stage::Joining(ip, Instant::now() + Duration::from_secs(55));
                        self.inbox.set_direct(DirectStatus::Joining);
                    }
                    Err(TryRecvError::Empty) if Instant::now() < *deadline => {}
                    _ => self.stop(true),
                }
            }
            Stage::Joining(_, deadline) if Instant::now() >= *deadline => self.stop(true),
            Stage::Streaming(last_seen) => {
                if status.wifi_direct {
                    *last_seen = Instant::now();
                } else if last_seen.elapsed() > Duration::from_secs(8) {
                    self.stop(true);
                }
            }
            _ => {}
        }
    }

    pub async fn notification(&mut self, bytes: &[u8]) -> bool {
        if bytes == b"PMVREQ" {
            self.camera_requested = true;
            self.retry();
            return true;
        }
        if bytes == b"PMDC" {
            if !self.phone_supported && cfg!(any(target_os = "windows", target_os = "linux")) {
                self.phone_supported = true;
                self.inbox.set_direct(DirectStatus::Ready);
            }
            return true;
        }

        if let [b'P', b'M', b'D', b'S', lo, hi] = bytes {
            if u16::from_le_bytes([*lo, *hi]) == self.token
                && matches!(self.stage, Stage::Joining(..) | Stage::Streaming(..))
            {
                self.stop(true);
            }
            return true;
        }

        let [b'P', b'M', b'D', b'R', lo, hi, a, b, c, d] = bytes else {
            return false;
        };
        let (Stage::Joining(offered_ip, _), Some(host)) = (&self.stage, &self.host) else {
            return true;
        };
        if u16::from_le_bytes([*lo, *hi]) != self.token {
            return true;
        }
        let ip = Ipv4Addr::new(*a, *b, *c, *d);
        let expected = offered_ip.map_or_else(
            || !host.previous_ips.contains(&ip),
            |expected| expected == ip,
        );
        if !ip.is_private() || !expected || !local_addresses().is_ok_and(|ips| ips.contains(&ip)) {
            self.stop(true);
            return true;
        }
        self.address = Some((ip, Instant::now()));
        let Ok(camera) = LanCamera::open_direct(Arc::clone(&self.inbox), ip).await else {
            self.stop(true);
            return true;
        };
        self.writes = fragments(b"DVID", self.token, &camera.direct_offer());
        self.camera = Some(camera);
        self.stage = Stage::Streaming(Instant::now());
        self.inbox.set_direct(DirectStatus::AwaitingFrames);
        true
    }
}

#[cfg(test)]
#[test]
fn selecting_direct_wifi_can_prepare_video_before_the_camera_opens() {
    let mut link = Link::new(Arc::new(Inbox::default()));
    link.phone_supported = true;
    assert!(!link.camera_requested);
    link.select(Preference::DirectWifi);
    assert!(link.camera_requested);
    link.camera_closed();
    assert!(!link.camera_requested);
    link.retry();
    assert!(link.camera_requested);
    link.select(Preference::Wifi);
    assert!(!link.camera_requested);
}

fn fragments(prefix: &[u8; 4], token: u16, bytes: &[u8]) -> VecDeque<Vec<u8>> {
    assert!(u8::try_from(bytes.len()).is_ok());
    bytes
        .chunks(12)
        .enumerate()
        .map(|(index, chunk)| {
            [
                prefix.as_slice(),
                &token.to_le_bytes(),
                &[(index * 12) as u8, bytes.len() as u8],
                chunk,
            ]
            .concat()
        })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
#[tokio::test]
async fn macos_ignores_the_phones_direct_wifi_capability() {
    let inbox = Arc::new(Inbox::default());
    let mut link = Link::new(Arc::clone(&inbox));
    assert!(link.notification(b"PMDC").await);
    assert!(inbox.status().direct == DirectStatus::DesktopUnavailable);
    assert!(!link.phone_supported);
    assert!(!link.negotiating());
}
