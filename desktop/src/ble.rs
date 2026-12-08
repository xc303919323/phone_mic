use crate::{AUDIO, CONTROL, SERVICE};
use anyhow::{bail, Context, Result};
use btleplug::api::{Central, CentralEvent, Characteristic, Peripheral as _, ScanFilter};
use btleplug::platform::{Adapter, Peripheral, PeripheralId};
use futures::StreamExt;
use std::collections::HashSet;
use std::future::Future;
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, watch};
use tokio::time::{timeout, Duration, Instant};

const SCAN_WINDOW: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(4);

pub struct Heartbeat {
    last_activity: Instant,
    last_ping: Instant,
    missed: u8,
}

impl Heartbeat {
    pub fn new(now: Instant) -> Self {
        Self {
            last_activity: now,
            last_ping: now,
            missed: 0,
        }
    }

    pub fn activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.missed = 0;
    }

    pub fn needs_ping(&self, now: Instant) -> bool {
        now.duration_since(self.last_ping) >= PING_INTERVAL
    }

    pub fn sent_ping(&mut self, now: Instant) {
        self.last_ping = now;
    }

    pub fn check_reply(&mut self, now: Instant, accepted: bool) -> bool {
        if accepted {
            self.activity(now);
        } else {
            self.missed = self.missed.saturating_add(1);
        }
        self.missed < 3 || now.duration_since(self.last_activity) < 2 * PING_INTERVAL
    }
}

pub async fn discover(
    adapter: &Adapter,
    mut found: impl FnMut(String, Peripheral),
    cancel: &mut (impl Future<Output = ()> + Unpin),
) -> Result<()> {
    let mut events = timeout(Duration::from_secs(3), adapter.events())
        .await
        .context("系统蓝牙未响应，请重新搜索。")??;
    let scan = async {
        timeout(
            Duration::from_secs(3),
            adapter.start_scan(ScanFilter {
                services: vec![SERVICE],
            }),
        )
        .await
        .context("蓝牙搜索超时，请重新搜索。")??;

        let mut seen = HashSet::new();
        let _ = timeout(SCAN_WINDOW, async {
            while let Some(event) = events.next().await {
                let id = match event {
                    CentralEvent::DeviceDiscovered(id) | CentralEvent::DeviceUpdated(id) => id,
                    CentralEvent::ServicesAdvertisement { id, services }
                        if services.contains(&SERVICE) =>
                    {
                        id
                    }
                    _ => continue,
                };
                if seen.contains(&id) {
                    continue;
                }
                let Ok(phone) = adapter.peripheral(&id).await else {
                    continue;
                };
                let Ok(Some(properties)) = phone.properties().await else {
                    continue;
                };
                if properties.services.contains(&SERVICE)
                    && (!cfg!(target_os = "linux") || properties.rssi.is_some())
                {
                    seen.insert(id);
                    found(
                        properties.local_name.unwrap_or_else(|| "手机麦克风".into()),
                        phone,
                    );
                }
            }
        })
        .await;
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::select! {
        result = scan => result,
        _ = cancel => Ok(()),
    };
    let stopped = timeout(Duration::from_secs(2), adapter.stop_scan()).await;
    result?;
    stopped.context("蓝牙扫描未能结束，请重新搜索。")??;
    Ok(())
}

pub struct Channels {
    pub audio: Characteristic,
    pub control: Characteristic,
}

fn channels(phone: &Peripheral) -> Option<Channels> {
    let mut characteristics = phone
        .characteristics()
        .into_iter()
        .filter(|c| c.service_uuid == SERVICE);
    let mut audio = None;
    let mut control = None;
    for characteristic in &mut characteristics {
        match characteristic.uuid {
            AUDIO => audio = Some(characteristic),
            CONTROL => control = Some(characteristic),
            _ => {}
        }
    }
    Some(Channels {
        audio: audio?,
        control: control?,
    })
}

pub async fn prepare(phone: &Peripheral) -> Result<Channels> {
    timeout(Duration::from_secs(15), phone.connect())
        .await
        .context("蓝牙连接超时，请重新搜索手机。")??;
    // CoreBluetooth already resolves characteristics as part of connect().
    if let Some(channels) = channels(phone) {
        return Ok(channels);
    }
    timeout(Duration::from_secs(8), phone.discover_services())
        .await
        .context("查询手机的 BLE 服务超时")??;
    channels(phone).context("手机缺少 PhoneMic 音频服务。")
}

pub async fn wait_for_scan(scan: Option<watch::Receiver<bool>>) {
    if let Some(mut scan) = scan {
        let _ = scan.wait_for(|finished| *finished).await;
    }
}

pub async fn rediscover(adapter: &Adapter, id: &PeripheralId) -> Result<Peripheral> {
    let (found, mut result) = oneshot::channel();
    let (stop, cancelled) = oneshot::channel();
    let mut handoff = Some((found, stop));
    let mut cancel = futures::FutureExt::map(cancelled, |_| ());
    if let Ok(phone) = adapter.peripheral(id).await {
        // On macOS the previous peripheral object is invalid after a disconnect.
        // Other platforms can often reopen a known device without another advert.
        if !cfg!(target_os = "macos") {
            return Ok(phone);
        }
    }
    discover(
        adapter,
        |_, phone| {
            if &phone.id() == id {
                if let Some((found, stop)) = handoff.take() {
                    let _ = found.send(phone);
                    let _ = stop.send(());
                }
            }
        },
        &mut cancel,
    )
    .await?;
    result.try_recv().context("正在等待原手机重新广播。")
}

pub async fn disconnected(adapter: &Adapter, id: PeripheralId) {
    if let Ok(mut events) = adapter.events().await {
        while let Some(event) = events.next().await {
            if matches!(event, CentralEvent::DeviceDisconnected(peer) if peer == id) {
                return;
            }
        }
    }
    // The control-channel heartbeat still detects loss if the event stream fails.
    std::future::pending().await
}

#[cfg(target_os = "macos")]
pub struct IdleSleepGuard(std::process::Child);

#[cfg(target_os = "macos")]
impl IdleSleepGuard {
    pub fn start() -> Option<Self> {
        use std::process::{Command, Stdio};
        // Keep the system awake while the microphone is in use. The display
        // can still sleep, and -w ends the assertion if the app is terminated.
        Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
            .map(Self)
    }
}

#[cfg(target_os = "macos")]
impl Drop for IdleSleepGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Preparation {
    pub id: PeripheralId,
    result: oneshot::Receiver<Result<Channels>>,
    claim: oneshot::Sender<()>,
}

impl Preparation {
    pub fn start(
        runtime: &Runtime,
        phone: Peripheral,
        scan: Option<watch::Receiver<bool>>,
    ) -> Self {
        let id = phone.id();
        let (sender, result) = oneshot::channel();
        let (claim, mut claimed) = oneshot::channel();
        runtime.spawn(async move {
            let mut started = false;
            let result = tokio::select! {
                result = async {
                    wait_for_scan(scan).await;
                    started = true;
                    prepare(&phone).await
                } => Some(result),
                _ = &mut claimed => None,
            };
            match result {
                Some(Ok(channels)) => {
                    // The connection belongs to the preparation until the user
                    // clicks Connect and the session claims it.
                    if sender.send(Ok(channels)).is_ok() && claimed.await.is_ok() {
                        return;
                    }
                }
                Some(Err(error)) => {
                    let _ = timeout(Duration::from_secs(2), phone.disconnect()).await;
                    let _ = sender.send(Err(error));
                    return;
                }
                None => {}
            }
            if started {
                let _ = timeout(Duration::from_secs(2), phone.disconnect()).await;
            }
        });
        Self { id, result, claim }
    }

    pub async fn claim(self) -> Result<Channels> {
        let channels = self.result.await.context("蓝牙连接准备已结束。")??;
        if self.claim.send(()).is_err() {
            bail!("蓝牙连接准备已结束。");
        }
        Ok(channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_sleep_with_a_live_peer_starts_a_ping_instead_of_disconnecting() {
        let start = Instant::now();
        let mut heartbeat = Heartbeat::new(start);
        let woke = start + Duration::from_secs(120);
        assert!(heartbeat.needs_ping(woke));
        heartbeat.sent_ping(woke);
        assert!(heartbeat.check_reply(woke, true));
        assert!(!heartbeat.needs_ping(woke));
        assert!(heartbeat.check_reply(woke + PING_INTERVAL, false));
    }

    #[test]
    fn sustained_ping_failure_requests_reconnection() {
        let start = Instant::now();
        let mut heartbeat = Heartbeat::new(start);
        assert!(heartbeat.check_reply(start + PING_INTERVAL, false));
        assert!(heartbeat.check_reply(start + 2 * PING_INTERVAL, false));
        assert!(!heartbeat.check_reply(start + 3 * PING_INTERVAL, false));
    }
}
