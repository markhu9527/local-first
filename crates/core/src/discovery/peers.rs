use std::time::{Duration, Instant};

use uuid::Uuid;

use super::DeviceInfo;

const PEER_TIMEOUT: Duration = Duration::from_secs(12);

struct PeerEntry {
    device: DeviceInfo,
    last_seen: Instant,
}

#[derive(Default)]
pub(super) struct PeerTable {
    entries: Vec<PeerEntry>,
}

impl PeerTable {
    pub(super) fn receive_announcement(
        &mut self,
        local_id: Uuid,
        device: DeviceInfo,
        now: Instant,
    ) -> bool {
        if device.instance_id == local_id {
            return false;
        }
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.device.instance_id == device.instance_id)
        {
            entry.last_seen = entry.last_seen.max(now);
            if entry.device == device {
                return false;
            }
            entry.device = device;
        } else {
            self.entries.push(PeerEntry {
                device,
                last_seen: now,
            });
        }
        true
    }

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.last_seen) < PEER_TIMEOUT);
        self.entries.len() != before
    }

    pub(super) fn remove(&mut self, instance_id: Uuid) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.device.instance_id == instance_id)
        else {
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

    #[cfg(all(test, windows))]
    pub(super) fn last_seen(&self, instance_id: Uuid) -> Option<Instant> {
        self.entries
            .iter()
            .find(|entry| entry.device.instance_id == instance_id)
            .map(|entry| entry.last_seen)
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
    use crate::discovery::protocol::{Message, decode_packet, encode_announce};
    use crate::discovery::tests::{service_with_events, temporary_identity};
    use crate::discovery::{DeviceInfo, DiscoveryService, DiscoverySnapshot, DiscoveryStatus};
    use serde_json::{Value, json};
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    fn running_service() -> (DiscoveryService, Receiver<DiscoverySnapshot>) {
        let (service, events) = service_with_events();
        service.shared.set_status(DiscoveryStatus::Running);
        assert_eq!(events.try_recv().unwrap(), service.snapshot());
        (service, events)
    }

    fn peer(id: u128) -> DeviceInfo {
        DeviceInfo {
            instance_id: Uuid::from_u128(id),
            display_name: "Shared".into(),
            platform: "Windows".into(),
        }
    }

    #[test]
    fn announce_refreshes_only_last_seen() {
        let device = DeviceInfo {
            instance_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap(),
            display_name: "Windows · K7QD".into(),
            platform: "Windows".into(),
        };
        let mut table = PeerTable::default();
        let first = Instant::now();
        let next = first + Duration::from_secs(3);

        assert!(table.receive_announcement(Uuid::nil(), device.clone(), first));
        assert_eq!(table.entries[0].last_seen, first);
        assert!(!table.receive_announcement(Uuid::nil(), device.clone(), next));
        assert_eq!(table.entries[0].last_seen, next);
        assert_eq!(table.devices(), vec![device]);
    }

    #[test]
    fn status_change_publishes_full_snapshot_once() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let device = peer(1);
        shared.receive_datagram(&encode_announce(&device).unwrap(), Instant::now());
        let online = service.snapshot();
        assert_eq!(online.peers, vec![device]);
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
        let service = DiscoveryService::new(&temporary_identity(), |_| {});
        let shared = &service.shared;
        shared.set_status(DiscoveryStatus::Running);
        let empty = service.snapshot();
        assert!(empty.peers.is_empty());
        let last_seen = || shared.state.lock().unwrap().peers.entries[0].last_seen;

        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let t3 = t0 + Duration::from_secs(3);
        let peer = DeviceInfo {
            instance_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").unwrap(),
            display_name: "Shared".into(),
            platform: "Windows".into(),
        };
        let changed = DeviceInfo {
            instance_id: peer.instance_id,
            display_name: "Zulu".into(),
            platform: "macOS".into(),
        };
        let packet = encode_announce(&changed).unwrap();
        let mut truncated = packet.clone();
        assert_eq!(truncated.pop(), Some(b'}'));

        let mut wrong_platform: Value = serde_json::from_slice(&packet).unwrap();
        let mut unknown_version = wrong_platform.clone();
        wrong_platform["platform"] = 7.into();
        unknown_version["version"] = 2.into();
        let wrong_platform = serde_json::to_vec(&wrong_platform).unwrap();
        let unknown_version = serde_json::to_vec(&unknown_version).unwrap();
        assert!(wrong_platform.len() < 256);
        assert!(unknown_version.len() < 256);

        let mut oversized = packet.clone();
        oversized.resize(257, b' ');
        let mut boundary = packet;
        boundary.resize(256, b' ');
        let invalid = [
            ("truncated JSON", truncated),
            ("numeric platform", wrong_platform),
            ("257-byte announcement", oversized),
            ("unknown version", unknown_version),
        ];

        for (label, bytes) in &invalid {
            assert_eq!(decode_packet(bytes), None, "{label}");
            shared.receive_datagram(bytes, t0);
            assert_eq!(service.snapshot(), empty, "{label}");
        }

        shared.receive_datagram(&encode_announce(&peer).unwrap(), t1);
        let original = service.snapshot();
        assert_eq!(original.peers, vec![peer]);
        assert_eq!(original.sequence, empty.sequence + 1);
        assert_eq!(last_seen(), t1);

        for (label, bytes) in &invalid {
            shared.receive_datagram(bytes, t2);
            assert_eq!(service.snapshot(), original, "{label}");
            assert_eq!(last_seen(), t1, "{label}");
        }

        assert_eq!(
            decode_packet(&boundary),
            Some(Message::Announce(changed.clone()))
        );
        shared.receive_datagram(&boundary, t3);
        let recovered = service.snapshot();
        assert_eq!(recovered.peers, vec![changed]);
        assert_eq!(recovered.sequence, original.sequence + 1);
        assert_eq!(last_seen(), t3);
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
        invalid["version"] = 2.into();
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
        assert_eq!(returned.peers, vec![p]);
        assert_eq!(returned.sequence, online.sequence + 2);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![returned]);
    }

    #[test]
    fn goodbye_removes_only_matching_instance_once() {
        let (service, events) = running_service();
        let shared = &service.shared;
        let t0 = Instant::now();
        let (p, q) = (peer(1), peer(2));
        let p_announcement = encode_announce(&p).unwrap();
        shared.receive_datagram(&p_announcement, t0);
        shared.receive_datagram(&encode_announce(&q).unwrap(), t0);
        let online = service.snapshot();
        assert_eq!(online.peers, vec![p.clone(), q.clone()]);
        assert_eq!(events.try_iter().count(), 2);

        let goodbye = |version, id| {
            serde_json::to_vec(&json!({ "version": version, "type": "goodbye", "instanceId": id }))
                .unwrap()
        };
        let p_goodbye = goodbye(1, json!(p.instance_id));
        let mut oversized = p_goodbye.clone();
        oversized.resize(257, b' ');
        for packet in [
            goodbye(1, json!(Uuid::from_u128(3))),
            goodbye(1, json!(shared.local.instance_id)),
            goodbye(2, json!(p.instance_id)),
            goodbye(1, json!("not a UUID")),
            oversized,
        ] {
            shared.receive_datagram(&packet, t0);
            assert_eq!(service.snapshot(), online);
            assert_eq!(events.try_iter().count(), 0);
        }

        shared.receive_datagram(&p_goodbye, t0);
        let removed = service.snapshot();
        assert_eq!(removed.peers, vec![q.clone()]);
        assert_eq!(removed.sequence, online.sequence + 1);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![removed.clone()]);

        shared.receive_datagram(&p_goodbye, t0);
        assert_eq!(service.snapshot(), removed);
        assert_eq!(events.try_iter().count(), 0);

        shared.receive_datagram(&p_announcement, t0);
        let returned = service.snapshot();
        assert_eq!(returned.peers, vec![q, p]);
        assert_eq!(returned.sequence, online.sequence + 2);
        assert_eq!(events.try_iter().collect::<Vec<_>>(), vec![returned]);
    }
}
