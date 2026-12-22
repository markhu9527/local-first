use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::DeviceInfo;
use super::protocol::Announcement;

const PEER_TIMEOUT: Duration = Duration::from_secs(12);

struct SeenAddress {
    ip: Ipv4Addr,
    last_seen: Instant,
    transfer_port: Option<NonZeroU16>,
}

impl SeenAddress {
    fn is_live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_seen) < PEER_TIMEOUT
    }
}

struct PeerEntry {
    device: DeviceInfo,
    instance_id: Uuid,
    addresses: Vec<SeenAddress>,
}

impl PeerEntry {
    fn record(&mut self, address: SeenAddress) {
        if let Some(index) = self.addresses.iter().position(|old| old.ip == address.ip) {
            if self.addresses[index].last_seen > address.last_seen {
                return;
            }
            self.addresses.remove(index);
        }
        // 最新来源在前，接收时刻相同时后处理的公告优先。
        let index = self
            .addresses
            .partition_point(|old| old.last_seen > address.last_seen);
        self.addresses.insert(index, address);
    }
}

#[derive(Default)]
pub(super) struct PeerTable {
    entries: Vec<PeerEntry>,
}

impl PeerTable {
    pub(super) fn receive_announcement(
        &mut self,
        local_id: &str,
        announcement: Announcement,
        source: Ipv4Addr,
        now: Instant,
    ) -> bool {
        let id = &announcement.device.device_id;
        if id == local_id {
            return false;
        }
        let address = SeenAddress {
            ip: source,
            last_seen: now,
            transfer_port: announcement.transfer_port,
        };
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.device.device_id == *id)
        {
            let changed = entry.device != announcement.device;
            entry.device = announcement.device;
            if entry.instance_id != announcement.instance_id {
                entry.instance_id = announcement.instance_id;
                entry.addresses.clear();
            }
            entry.record(address);
            return changed;
        }
        self.entries.push(PeerEntry {
            device: announcement.device,
            instance_id: announcement.instance_id,
            addresses: vec![address],
        });
        true
    }

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries.retain_mut(|entry| {
            entry.addresses.retain(|address| address.is_live(now));
            !entry.addresses.is_empty()
        });
        self.entries.len() != before
    }

    pub(super) fn transfer_candidates(&self, device_id: &str, now: Instant) -> Vec<SocketAddrV4> {
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.device.device_id == device_id)
        else {
            return Vec::new();
        };
        entry
            .addresses
            .iter()
            .filter(|address| address.is_live(now))
            .filter_map(|address| Some(SocketAddrV4::new(address.ip, address.transfer_port?.get())))
            .collect()
    }

    pub(super) fn remove(&mut self, device_id: &str, instance_id: Uuid) -> bool {
        let Some(index) = self.entries.iter().position(|entry| {
            entry.device.device_id == device_id && entry.instance_id == instance_id
        }) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    pub(super) fn clear(&mut self) -> bool {
        let changed = !self.entries.is_empty();
        self.entries.clear();
        changed
    }

    #[cfg(test)]
    pub(super) fn last_seen(&self, device_id: &str) -> Option<Instant> {
        self.entries
            .iter()
            .find(|entry| entry.device.device_id == device_id)
            .and_then(|entry| entry.addresses.first())
            .map(|address| address.last_seen)
    }

    pub(super) fn devices(&self) -> Vec<DeviceInfo> {
        self.entries
            .iter()
            .map(|entry| entry.device.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::PeerTable;
    use crate::discovery::protocol::{
        Announcement, decode_packet, encode_announce, encode_goodbye,
    };
    use crate::discovery::tests::{peer, service_with_events};
    use crate::discovery::{DiscoveryService, DiscoverySnapshot, DiscoveryStatus, Shared};
    use serde_json::{Value, json};
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::num::NonZeroU16;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    const A: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 45679);
    const B: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 45680);

    fn clock() -> impl Fn(u64) -> Instant {
        let start = Instant::now();
        move |ms| start + Duration::from_millis(ms)
    }

    fn candidates_at(shared: &Shared, id: &str, now: Instant) -> Vec<SocketAddrV4> {
        shared
            .state
            .lock()
            .unwrap()
            .peers
            .transfer_candidates(id, now)
    }

    fn packet_for(peer: &Announcement, address: SocketAddrV4) -> Vec<u8> {
        encode_announce(&Announcement {
            transfer_port: NonZeroU16::new(address.port()),
            ..peer.clone()
        })
        .unwrap()
    }

    fn running_service() -> (DiscoveryService, Receiver<DiscoverySnapshot>) {
        let (service, events) = service_with_events();
        service.shared.set_status(DiscoveryStatus::Running);
        assert_eq!(events.try_recv().unwrap(), service.snapshot());
        (service, events)
    }

    #[test]
    fn candidates_expire_independently() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let p = peer(1);
        let id = &p.device.device_id;
        let at = clock();
        let c = |ms| candidates_at(shared, id, at(ms));
        let packet_a = packet_for(&p, A);
        let packet_b = packet_for(&p, B);

        shared.receive_datagram(&packet_a, *A.ip(), at(0));
        let online = events.try_recv().unwrap();
        assert_eq!(online.peers, std::slice::from_ref(&p.device));
        assert_eq!(c(0), [A]);
        assert!(service.transfer_candidates(&id[..4]).is_empty());
        shared.receive_datagram(&packet_b, *B.ip(), at(3000));
        assert_eq!(c(3000), [B, A]);
        shared.receive_datagram(&packet_a, *A.ip(), at(6000));
        assert_eq!(c(6000), [A, B]);
        assert_eq!(
            serde_json::to_value(service.snapshot()).unwrap(),
            json!({
                "sequence": online.sequence, "localName": online.local_name,
                "localPlatform": online.local_platform, "status": {"kind":"running"},
                "peers": [{"deviceId":id, "displayName":p.device.display_name,
                    "platform":p.device.platform}]
            })
        );

        let mut invalid: Value = serde_json::from_slice(&packet_b).unwrap();
        invalid["transferPort"] = json!(0);
        shared.receive_datagram(&serde_json::to_vec(&invalid).unwrap(), *B.ip(), at(14_000));
        assert_eq!(c(14_999), [A, B]);
        assert_eq!(c(15_000), [A]);

        let mut next = at(1000);
        shared.check_expiry(at(15_000), &mut next);
        assert_eq!(
            shared.state.lock().unwrap().peers.entries[0]
                .addresses
                .len(),
            1
        );
        assert_eq!(service.snapshot(), online);
        assert_eq!(events.try_iter().count(), 0);
        assert_eq!(c(17_999), [A]);
        shared.check_expiry(at(18_000), &mut next);
        let gone = service.snapshot();
        assert!(c(18_000).is_empty());
        assert!(gone.peers.is_empty());
        assert_eq!(gone.sequence, online.sequence + 1);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), [gone]);
    }

    #[test]
    fn ports_follow_each_source() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let p = peer(1);
        let id = &p.device.device_id;
        let at = clock();
        let c = |ms| candidates_at(shared, id, at(ms));
        let no_port = encode_announce(&p).unwrap();

        shared.receive_datagram(&no_port, *A.ip(), at(0));
        let online = events.try_recv().unwrap();
        assert_eq!(online.peers, std::slice::from_ref(&p.device));
        assert!(c(0).is_empty());
        let changed = SocketAddrV4::new(*A.ip(), 45681);
        for source in [A, B, changed] {
            shared.receive_datagram(&packet_for(&p, source), *source.ip(), at(0));
        }
        assert_eq!(c(0), [changed, B]);
        shared.receive_datagram(&no_port, *A.ip(), at(1000));
        assert_eq!(c(1000), [B]);
        let mut next = at(1000);
        shared.check_expiry(at(12_000), &mut next);
        assert!(c(12_000).is_empty());
        assert_eq!(service.snapshot(), online);
        assert_eq!(events.try_iter().count(), 0);
    }

    #[test]
    fn restart_discards_old_sources() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let p = peer(1);
        let id = &p.device.device_id;
        let at = clock();
        let c = |ms| candidates_at(shared, id, at(ms));
        for source in [A, B] {
            shared.receive_datagram(&packet_for(&p, source), *source.ip(), at(0));
        }
        let online = events.try_recv().unwrap();
        assert_eq!(c(0), [B, A]);

        let restarted = Announcement {
            instance_id: Uuid::new_v4(),
            ..p.clone()
        };
        shared.receive_datagram(&packet_for(&restarted, B), *B.ip(), at(1000));
        shared.receive_datagram(
            &encode_goodbye(id, p.instance_id).unwrap(),
            *B.ip(),
            at(1000),
        );
        assert_eq!(c(1000), [B]);
        assert_eq!(service.snapshot(), online);
        shared.receive_datagram(&packet_for(&restarted, A), *A.ip(), at(2000));
        assert_eq!(c(2000), [A, B]);
        assert_eq!(events.try_iter().count(), 0);

        let goodbye = encode_goodbye(id, restarted.instance_id).unwrap();
        shared.receive_datagram(&goodbye, *B.ip(), at(3000));
        shared.receive_datagram(&goodbye, *B.ip(), at(3000));
        assert!(c(3000).is_empty());
        assert!(service.snapshot().peers.is_empty());
        assert_eq!(events.try_iter().count(), 1);
    }

    #[test]
    fn announce_refreshes_only_last_seen() {
        let p = peer(1);
        let local = peer(0).device.device_id;
        let mut table = PeerTable::default();
        let first = Instant::now();
        let next = first + Duration::from_secs(3);

        assert!(table.receive_announcement(&local, p.clone(), *A.ip(), first));
        assert_eq!(table.last_seen(&p.device.device_id), Some(first));
        assert!(!table.receive_announcement(&local, p.clone(), *A.ip(), next));
        assert!(!table.receive_announcement(&local, p.clone(), *A.ip(), first));
        assert_eq!(table.last_seen(&p.device.device_id), Some(next));
        assert_eq!(table.devices(), vec![p.device]);
    }

    #[test]
    fn status_change_publishes_full_snapshot_once() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let device = peer(1);
        shared.receive_datagram(&encode_announce(&device).unwrap(), *A.ip(), Instant::now());
        let online = service.snapshot();
        assert_eq!(online.peers, vec![device.device]);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![online.clone()]);

        let failed = DiscoverySnapshot {
            sequence: online.sequence + 1,
            status: DiscoveryStatus::Failed {
                reason: crate::discovery::DiscoveryFailure::Receive,
                message: "T04 状态测试".into(),
            },
            ..online.clone()
        };
        shared.set_status(failed.status.clone());
        assert_eq!(service.snapshot(), failed);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![failed.clone()]);

        shared.set_status(failed.status.clone());
        assert_eq!(service.snapshot(), failed);
        assert!(events.try_iter().next().is_none());

        shared.set_status(DiscoveryStatus::Running);
        let recovered = DiscoverySnapshot {
            sequence: online.sequence + 2,
            ..online
        };
        assert_eq!(service.snapshot(), recovered);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![recovered]);
    }

    #[test]
    fn invalid_datagrams_preserve_peer_and_last_seen() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let p = peer(1);
        let id = &p.device.device_id;
        let packet = encode_announce(&p).unwrap();
        let goodbye = encode_goodbye(id, p.instance_id).unwrap();
        let mut invalid = Vec::new();
        for bytes in [&packet, &goodbye] {
            let valid: Value = serde_json::from_slice(bytes).unwrap();
            invalid.push(bytes[..bytes.len() - 1].to_vec());
            let mut oversized = bytes.clone();
            oversized.resize(513, b' ');
            invalid.push(oversized);
            for field in valid.as_object().unwrap().keys() {
                let mut missing = valid.clone();
                missing.as_object_mut().unwrap().remove(field);
                invalid.push(serde_json::to_vec(&missing).unwrap());
            }
            for (key, value) in [
                ("version", json!(1)),
                ("version", json!(3)),
                ("type", json!("other")),
                ("instanceId", json!("not a uuid")),
                ("deviceId", json!(&id[..51])),
                ("deviceId", json!(id.to_ascii_lowercase())),
                ("deviceId", json!(format!("{}B", &id[..51]))),
                ("deviceId", json!(format!("1{}", &id[1..]))),
            ] {
                let mut changed = valid.clone();
                changed[key] = value;
                invalid.push(serde_json::to_vec(&changed).unwrap());
            }
            let mut v1 = valid;
            v1["version"] = 1.into();
            v1.as_object_mut().unwrap().remove("deviceId");
            if v1["type"] == "announce" {
                v1["platform"] = "Windows".into();
            }
            invalid.push(serde_json::to_vec(&v1).unwrap());
        }
        for (key, value) in [
            ("platform", json!(7)),
            ("platform", json!(null)),
            ("platform", json!({})),
            ("platform", json!([])),
            ("transferPort", json!(null)),
            ("transferPort", json!(0)),
            ("transferPort", json!(-1)),
            ("transferPort", json!(65536)),
            ("transferPort", json!("1")),
            ("transferPort", json!(1.5)),
        ] {
            let mut changed: Value = serde_json::from_slice(&packet).unwrap();
            changed[key] = value;
            invalid.push(serde_json::to_vec(&changed).unwrap());
        }

        let t0 = Instant::now();
        let last_seen = || shared.state.lock().unwrap().peers.last_seen(id);
        let reject_all = |now, expected_seen| {
            let before = service.snapshot();
            for bytes in &invalid {
                assert_eq!(
                    decode_packet(bytes),
                    None,
                    "{}",
                    String::from_utf8_lossy(bytes)
                );
                shared.receive_datagram(bytes, *A.ip(), now);
                assert_eq!(service.snapshot(), before);
                assert_eq!(events.try_iter().count(), 0);
                assert_eq!(last_seen(), expected_seen);
            }
        };
        reject_all(t0, None);
        shared.receive_datagram(&packet, *A.ip(), t0);
        let online = service.snapshot();
        assert_eq!(online.peers, vec![p.device.clone()]);
        assert_eq!(events.try_recv().unwrap(), online);
        reject_all(t0 + Duration::from_secs(11), Some(t0));

        let expiry = t0 + Duration::from_secs(12);
        let mut next_check = expiry;
        shared.check_expiry(expiry, &mut next_check);
        assert!(service.snapshot().peers.is_empty());
        assert_eq!(events.try_recv().unwrap(), service.snapshot());
    }

    #[test]
    fn expiry_checks_each_second_at_twelve_seconds() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let t0 = Instant::now();
        let mut next_check = t0 + Duration::from_secs(1);
        let (p, q, r) = (peer(1), peer(2), peer(3));
        for (device, received) in [(&p, t0), (&q, t0 + Duration::from_millis(1)), (&r, t0)] {
            shared.receive_datagram(&encode_announce(device).unwrap(), *A.ip(), received);
        }
        let online = service.snapshot();
        assert_eq!(events.try_iter().count(), 3);

        for second in 1..=11 {
            shared.check_expiry(t0 + Duration::from_secs(second), &mut next_check);
            assert_eq!(next_check, t0 + Duration::from_secs(second + 1));
            assert_eq!(service.snapshot(), online);
            assert_eq!(events.try_iter().count(), 0);
        }

        let (p, q, r) = (p.device, q.device, r.device);
        for (millis, expected, delta, changed) in [
            (11_999, vec![p, q.clone(), r], 0, false),
            (12_000, vec![q.clone()], 1, true),
            (12_001, vec![q], 1, false),
            (13_000, vec![], 2, true),
        ] {
            shared.check_expiry(t0 + Duration::from_millis(millis), &mut next_check);
            let snapshot = service.snapshot();
            assert_eq!(snapshot.peers, expected, "at {millis} ms");
            assert_eq!(snapshot.status, DiscoveryStatus::Running);
            assert_eq!(snapshot.sequence, online.sequence + delta);
            let emitted: Vec<_> = events.try_iter().collect();
            if changed {
                assert_eq!(emitted, vec![snapshot]);
            } else {
                assert!(emitted.is_empty());
            }
        }
    }

    #[test]
    fn expiry_refreshes_after_short_packet_loss_and_readmits_peer() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let t0 = Instant::now();
        let mut next_check = t0 + Duration::from_secs(1);
        let p = peer(1);
        let packet = encode_announce(&p).unwrap();
        let mut invalid: Value = serde_json::from_slice(&packet).unwrap();
        invalid["version"] = 1.into();
        let invalid = serde_json::to_vec(&invalid).unwrap();

        shared.receive_datagram(&packet, *A.ip(), t0);
        let online = service.snapshot();
        assert_eq!(events.try_recv().unwrap(), online);

        for second in 1..=20 {
            let now = t0 + Duration::from_secs(second);
            if second == 9 {
                shared.receive_datagram(&packet, *A.ip(), now);
            }
            if second == 20 {
                shared.receive_datagram(&invalid, *A.ip(), now);
            }
            shared.check_expiry(now, &mut next_check);
            assert_eq!(service.snapshot(), online, "at {second} seconds");
            assert_eq!(events.try_iter().count(), 0);
        }

        shared.check_expiry(t0 + Duration::from_secs(21), &mut next_check);
        let expired = service.snapshot();
        assert!(expired.peers.is_empty());
        assert_eq!(expired.sequence, online.sequence + 1);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![expired]);

        shared.receive_datagram(&packet, *A.ip(), t0 + Duration::from_millis(21_001));
        let returned = service.snapshot();
        assert_eq!(returned.peers, vec![p.device]);
        assert_eq!(returned.sequence, online.sequence + 2);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![returned]);
    }

    #[test]
    fn restart_replaces_current_instance() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let t0 = Instant::now();
        let mut local = peer(0);
        local.device.device_id = shared.local.device_id.clone();
        shared.receive_datagram(&packet_for(&local, A), *A.ip(), t0);
        assert!(service.snapshot().peers.is_empty());
        assert!(
            service
                .transfer_candidates(&shared.local.device_id)
                .is_empty()
        );
        assert_eq!(events.try_iter().count(), 0);

        let (p, q) = (peer(1), peer(2));
        for a in [&p, &q] {
            shared.receive_datagram(&encode_announce(a).unwrap(), *A.ip(), t0);
            assert_eq!(events.try_recv().unwrap(), service.snapshot());
        }
        let before = service.snapshot();
        assert_eq!(before.peers, vec![p.device.clone(), q.device.clone()]);

        let mut new_p = p.clone();
        new_p.instance_id = Uuid::new_v4();
        let restarted = encode_announce(&new_p).unwrap();
        let old_goodbye = encode_goodbye(&p.device.device_id, p.instance_id).unwrap();
        let wrong_device = encode_goodbye(&q.device.device_id, new_p.instance_id).unwrap();
        new_p.transfer_port = NonZeroU16::new(45679);
        let port_change = encode_announce(&new_p).unwrap();
        let now = t0 + Duration::from_secs(3);
        for packet in [
            &restarted,
            &old_goodbye,
            &old_goodbye,
            &wrong_device,
            &port_change,
        ] {
            shared.receive_datagram(packet, *A.ip(), now);
            assert_eq!(service.snapshot(), before);
            assert_eq!(events.try_iter().count(), 0);
        }
        {
            let state = shared.state.lock().unwrap();
            assert_eq!(state.peers.entries[0].instance_id, new_p.instance_id);
            assert_eq!(
                state.peers.transfer_candidates(&p.device.device_id, now),
                [A]
            );
            assert_eq!(state.peers.last_seen(&p.device.device_id), Some(now));
        }

        new_p.device.display_name = "Renamed".into();
        shared.receive_datagram(&encode_announce(&new_p).unwrap(), *A.ip(), now);
        let renamed = service.snapshot();
        assert_eq!(renamed.peers, vec![new_p.device.clone(), q.device.clone()]);
        assert_eq!(renamed.sequence, before.sequence + 1);
        assert_eq!(events.try_recv().unwrap(), renamed);

        let goodbye = encode_goodbye(&p.device.device_id, new_p.instance_id).unwrap();
        shared.receive_datagram(&goodbye, *A.ip(), now);
        shared.receive_datagram(&goodbye, *A.ip(), now);
        let removed = service.snapshot();
        assert_eq!(removed.peers, vec![q.device.clone()]);
        assert_eq!(removed.sequence, before.sequence + 2);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![removed]);

        shared.receive_datagram(&encode_announce(&new_p).unwrap(), *A.ip(), now);
        let returned = service.snapshot();
        assert_eq!(returned.peers, vec![q.device, new_p.device]);
        assert_eq!(returned.sequence, before.sequence + 3);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![returned]);
    }
}
