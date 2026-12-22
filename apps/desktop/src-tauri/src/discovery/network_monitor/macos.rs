use std::collections::BTreeMap;
use std::ffi::CStr;
use std::io;
use std::net::Ipv4Addr;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use local_first_core::discovery::DiscoveryConfig;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
use objc2_core_foundation::{CFArray, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSNotification, NSNotificationCenter};
use objc2_system_configuration::SCDynamicStore;

use super::NetworkSample;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct AdapterFingerprint {
    index: u32,
    name: String,
    pub(super) addresses: Vec<(Ipv4Addr, Ipv4Addr)>,
    pub(super) gateways: Vec<Ipv4Addr>,
}

impl AdapterFingerprint {
    pub(super) fn multicast_interface(&self) -> Ipv4Addr {
        // 同一接口的别名共享组播成员资格。优先选非链路本地地址。
        self.addresses
            .iter()
            .find(|(ip, _)| !ip.is_link_local())
            .unwrap_or(&self.addresses[0])
            .0
    }
}

fn eligible(flags: u32, ip: Ipv4Addr) -> bool {
    let required = (libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST) as u32;
    flags & required == required
        && flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) as u32 == 0
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_multicast()
        && !ip.is_broadcast()
}

// 仅用于 getifaddrs 返回的有效地址记录；地址和掩码均可能为空。
unsafe fn ipv4(addr: *const libc::sockaddr) -> Option<Ipv4Addr> {
    if addr.is_null() || unsafe { (*addr).sa_family } != libc::AF_INET as u8 {
        return None;
    }
    // Darwin 会省略掩码末尾的零，例如 /24 的 sa_len 只有 7，不能读取完整 sockaddr_in。
    let offset = std::mem::offset_of!(libc::sockaddr_in, sin_addr);
    let length = unsafe { (*addr).sa_len } as usize;
    let count = length.checked_sub(offset)?.min(4);
    let mut octets = [0; 4];
    unsafe { ptr::copy_nonoverlapping(addr.cast::<u8>().add(offset), octets.as_mut_ptr(), count) };
    Some(Ipv4Addr::from(octets))
}

fn adapters() -> io::Result<Vec<AdapterFingerprint>> {
    let mut head = ptr::null_mut();
    // 成功后链表及其中的名称、地址均有效到 freeifaddrs 为止。
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut interfaces = BTreeMap::new();
    let mut next = head;
    while let Some(entry) = unsafe { next.as_ref() } {
        next = entry.ifa_next;
        let Some(ip) = (unsafe { ipv4(entry.ifa_addr) }) else {
            continue;
        };
        if !eligible(entry.ifa_flags, ip) || entry.ifa_name.is_null() {
            continue;
        }
        let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
        if index == 0 {
            continue;
        }
        let adapter = interfaces
            .entry(index)
            .or_insert_with(|| AdapterFingerprint {
                index,
                name: unsafe { CStr::from_ptr(entry.ifa_name) }
                    .to_string_lossy()
                    .into_owned(),
                addresses: Vec::new(),
                gateways: Vec::new(),
            });
        let mask = unsafe { ipv4(entry.ifa_netmask) }.unwrap_or(Ipv4Addr::UNSPECIFIED);
        adapter.addresses.push((ip, mask));
    }
    unsafe { libc::freeifaddrs(head) };
    Ok(interfaces.into_values().collect())
}

struct WakeObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    pending: Arc<AtomicBool>,
}

impl WakeObserver {
    fn new() -> Self {
        autoreleasepool(|_| {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            let pending = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&pending);
            let on_wake = RcBlock::new(move |_: NonNull<NSNotification>| {
                flag.store(true, Ordering::Relaxed);
            });
            // 使用工作区自己的通知中心。回调可能在任意线程执行，只置位。
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidWakeNotification),
                    None,
                    None,
                    &on_wake,
                )
            };
            Self {
                center,
                token,
                pending,
            }
        })
    }
}

impl Drop for WakeObserver {
    fn drop(&mut self) {
        // token 由此中心的 addObserver 返回。
        unsafe { self.center.removeObserver(self.token.as_ref()) };
    }
}

fn watch_interfaces() -> Option<CFRetained<SCDynamicStore>> {
    let name = CFString::from_static_str("Local First discovery");
    // 用采样线程提取上次采样以来的变更，不注册回调或传入上下文。
    let store = unsafe { SCDynamicStore::new(None, &name, None, ptr::null_mut()) }?;
    let patterns = CFArray::from_retained_objects(&[
        CFString::from_static_str("State:/Network/Interface/[^/]+/Link"),
        CFString::from_static_str("State:/Network/Interface/[^/]+/IPv4"),
    ]);
    // patterns 只含 CFString。
    unsafe { store.set_notification_keys(None, Some(patterns.as_opaque())) }.then_some(store)
}

fn read_gateways(store: &SCDynamicStore, adapters: &mut [AdapterFingerprint]) -> io::Result<()> {
    // VPN 成为主服务时，全局默认网关可能属于隧道。按服务匹配每个接口的网关。
    let patterns = CFArray::from_retained_objects(&[CFString::from_static_str(
        "State:/Network/Service/[^/]+/IPv4",
    )]);
    // 查询模式均为 CFString，返回字典的键为 CFString，值为属性列表。
    let services =
        unsafe { SCDynamicStore::multiple(Some(store), None, Some(patterns.as_opaque())) }
            .ok_or_else(|| io::Error::other("无法读取 macOS IPv4 服务"))?;
    let services = unsafe { services.cast_unchecked::<CFString, CFType>() };
    let interface = CFString::from_static_str("InterfaceName");
    let router = CFString::from_static_str("Router");
    for value in services.to_vecs().1 {
        let Some(service) = value.downcast_ref::<CFDictionary>() else {
            continue;
        };
        // IPv4 配置字典的键为 CFString，分别检查两个属性的实际类型。
        let service = unsafe { service.cast_unchecked::<CFString, CFType>() };
        let string = |key| {
            service
                .get(key)?
                .downcast::<CFString>()
                .ok()
                .map(|s| s.to_string())
        };
        if let Some(name) = string(&interface)
            && let Some(adapter) = adapters.iter_mut().find(|adapter| adapter.name == name)
            && let Some(gateway) = string(&router).and_then(|s| s.parse().ok())
        {
            adapter.gateways.push(gateway);
        }
    }
    Ok(())
}

fn relevant_change(key: &str, adapters: &[AdapterFingerprint]) -> bool {
    key.strip_prefix("State:/Network/Interface/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(name, kind)| {
            matches!(kind, "Link" | "IPv4") && adapters.iter().any(|adapter| adapter.name == name)
        })
}

pub(super) struct Sampler {
    store: Option<CFRetained<SCDynamicStore>>,
    wake: WakeObserver,
    generation: u64,
}

impl Sampler {
    pub(super) fn new() -> Self {
        Self {
            store: watch_interfaces(),
            wake: WakeObserver::new(),
            generation: 0,
        }
    }

    pub(super) fn sample(&mut self, config: DiscoveryConfig) -> io::Result<NetworkSample> {
        let mut adapters = adapters()?;
        let changed = self.network_changes(&mut adapters)?;
        if self.wake.pending.swap(false, Ordering::Relaxed) || changed {
            self.generation = self.generation.wrapping_add(1);
        }
        Ok(NetworkSample::new(config, adapters, Some(self.generation)))
    }

    fn network_changes(&mut self, adapters: &mut [AdapterFingerprint]) -> io::Result<bool> {
        // 会话失效时下次采样重新订阅。无法订阅时仍可按 getifaddrs 的结果收发。
        let Some(store) = self.store.take().or_else(watch_interfaces) else {
            return Ok(false);
        };
        read_gateways(&store, adapters)?;
        let keys = store
            .notified_keys()
            .ok_or_else(|| io::Error::other("无法读取 macOS 网络变化"))?;
        self.store = Some(store);
        // 即使两次采样 IP 相同，期间仍可能发生过链路切换。通知数组仅含 CFString。
        Ok(unsafe { keys.cast_unchecked::<CFString>() }
            .iter()
            .any(|key| relevant_change(&key.to_string(), adapters)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::record_sample;
    use super::*;

    const MULTICAST: i32 = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST;
    const LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 42);
    const MASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

    #[test]
    fn reads_compressed_darwin_netmasks_with_zero_padding() {
        let mask = [7u8, libc::AF_INET as u8, 0, 0, 255, 255, 255];
        assert_eq!(unsafe { ipv4(mask.as_ptr().cast()) }, Some(MASK));
        let address = [8u8, libc::AF_INET as u8, 0, 0, 192, 168, 1, 42];
        assert_eq!(unsafe { ipv4(address.as_ptr().cast()) }, Some(LAN));
    }

    fn wifi() -> AdapterFingerprint {
        AdapterFingerprint {
            index: 12,
            name: "en0".into(),
            addresses: vec![(LAN, MASK)],
            gateways: vec![Ipv4Addr::new(192, 168, 1, 1)],
        }
    }

    #[test]
    fn filters_tunnels_and_loopback_even_when_multicast_is_supported() {
        assert!(eligible(MULTICAST as u32, LAN));
        assert!(eligible(MULTICAST as u32, Ipv4Addr::new(169, 254, 1, 2)));
        for flags in [
            MULTICAST | libc::IFF_POINTOPOINT,
            MULTICAST | libc::IFF_LOOPBACK,
            MULTICAST & !libc::IFF_UP,
            MULTICAST & !libc::IFF_RUNNING,
            MULTICAST & !libc::IFF_MULTICAST,
        ] {
            assert!(!eligible(flags as u32, LAN));
        }
        for ip in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(239, 255, 42, 99),
        ] {
            assert!(!eligible(MULTICAST as u32, ip));
        }
    }

    #[test]
    fn selects_one_real_ipv4_per_interface_and_tracks_network_changes() {
        let config = DiscoveryConfig::default();
        let wired_ip = Ipv4Addr::new(10, 1, 2, 3);
        let wired = || AdapterFingerprint {
            name: "en8".into(),
            index: 17,
            addresses: vec![(wired_ip, MASK)],
            gateways: vec![],
        };
        let alias = (Ipv4Addr::new(169, 254, 1, 2), MASK);
        let mut first = wifi();
        first.addresses.extend([alias, (LAN, MASK)]);
        let sample = NetworkSample::new(config, vec![wired(), first], Some(0));
        assert_eq!(sample.multicast_interfaces(), [LAN, wired_ip]);
        let mut previous = Some(sample);
        let mut same = wifi();
        same.addresses.insert(0, alias);
        let sample = |wifi, generation| {
            Ok(NetworkSample::new(
                config,
                vec![wifi, wired()],
                Some(generation),
            ))
        };
        assert!(!record_sample(&mut previous, sample(same, 0)));
        assert!(!record_sample(
            &mut previous,
            Err(io::Error::other("probe"))
        ));
        assert_eq!(
            previous.as_ref().unwrap().multicast_interfaces(),
            [LAN, wired_ip]
        );
        let mut new_gateway = wifi();
        new_gateway.addresses.push(alias);
        new_gateway.gateways = vec![Ipv4Addr::new(192, 168, 1, 254)];
        assert!(record_sample(&mut previous, sample(new_gateway, 0)));
        assert!(record_sample(&mut previous, sample(wifi(), 1)));
        assert!(record_sample(&mut previous, sample(wifi(), 2)));
        assert!(!record_sample(&mut previous, sample(wifi(), 2)));
        let offline = || Ok(NetworkSample::new(config, vec![], Some(2)));
        assert!(record_sample(&mut previous, offline()));
        assert!(previous.as_ref().unwrap().config.is_none());
        assert!(!record_sample(&mut previous, offline()));
        assert!(record_sample(&mut previous, sample(wifi(), 2)));
    }

    #[test]
    fn link_changes_only_apply_to_selected_interfaces() {
        for (key, expected) in [
            ("State:/Network/Interface/en0/Link", true),
            ("State:/Network/Interface/en0/IPv4", true),
            ("State:/Network/Interface/utun4/IPv4", false),
            ("State:/Network/Interface/en0/LinkQuality", false),
            ("State:/Network/Interface/en01/Link", false),
        ] {
            assert_eq!(relevant_change(key, &[wifi()]), expected);
        }
    }

    fn post_wake() {
        autoreleasepool(|_| {
            let workspace = NSWorkspace::sharedWorkspace();
            // 仅在测试进程内向工作区通知中心投递，不改变系统睡眠状态。
            unsafe {
                workspace
                    .notificationCenter()
                    .postNotificationName_object(NSWorkspaceDidWakeNotification, Some(&workspace))
            };
        });
    }

    #[test]
    fn native_sampler_coalesces_wake_notifications_and_unregisters_on_drop() {
        let mut sampler = Sampler::new();
        let config = DiscoveryConfig::default();
        assert!(sampler.store.is_some());
        let first = sampler.sample(config).unwrap();
        assert_eq!(first.config.is_some(), !first.adapters.is_empty());
        for adapter in &first.adapters {
            assert!(!adapter.addresses.is_empty());
            assert!(!adapter.multicast_interface().is_unspecified());
            println!(
                "{}: {} IPv4, {} gateways, mask {}",
                adapter.name,
                adapter.addresses.len(),
                adapter.gateways.len(),
                adapter.addresses[0].1
            );
        }

        post_wake();
        post_wake();
        let after_wake = sampler.sample(config).unwrap();
        assert_eq!(after_wake.generation, first.generation.map(|n| n + 1));
        let pending = Arc::clone(&sampler.wake.pending);
        assert!(!pending.load(Ordering::Relaxed));
        drop(sampler);
        post_wake();
        assert!(!pending.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore = "使用临时身份和随机 UDP 端口在当前局域网组播，需允许本地网络访问"]
    fn lan_discovery_uses_each_selected_source() {
        use super::super::{DiscoveryRuntime, NetworkMonitor, NetworkSource};
        use local_first_core::discovery::DiscoveryService;
        use local_first_core::identity::DeviceIdentity;
        use std::net::{SocketAddrV4, UdpSocket};
        use std::num::NonZeroU16;
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(&dir.path().join("a")).unwrap();
        let b = DeviceIdentity::load_or_create(&dir.path().join("b")).unwrap();
        let config = DiscoveryConfig {
            port: UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port(),
            transfer_port: NonZeroU16::new(51001),
            ..DiscoveryConfig::default()
        };
        let sample = Sampler::new().sample(config).unwrap();
        let interfaces = sample.multicast_interfaces();
        assert!(!interfaces.is_empty(), "需要至少一张局域网网卡");
        let runtime = Arc::new(Mutex::new(DiscoveryRuntime {
            config: Some(config),
            interfaces: vec![],
            service: DiscoveryService::new(&a, |_| {}),
        }));
        let mut peer = DiscoveryService::new(&b, |_| {});
        peer.recover_network_on_interfaces(Some(config), &interfaces);
        let mut expected: Vec<_> = interfaces
            .iter()
            .map(|ip| SocketAddrV4::new(*ip, 51001))
            .collect();
        expected.sort_unstable();
        let discovered = || {
            let mut received_a = peer.transfer_candidates(a.device_id());
            let mut received_b = runtime
                .lock()
                .unwrap()
                .service
                .transfer_candidates(b.device_id());
            received_a.sort_unstable();
            received_b.sort_unstable();
            received_a == expected && received_b == expected
        };
        let start = Instant::now();
        let monitor =
            NetworkMonitor::start(NetworkSource::Native, config, runtime.clone()).unwrap();
        while !discovered() {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "未在所有预期的局域网地址双向收到公告"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        println!(
            "双向发现 {:?}，接口 {:?}",
            start.elapsed(),
            sample.adapters.iter().map(|a| &a.name).collect::<Vec<_>>()
        );
        let before = runtime.lock().unwrap().service.snapshot();
        assert_eq!(before.peers.len(), 1);
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(runtime.lock().unwrap().service.snapshot(), before);
        let wake = Instant::now();
        post_wake();
        while runtime.lock().unwrap().service.snapshot().sequence == before.sequence
            || !discovered()
        {
            assert!(
                wake.elapsed() < Duration::from_secs(6),
                "唤醒通知后未完成重建和重新发现"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("模拟唤醒后恢复耗时 {:?}", wake.elapsed());
        monitor.stop();
        runtime.lock().unwrap().service.stop();
        peer.stop();
    }
}
