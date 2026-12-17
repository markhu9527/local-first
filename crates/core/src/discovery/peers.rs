use std::time::Instant;

use uuid::Uuid;

use super::DeviceInfo;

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
    use crate::discovery::protocol::{decode_announce, encode_announce};
    use crate::discovery::{DeviceInfo, DiscoveryService, DiscoveryStatus};
    use serde_json::Value;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    #[test]
    fn announce_refreshes_only_last_seen() {
        let device = DeviceInfo {
            instance_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap(),
            display_name: "Windows · 7A3F".into(),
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
    fn invalid_datagrams_preserve_peer_and_last_seen() {
        let service = DiscoveryService::new(|_| {});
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
            assert_eq!(decode_announce(bytes), None, "{label}");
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

        assert_eq!(decode_announce(&boundary), Some(changed.clone()));
        shared.receive_datagram(&boundary, t3);
        let recovered = service.snapshot();
        assert_eq!(recovered.peers, vec![changed]);
        assert_eq!(recovered.sequence, original.sequence + 1);
        assert_eq!(last_seen(), t3);
    }
}
