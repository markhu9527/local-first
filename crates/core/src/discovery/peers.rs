use std::time::{Duration, Instant};

use uuid::Uuid;

use super::DeviceInfo;
use super::protocol::Announcement;

const PEER_TIMEOUT: Duration = Duration::from_secs(12);

struct PeerEntry {
    announcement: Announcement,
    last_seen: Instant,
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
        now: Instant,
    ) -> bool {
        let id = &announcement.device.device_id;
        if id == local_id {
            return false;
        }
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.announcement.device.device_id == *id)
        {
            let changed = entry.announcement.device != announcement.device;
            entry.announcement = announcement;
            entry.last_seen = entry.last_seen.max(now);
            return changed;
        }
        self.entries.push(PeerEntry {
            announcement,
            last_seen: now,
        });
        true
    }

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.last_seen) < PEER_TIMEOUT);
        self.entries.len() != before
    }

    pub(super) fn remove(&mut self, device_id: &str, instance_id: Uuid) -> bool {
        let Some(index) = self.entries.iter().position(|entry| {
            entry.announcement.device.device_id == device_id
                && entry.announcement.instance_id == instance_id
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
            .find(|entry| entry.announcement.device.device_id == device_id)
            .map(|entry| entry.last_seen)
    }

    pub(super) fn devices(&self) -> Vec<DeviceInfo> {
        self.entries
            .iter()
            .map(|entry| entry.announcement.device.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::PeerTable;
    use crate::discovery::protocol::{decode_packet, encode_announce, encode_goodbye};
    use crate::discovery::tests::{peer, service_with_events};
    use crate::discovery::{DiscoveryService, DiscoverySnapshot, DiscoveryStatus};
    use serde_json::{Value, json};
    use std::num::NonZeroU16;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    fn running_service() -> (DiscoveryService, Receiver<DiscoverySnapshot>) {
        let (service, events) = service_with_events();
        service.shared.set_status(DiscoveryStatus::Running);
        assert_eq!(events.try_recv().unwrap(), service.snapshot());
        (service, events)
    }

    #[test]
    fn announce_refreshes_only_last_seen() {
        let p = peer(1);
        let local = peer(0).device.device_id;
        let mut table = PeerTable::default();
        let first = Instant::now();
        let next = first + Duration::from_secs(3);

        assert!(table.receive_announcement(&local, p.clone(), first));
        assert_eq!(table.last_seen(&p.device.device_id), Some(first));
        assert!(!table.receive_announcement(&local, p.clone(), next));
        assert!(!table.receive_announcement(&local, p.clone(), first));
        assert_eq!(table.last_seen(&p.device.device_id), Some(next));
        assert_eq!(table.devices(), vec![p.device]);
    }

    #[test]
    fn status_change_publishes_full_snapshot_once() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let device = peer(1);
        shared.receive_datagram(&encode_announce(&device).unwrap(), Instant::now());
        let online = service.snapshot();
        assert_eq!(online.peers, vec![device.device]);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![online.clone()]);

        let failed = DiscoverySnapshot {
            sequence: online.sequence + 1,
            status: DiscoveryStatus::Failed {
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
                shared.receive_datagram(bytes, now);
                assert_eq!(service.snapshot(), before);
                assert_eq!(events.try_iter().count(), 0);
                assert_eq!(last_seen(), expected_seen);
            }
        };
        reject_all(t0, None);
        shared.receive_datagram(&packet, t0);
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
            shared.receive_datagram(&encode_announce(device).unwrap(), received);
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

        shared.receive_datagram(&packet, t0);
        let online = service.snapshot();
        assert_eq!(events.try_recv().unwrap(), online);

        for second in 1..=20 {
            let now = t0 + Duration::from_secs(second);
            if second == 9 {
                shared.receive_datagram(&packet, now);
            }
            if second == 20 {
                shared.receive_datagram(&invalid, now);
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

        shared.receive_datagram(&packet, t0 + Duration::from_millis(21_001));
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
        shared.receive_datagram(&encode_announce(&local).unwrap(), t0);
        assert!(service.snapshot().peers.is_empty());
        assert_eq!(events.try_iter().count(), 0);

        let (p, q) = (peer(1), peer(2));
        for a in [&p, &q] {
            shared.receive_datagram(&encode_announce(a).unwrap(), t0);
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
            shared.receive_datagram(packet, now);
            assert_eq!(service.snapshot(), before);
            assert_eq!(events.try_iter().count(), 0);
        }
        {
            let state = shared.state.lock().unwrap();
            assert_eq!(state.peers.entries[0].announcement, new_p);
            assert_eq!(state.peers.last_seen(&p.device.device_id), Some(now));
        }

        new_p.device.display_name = "Renamed".into();
        shared.receive_datagram(&encode_announce(&new_p).unwrap(), now);
        let renamed = service.snapshot();
        assert_eq!(renamed.peers, vec![new_p.device.clone(), q.device.clone()]);
        assert_eq!(renamed.sequence, before.sequence + 1);
        assert_eq!(events.try_recv().unwrap(), renamed);

        let goodbye = encode_goodbye(&p.device.device_id, new_p.instance_id).unwrap();
        shared.receive_datagram(&goodbye, now);
        shared.receive_datagram(&goodbye, now);
        let removed = service.snapshot();
        assert_eq!(removed.peers, vec![q.device.clone()]);
        assert_eq!(removed.sequence, before.sequence + 2);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![removed]);

        shared.receive_datagram(&encode_announce(&new_p).unwrap(), now);
        let returned = service.snapshot();
        assert_eq!(returned.peers, vec![q.device, new_p.device]);
        assert_eq!(returned.sequence, before.sequence + 3);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![returned]);
    }
}
