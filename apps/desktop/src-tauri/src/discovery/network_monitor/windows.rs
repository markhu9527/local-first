use std::io;
use std::mem::{size_of, size_of_val};
use std::net::Ipv4Addr;
use std::ptr;

use local_first_core::discovery::DiscoveryConfig;
use windows_sys::Win32::Foundation::{
    ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, NO_ERROR, STATUS_SUCCESS,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_GATEWAY_ADDRESS_LH,
    IP_ADAPTER_NO_MULTICAST, IP_ADAPTER_UNICAST_ADDRESS_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IpDadStateDeprecated, IpDadStatePreferred, SOCKADDR, SOCKADDR_IN, SOCKET_ADDRESS,
};
use windows_sys::Win32::System::Power::{CallNtPowerInformation, LastWakeTime};

use super::NetworkSample;

const INITIAL_BUFFER_WORDS: usize = 15 * 1024 / size_of::<u64>();
const ADAPTER_FLAGS: u32 = GAA_FLAG_INCLUDE_GATEWAYS
    | GAA_FLAG_SKIP_ANYCAST
    | GAA_FLAG_SKIP_DNS_SERVER
    | GAA_FLAG_SKIP_FRIENDLY_NAME
    | GAA_FLAG_SKIP_MULTICAST;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct AdapterFingerprint {
    index: u32,
    network_guid: [u8; 16],
    metric: u32,
    pub(super) addresses: Vec<(Ipv4Addr, u8)>,
    pub(super) gateways: Vec<Ipv4Addr>,
}

impl AdapterFingerprint {
    pub(super) fn multicast_interface(&self) -> Ipv4Addr {
        // Winsock 将 0.0.0.0/8 内的地址解释为接口索引。
        Ipv4Addr::from(self.index)
    }
}

pub(super) struct Sampler {
    buffer: Vec<u64>,
}

impl Sampler {
    pub(super) fn new() -> Self {
        Self {
            buffer: vec![0; INITIAL_BUFFER_WORDS],
        }
    }

    pub(super) fn sample(&mut self, config: DiscoveryConfig) -> io::Result<NetworkSample> {
        let adapters = windows_adapters(&mut self.buffer)?;
        Ok(NetworkSample::new(config, adapters, last_wake_time()))
    }
}

fn last_wake_time() -> Option<u64> {
    let mut wake = 0u64;
    // LastWakeTime 接受一个可写的 ULONGLONG，并要求输入指针为 NULL。
    let status = unsafe {
        CallNtPowerInformation(
            LastWakeTime,
            ptr::null(),
            0,
            ptr::from_mut(&mut wake).cast(),
            size_of::<u64>() as u32,
        )
    };
    (status == STATUS_SUCCESS).then_some(wake)
}

fn windows_adapters(buffer: &mut Vec<u64>) -> io::Result<Vec<AdapterFingerprint>> {
    let mut retries = 2;
    loop {
        let mut size = u32::try_from(size_of_val(buffer.as_slice()))
            .map_err(|_| io::Error::other("Windows 网卡枚举缓冲区过大"))?;
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // u64 缓冲区与 Windows 接口记录的 ULONGLONG 对齐字段一致。
        let result = unsafe {
            GetAdaptersAddresses(AF_INET.into(), ADAPTER_FLAGS, ptr::null(), first, &mut size)
        };
        match result {
            NO_ERROR => return AdapterAddresses(buffer).fingerprints(first),
            ERROR_NO_DATA => return Ok(vec![]),
            ERROR_BUFFER_OVERFLOW if retries > 0 => {
                buffer.resize((size as usize).div_ceil(size_of::<u64>()), 0);
                retries -= 1;
            }
            error => return Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
}

struct AdapterAddresses<'a>(&'a [u64]);

impl AdapterAddresses<'_> {
    fn fingerprints(
        &self,
        mut next: *const IP_ADAPTER_ADDRESSES_LH,
    ) -> io::Result<Vec<AdapterFingerprint>> {
        let mut adapters = Vec::new();
        while !next.is_null() {
            // 成功返回的 Windows 链表以 Length 开头，后续指针均指向当前缓冲区。
            let adapter = unsafe { self.record(next)? };
            next = adapter.Next;
            if adapter.OperStatus != IfOperStatusUp
                || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK
                || unsafe { adapter.Anonymous2.Flags } & IP_ADAPTER_NO_MULTICAST != 0
            {
                continue;
            }
            let addresses = self.unicast_addresses(adapter.FirstUnicastAddress)?;
            if addresses.is_empty() {
                continue;
            }
            let guid = adapter.NetworkGuid;
            let mut network_guid = [0; 16];
            network_guid[..4].copy_from_slice(&guid.data1.to_le_bytes());
            network_guid[4..6].copy_from_slice(&guid.data2.to_le_bytes());
            network_guid[6..8].copy_from_slice(&guid.data3.to_le_bytes());
            network_guid[8..].copy_from_slice(&guid.data4);
            adapters.push(AdapterFingerprint {
                index: unsafe { adapter.Anonymous1.Anonymous.IfIndex },
                network_guid,
                metric: adapter.Ipv4Metric,
                addresses,
                gateways: self.gateways(adapter.FirstGatewayAddress)?,
            });
        }
        Ok(adapters)
    }

    fn unicast_addresses(
        &self,
        mut next: *const IP_ADAPTER_UNICAST_ADDRESS_LH,
    ) -> io::Result<Vec<(Ipv4Addr, u8)>> {
        let mut addresses = Vec::new();
        while !next.is_null() {
            // Windows 返回的单播地址记录从 Length 开始。
            let entry = unsafe { self.record(next)? };
            next = entry.Next;
            if (entry.DadState == IpDadStatePreferred || entry.DadState == IpDadStateDeprecated)
                && entry.OnLinkPrefixLength <= 32
                && let Some(ip) = self.ipv4(entry.Address)?
                && !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_broadcast()
            {
                addresses.push((ip, entry.OnLinkPrefixLength));
            }
        }
        Ok(addresses)
    }

    fn gateways(
        &self,
        mut next: *const IP_ADAPTER_GATEWAY_ADDRESS_LH,
    ) -> io::Result<Vec<Ipv4Addr>> {
        let mut addresses = Vec::new();
        while !next.is_null() {
            // Windows 返回的网关地址记录从 Length 开始。
            let entry = unsafe { self.record(next)? };
            next = entry.Next;
            addresses.extend(self.ipv4(entry.Address)?);
        }
        Ok(addresses)
    }

    fn ipv4(&self, address: SOCKET_ADDRESS) -> io::Result<Option<Ipv4Addr>> {
        if address.lpSockaddr.is_null() || address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32
        {
            return Ok(None);
        }
        // Windows 返回的 SOCKADDR 至少包含地址族。确认 IPv4 后读取该地址的网络字节。
        let socket = unsafe { self.read::<SOCKADDR>(address.lpSockaddr)? };
        if socket.sa_family != AF_INET {
            return Ok(None);
        }
        let socket = unsafe { self.read::<SOCKADDR_IN>(address.lpSockaddr.cast())? };
        Ok(Some(Ipv4Addr::from(unsafe {
            socket.sin_addr.S_un.S_addr.to_ne_bytes()
        })))
    }

    // T 必须是 Windows 已初始化的 C 布局记录，且首字段为 ULONG Length。
    unsafe fn record<T>(&self, pointer: *const T) -> io::Result<&T> {
        let length = *unsafe { self.read(pointer.cast::<u32>())? } as usize;
        if length < size_of::<T>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows 网卡记录长度不足",
            ));
        }
        unsafe { self.read(pointer) }
    }

    // 调用者须确认 T 与对应的 Windows 记录类型一致。
    unsafe fn read<T>(&self, pointer: *const T) -> io::Result<&T> {
        let end = pointer
            .addr()
            .checked_sub(self.0.as_ptr().addr())
            .and_then(|offset| offset.checked_add(size_of::<T>()));
        if !pointer.is_aligned() || end.is_none_or(|end| end > size_of_val(self.0)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows 网卡记录地址无效",
            ));
        }
        Ok(unsafe { &*pointer })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parse_loopback_sample, record_sample};
    use super::{AdapterFingerprint, NetworkSample, Sampler};
    use std::{io, net::Ipv4Addr, time::Instant};

    use local_first_core::discovery::DiscoveryConfig;

    fn adapter(index: u32, address: Ipv4Addr, metric: u32) -> AdapterFingerprint {
        AdapterFingerprint {
            index,
            network_guid: [1; 16],
            metric,
            addresses: vec![(address, 24)],
            gateways: vec![],
        }
    }

    fn samples(
        adapters: Vec<AdapterFingerprint>,
        generation: Option<u64>,
    ) -> io::Result<NetworkSample> {
        Ok(NetworkSample::new(
            DiscoveryConfig::default(),
            adapters,
            generation,
        ))
    }

    #[test]
    fn windows_discovery_uses_each_eligible_interface() {
        let ethernet = adapter(18, Ipv4Addr::new(192, 168, 31, 63), 25);
        let tunnel = adapter(24, Ipv4Addr::new(198, 18, 0, 1), 5);
        let wifi = adapter(32, Ipv4Addr::new(192, 168, 31, 249), 35);
        let sample = samples(vec![tunnel.clone(), wifi, ethernet, tunnel], None).unwrap();
        assert_eq!(
            sample.multicast_interfaces(),
            [18, 24, 32].map(Ipv4Addr::from)
        );
        let loopback = parse_loopback_sample("online 45173 7\n").unwrap();
        assert_eq!(loopback.multicast_interfaces(), [Ipv4Addr::LOCALHOST]);
        let offline = parse_loopback_sample("offline 8\n").unwrap();
        assert!(offline.multicast_interfaces().is_empty());
    }

    #[test]
    fn network_samples_rebuild_only_on_change() {
        let first = adapter(3, Ipv4Addr::new(192, 168, 1, 2), 25);
        let second = adapter(7, Ipv4Addr::new(10, 0, 0, 2), 35);
        let mut duplicate_address = second.clone();
        duplicate_address.addresses.push(second.addresses[0]);
        let same_ip_new_network = AdapterFingerprint {
            network_guid: [2; 16],
            ..first.clone()
        };
        let mut previous = None;
        let cases = [
            (vec![second.clone(), first.clone()], true, true),
            (
                vec![first.clone(), duplicate_address, first.clone()],
                false,
                true,
            ),
            (vec![same_ip_new_network, second.clone()], true, true),
            (vec![], true, false),
            (vec![], false, false),
            (vec![second], true, true),
        ];
        for (adapters, changed, online) in cases {
            assert_eq!(
                record_sample(&mut previous, samples(adapters, Some(41))),
                changed
            );
            assert_eq!(
                previous.as_ref().unwrap().config,
                online.then(DiscoveryConfig::default)
            );
        }
    }

    #[test]
    fn network_samples_keep_last_known_wake() {
        let first = adapter(3, Ipv4Addr::new(192, 168, 1, 2), 25);
        let second = adapter(7, Ipv4Addr::new(10, 0, 0, 2), 35);
        let mut previous = None;
        let cases = [
            (samples(vec![first.clone()], Some(41)), true, 41),
            (Err(io::Error::other("probe")), false, 41),
            (samples(vec![first.clone()], None), false, 41),
            (samples(vec![first.clone()], Some(41)), false, 41),
            (samples(vec![first.clone()], Some(42)), true, 42),
            (samples(vec![first.clone()], Some(42)), false, 42),
            (samples(vec![second], None), true, 42),
            (samples(vec![first.clone()], Some(43)), true, 43),
            (samples(vec![first.clone()], Some(43)), false, 43),
        ];
        for (sample, changed, wake) in cases {
            assert_eq!(record_sample(&mut previous, sample), changed);
            let saved = previous.as_ref().unwrap();
            assert_eq!(saved.generation, Some(wake));
            assert_eq!(saved.config, Some(DiscoveryConfig::default()));
        }
        assert_eq!(previous.unwrap().adapters, vec![first.clone()]);

        let mut no_wake_baseline = None;
        assert!(record_sample(
            &mut no_wake_baseline,
            samples(vec![first.clone()], None)
        ));
        assert!(!record_sample(
            &mut no_wake_baseline,
            samples(vec![first], Some(41))
        ));
        assert_eq!(no_wake_baseline.unwrap().generation, Some(41));
    }

    #[test]
    fn windows_sampler_reads_native_state() {
        let config = DiscoveryConfig::default();
        let mut source = Sampler::new();
        let started = Instant::now();
        let sample = source
            .sample(config)
            .expect("读取 Windows 原生网络及唤醒状态");
        assert!(sample.generation.is_some());
        assert!(sample.adapters.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            sample
                .adapters
                .iter()
                .all(|adapter| !adapter.addresses.is_empty())
        );
        assert_eq!(
            sample.config,
            (!sample.adapters.is_empty()).then_some(config)
        );
        println!(
            "Windows sample: adapters={}, generation={:?}, config={:?}, elapsed={:?}",
            sample.adapters.len(),
            sample.generation,
            sample.config,
            started.elapsed()
        );
    }
}
