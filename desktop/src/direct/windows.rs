use super::{Credentials, Started};
use ::windows::{
    core::HSTRING,
    Devices::WiFiDirect::{
        WiFiDirectAdvertisementPublisher, WiFiDirectAdvertisementPublisherStatus,
        WiFiDirectConnectionListener, WiFiDirectConnectionRequest,
        WiFiDirectConnectionRequestedEventArgs, WiFiDirectConnectionStatus, WiFiDirectDevice,
    },
    Foundation::{AsyncStatus, EventRegistrationToken, IAsyncOperation, TypedEventHandler},
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};
use anyhow::{bail, Result};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct Group {
    publisher: WiFiDirectAdvertisementPublisher,
    listener: WiFiDirectConnectionListener,
    token: EventRegistrationToken,
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = self.listener.RemoveConnectionRequested(self.token);
        let _ = self.publisher.Stop();
    }
}

struct Peer {
    operation: IAsyncOperation<WiFiDirectDevice>,
    _request: WiFiDirectConnectionRequest,
    deadline: Instant,
}

impl Drop for Peer {
    fn drop(&mut self) {
        if self.operation.Status().ok() == Some(AsyncStatus::Started) {
            let _ = self.operation.Cancel();
        }
    }
}

pub(super) fn host_network(
    credentials: Credentials,
    cancelled: &AtomicBool,
    ready: &Started,
) -> Result<()> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _apartment = Apartment;
    let publisher = WiFiDirectAdvertisementPublisher::new()?;
    let advertisement = publisher.Advertisement()?;
    advertisement.SetIsAutonomousGroupOwnerEnabled(true)?;
    let legacy = advertisement.LegacySettings()?;
    legacy.SetIsEnabled(true)?;
    legacy.SetSsid(&HSTRING::from(credentials.ssid))?;
    legacy
        .Passphrase()?
        .SetPassword(&HSTRING::from(credentials.password))?;

    let (incoming, requests) = mpsc::sync_channel(1);
    let listener = WiFiDirectConnectionListener::new()?;
    let token = listener.ConnectionRequested(&TypedEventHandler::<
        WiFiDirectConnectionListener,
        WiFiDirectConnectionRequestedEventArgs,
    >::new(move |_, args| {
        if let Some(args) = args {
            let request = args.GetConnectionRequest()?;
            let _ = incoming.try_send(request);
        }
        Ok(())
    }))?;
    let group = Group {
        publisher,
        listener,
        token,
    };
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    group.publisher.Start()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let status = group.publisher.Status()?;
        if status == WiFiDirectAdvertisementPublisherStatus::Started {
            break;
        }
        if status == WiFiDirectAdvertisementPublisherStatus::Aborted || Instant::now() >= deadline {
            bail!("Windows 未能启动独立的 Wi‑Fi Direct 端口。");
        }
        thread::sleep(Duration::from_millis(100));
    }
    if ready.send(Ok(None)).is_err() {
        return Ok(());
    }

    let mut pending: Option<Peer> = None;
    let mut connected: Option<WiFiDirectDevice> = None;
    while !cancelled.load(Ordering::Acquire)
        && group.publisher.Status()? == WiFiDirectAdvertisementPublisherStatus::Started
    {
        if connected.as_ref().is_some_and(|device| {
            device.ConnectionStatus().ok() == Some(WiFiDirectConnectionStatus::Disconnected)
        }) {
            connected.take();
        }
        if let Some(peer) = pending.take() {
            match peer.operation.Status()? {
                AsyncStatus::Completed => connected = peer.operation.GetResults().ok(),
                AsyncStatus::Started if Instant::now() < peer.deadline => pending = Some(peer),
                _ => {}
            }
        }
        if let Ok(request) = requests.try_recv() {
            if pending.is_none() && connected.is_none() {
                let id = request.DeviceInformation()?.Id()?;
                let operation = WiFiDirectDevice::FromIdAsync(&id)?;
                pending = Some(Peer {
                    operation,
                    _request: request,
                    deadline: Instant::now() + Duration::from_secs(10),
                });
            } else {
                let _ = request.Close();
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    if let Some(device) = connected {
        let _ = device.Close();
    }
    Ok(())
}
