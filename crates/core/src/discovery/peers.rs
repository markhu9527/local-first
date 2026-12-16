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
    use crate::discovery::DeviceInfo;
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
}
