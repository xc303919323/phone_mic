use super::{Credentials, Started};
use anyhow::{bail, Context, Result};
use dbus::{
    arg::{PropMap, RefArg, Variant},
    blocking::{stdintf::org_freedesktop_dbus::Properties, Connection, Proxy},
    Path,
};
use std::{
    collections::HashMap,
    fs,
    net::Ipv4Addr,
    path::{Path as FilePath, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const NM: &str = "org.freedesktop.NetworkManager";
const MANAGER: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const WIFI_CAP_AP: u32 = 0x40;

struct Radio {
    path: Path<'static>,
    name: String,
    phy: PathBuf,
    state: u32,
    active: bool,
    can_host: bool,
}

impl Radio {
    fn idle(&self) -> bool {
        self.state == 30 && !self.active && !has_carrier(&self.name)
    }
}

struct VirtualInterface {
    name: String,
    index: String,
}

impl Drop for VirtualInterface {
    fn drop(&mut self) {
        if link_file(&self.name, "ifindex").as_deref() == Some(&self.index) {
            let _ = iw(&["dev", &self.name, "del"]);
        }
    }
}

struct Activation<'a> {
    bus: &'a Connection,
    path: Path<'static>,
}

impl Drop for Activation<'_> {
    fn drop(&mut self) {
        let _: std::result::Result<(), _> =
            proxy(self.bus, MANAGER).method_call(NM, "DeactivateConnection", (&self.path,));
    }
}

pub(super) fn host_network(
    credentials: Credentials,
    cancelled: &AtomicBool,
    ready: &Started,
) -> Result<()> {
    let bus = Connection::new_system().context("无法访问 NetworkManager")?;
    let radios = wifi_devices(&bus)?;
    let (radio, channel, _virtual_interface) = choose_radio(&bus, radios, &credentials, cancelled)?;
    if cancelled.load(Ordering::Acquire) || !still_idle(&bus, &radio)? {
        bail!("直连无线接口当前不可用。");
    }
    let address = unused_subnet()?;
    let settings = profile(&radio, &credentials, address, channel);
    let options = properties([
        ("persist", value("volatile".to_owned())),
        ("bind-activation", value("dbus-client".to_owned())),
    ]);
    let (_, path, _): (Path<'static>, Path<'static>, PropMap) = proxy(&bus, MANAGER).method_call(
        NM,
        "AddAndActivateConnection2",
        (
            settings,
            &radio.path,
            Path::new("/").map_err(anyhow::Error::msg)?,
            options,
        ),
    )?;
    let activation = Activation { bus: &bus, path };
    let deadline = Instant::now() + Duration::from_secs(9);
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let state: u32 = proxy(&bus, &*activation.path).get(ACTIVE, "State")?;
        if state == 2 && super::local_addresses()?.contains(&address) {
            break;
        }
        if state > 2 || Instant::now() >= deadline {
            bail!("Linux 未能启用独立的直连 Wi‑Fi 接口。");
        }
        thread::sleep(Duration::from_millis(150));
    }
    if ready.send(Ok(Some(address))).is_err() {
        return Ok(());
    }
    while !cancelled.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(400));
        let active: u32 = proxy(&bus, &*activation.path).get(ACTIVE, "State")?;
        if active != 2 {
            break;
        }
    }
    Ok(())
}

fn proxy<'a>(bus: &'a Connection, path: &'a str) -> Proxy<'a, &'a Connection> {
    bus.with_proxy(NM, path, Duration::from_secs(4))
}

fn wifi_devices(bus: &Connection) -> Result<Vec<Radio>> {
    let (paths,): (Vec<Path<'static>>,) = proxy(bus, MANAGER).method_call(NM, "GetDevices", ())?;
    let mut devices = Vec::new();
    for path in paths {
        let device = proxy(bus, &*path);
        if device.get::<u32>(DEVICE, "DeviceType")? != 2 {
            continue;
        }
        let name: String = device.get(DEVICE, "Interface")?;
        let Ok(phy) =
            fs::canonicalize(FilePath::new("/sys/class/net").join(&name).join("phy80211"))
        else {
            continue;
        };
        let state = device.get(DEVICE, "State")?;
        let active: Path<'static> = device.get(DEVICE, "ActiveConnection")?;
        let capabilities: u32 = device.get(WIRELESS, "WirelessCapabilities")?;
        devices.push(Radio {
            path,
            name,
            phy,
            state,
            active: &*active != "/",
            can_host: capabilities & WIFI_CAP_AP != 0,
        });
    }
    Ok(devices)
}

fn link_file(name: &str, key: &str) -> Option<String> {
    let value = fs::read_to_string(FilePath::new("/sys/class/net").join(name).join(key)).ok()?;
    Some(value.trim().to_owned())
}

fn has_carrier(name: &str) -> bool {
    link_file(name, "carrier").as_deref() == Some("1")
}

fn still_idle(bus: &Connection, radio: &Radio) -> Result<bool> {
    let device = proxy(bus, &*radio.path);
    let state: u32 = device.get(DEVICE, "State")?;
    let active: Path<'static> = device.get(DEVICE, "ActiveConnection")?;
    Ok(state == 30 && &*active == "/" && !has_carrier(&radio.name))
}

type Channel = (&'static str, u32);

fn choose_radio(
    bus: &Connection,
    mut radios: Vec<Radio>,
    credentials: &Credentials,
    cancelled: &AtomicBool,
) -> Result<(Radio, Option<Channel>, Option<VirtualInterface>)> {
    if let Some(index) = radios.iter().position(|candidate| {
        candidate.can_host
            && candidate.idle()
            && radios
                .iter()
                .all(|other| candidate.phy != other.phy || other.idle())
    }) {
        return Ok((radios.swap_remove(index), None, None));
    }

    // An AP sharing a radio with the regular station must stay on its current channel.
    let station = radios
        .iter()
        .find(|candidate| {
            candidate.active
                && candidate.state == 100
                && radios
                    .iter()
                    .filter(|other| candidate.phy == other.phy && !other.idle())
                    .count()
                    == 1
        })
        .context("没有可独立使用的 Linux 无线接口。")?;
    let phy = station
        .phy
        .file_name()
        .and_then(|name| name.to_str())
        .context("无法识别 Linux 无线网卡。")?;
    let phy_info = iw(&["phy", phy, "info"]).context("无法读取无线网卡的并发能力。")?;
    if !supports_station_and_ap(&phy_info) {
        bail!("无线网卡未声明 Wi‑Fi 客户端和热点并发支持。");
    }
    let channel = station_channel(bus, station)?;

    if let Some(index) = radios.iter().position(|candidate| {
        candidate.can_host && candidate.idle() && candidate.phy == station.phy
    }) {
        return Ok((radios.swap_remove(index), Some(channel), None));
    }
    if cancelled.load(Ordering::Acquire) {
        bail!("已取消直连。");
    }
    let name = format!("pmap{}", &credentials.ssid[10..]);
    iw(&["phy", phy, "interface", "add", &name, "type", "managed"])
        .context("系统未给 PhoneMic 提供创建并行无线接口的权限。")?;
    let index = link_file(&name, "ifindex").context("未发现创建的直连接口。")?;
    let new_interface = VirtualInterface { name, index };
    let deadline = Instant::now() + Duration::from_secs(4);
    while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
        if let Some(device) = wifi_devices(bus)?.into_iter().find(|device| {
            device.name == new_interface.name
                && device.phy == station.phy
                && device.can_host
                && device.idle()
        }) {
            return Ok((device, Some(channel), Some(new_interface)));
        }
        thread::sleep(Duration::from_millis(150));
    }
    bail!("NetworkManager 未管理新建的直连接口。");
}

fn station_channel(bus: &Connection, station: &Radio) -> Result<Channel> {
    let access_point: Path<'static> =
        proxy(bus, &*station.path).get(WIRELESS, "ActiveAccessPoint")?;
    let frequency: u32 = proxy(bus, &*access_point).get(ACCESS_POINT, "Frequency")?;
    match frequency {
        2412..=2472 if (frequency - 2407) % 5 == 0 => Ok(("bg", (frequency - 2407) / 5)),
        5005..=5895 if (frequency - 5000) % 5 == 0 => Ok(("a", (frequency - 5000) / 5)),
        _ => bail!("当前 Wi‑Fi 信道无法用于并行直连。"),
    }
}

fn iw(args: &[&str]) -> Result<String> {
    let output = Command::new("iw")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("系统拒绝配置独立的无线接口。");
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn supports_station_and_ap(info: &str) -> bool {
    let Some((_, combinations)) = info.split_once("valid interface combinations:") else {
        return false;
    };
    combinations
        .split('*')
        .skip(1)
        .take_while(|combination| combination.trim_start().starts_with("#{"))
        .any(|combination| {
            let mut station = false;
            let mut ap = false;
            for group in combination.split("#{").skip(1) {
                let Some((names, limit)) = group.split_once('}') else {
                    continue;
                };
                let maximum = limit
                    .trim_start()
                    .strip_prefix("<=")
                    .and_then(|limit| {
                        limit
                            .split(|c: char| !c.is_ascii_digit() && !c.is_whitespace())
                            .next()
                    })
                    .and_then(|limit| limit.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                let has_station = names.split(',').any(|name| name.trim() == "managed");
                let has_ap = names.split(',').any(|name| name.trim() == "AP");
                if maximum >= u32::from(has_station) + u32::from(has_ap) {
                    station |= has_station;
                    ap |= has_ap;
                }
            }
            let total = combination.split_once("total <=").and_then(|(_, total)| {
                total
                    .trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<u32>()
                    .ok()
            });
            station && ap && total.is_some_and(|count| count >= 2)
        })
}

fn unused_subnet() -> Result<Ipv4Addr> {
    let current = if_addrs::get_if_addrs()?;
    for address in (1..=254).map(|subnet| Ipv4Addr::new(10, 247, subnet, 1)) {
        let overlaps = current.iter().any(|interface| {
            let if_addrs::IfAddr::V4(ref local) = interface.addr else {
                return false;
            };
            let mask = u32::from(local.netmask) & 0xffffff00;
            u32::from(local.ip) & mask == u32::from(address) & mask
        });
        if !overlaps {
            return Ok(address);
        }
    }
    bail!("没有可用于直连的独立 IPv4 网段。")
}

fn value(value: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(value))
}

fn properties<const N: usize>(pairs: [(&str, Variant<Box<dyn RefArg>>); N]) -> PropMap {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn profile(
    radio: &Radio,
    credentials: &Credentials,
    address: Ipv4Addr,
    channel: Option<Channel>,
) -> HashMap<&'static str, PropMap> {
    let uuid = uuid::Uuid::new_v4().to_string();
    let mut wifi = properties([
        ("mode", value("ap".to_owned())),
        ("ssid", value(credentials.ssid.as_bytes().to_vec())),
    ]);
    if let Some((band, channel)) = channel {
        wifi.insert("band".to_owned(), value(band.to_owned()));
        wifi.insert("channel".to_owned(), value(channel));
    }
    HashMap::from([
        (
            "connection",
            properties([
                ("id", value("PhoneMic Direct".to_owned())),
                ("uuid", value(uuid)),
                ("type", value("802-11-wireless".to_owned())),
                ("interface-name", value(radio.name.clone())),
                ("autoconnect", value(false)),
            ]),
        ),
        ("802-11-wireless", wifi),
        (
            "802-11-wireless-security",
            properties([
                ("key-mgmt", value("wpa-psk".to_owned())),
                ("proto", value(vec!["rsn".to_owned()])),
                ("psk", value(credentials.password.clone())),
            ]),
        ),
        (
            "ipv4",
            properties([
                ("method", value("shared".to_owned())),
                ("never-default", value(true)),
                (
                    "address-data",
                    value(vec![properties([
                        ("address", value(address.to_string())),
                        ("prefix", value(24_u32)),
                    ])]),
                ),
            ]),
        ),
        (
            "ipv6",
            properties([("method", value("disabled".to_owned()))]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::supports_station_and_ap;

    #[test]
    fn requires_the_same_combination_to_allow_a_station_and_ap() {
        let info = "valid interface combinations:\n\
            * #{ managed } <= 1, #{ AP, P2P-GO } <= 1,\n\
              total <= 2, #channels <= 1\n";
        assert!(supports_station_and_ap(info));
        let info = "valid interface combinations:\n\
            * #{ managed, AP } <= 1, total <= 2, #channels <= 1\n\
            * #{ managed } <= 1, #{ P2P-GO } <= 1, total <= 2, #channels <= 2\n";
        assert!(!supports_station_and_ap(info));
    }
}
