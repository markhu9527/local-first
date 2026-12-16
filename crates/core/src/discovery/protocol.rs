use std::io;

use serde::{Deserialize, Serialize};

use super::DeviceInfo;

const VERSION: u8 = 1;
const MAX_PACKET_SIZE: usize = 256;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum MessageType {
    Announce,
}

#[derive(Serialize, Deserialize)]
struct Announcement {
    version: u8,
    #[serde(rename = "type")]
    kind: MessageType,
    #[serde(flatten)]
    device: DeviceInfo,
}

pub(super) fn encode_announce(device: &DeviceInfo) -> io::Result<Vec<u8>> {
    let packet = serde_json::to_vec(&Announcement {
        version: VERSION,
        kind: MessageType::Announce,
        device: device.clone(),
    })?;
    if packet.len() > MAX_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "设备公告超过 256 字节",
        ));
    }
    Ok(packet)
}

pub(super) fn decode_announce(packet: &[u8]) -> Option<DeviceInfo> {
    if packet.len() > MAX_PACKET_SIZE {
        return None;
    }
    let announcement: Announcement = serde_json::from_slice(packet).ok()?;
    (announcement.version == VERSION).then_some(announcement.device)
}

#[cfg(test)]
mod tests {
    use super::{decode_announce, encode_announce};
    use crate::discovery::DeviceInfo;
    use serde_json::{Value, json};
    use uuid::Uuid;

    #[test]
    fn announce_v1_wire_contract() {
        let device = DeviceInfo {
            instance_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap(),
            display_name: "Windows · 7A3F".into(),
            platform: "Windows".into(),
        };

        let packet = encode_announce(&device).unwrap();
        assert!(packet.len() <= 256);
        assert_eq!(
            serde_json::from_slice::<Value>(&packet).unwrap(),
            json!({
                "version": 1,
                "type": "announce",
                "instanceId": "550e8400-e29b-41d4-a716-446655440000",
                "displayName": "Windows · 7A3F",
                "platform": "Windows"
            })
        );
        assert_eq!(decode_announce(&packet), Some(device));
    }
}
