use std::io;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::DeviceInfo;

const VERSION: u8 = 1;
const MAX_PACKET_SIZE: usize = 256;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Message {
    Announce(DeviceInfo),
    Goodbye { instance_id: Uuid },
}

#[derive(Serialize, Deserialize)]
struct Packet {
    version: u8,
    #[serde(flatten)]
    message: Message,
}

pub(super) fn encode_announce(device: &DeviceInfo) -> io::Result<Vec<u8>> {
    encode_packet(Message::Announce(device.clone()))
}

pub(super) fn encode_goodbye(instance_id: Uuid) -> io::Result<Vec<u8>> {
    encode_packet(Message::Goodbye { instance_id })
}

fn encode_packet(message: Message) -> io::Result<Vec<u8>> {
    let packet = serde_json::to_vec(&Packet {
        version: VERSION,
        message,
    })?;
    if packet.len() > MAX_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "设备发现报文超过 256 字节",
        ));
    }
    Ok(packet)
}

pub(super) fn decode_packet(packet: &[u8]) -> Option<Message> {
    if packet.len() > MAX_PACKET_SIZE {
        return None;
    }
    let packet: Packet = serde_json::from_slice(packet).ok()?;
    (packet.version == VERSION).then_some(packet.message)
}

#[cfg(test)]
mod tests {
    use super::{Message, decode_packet, encode_announce};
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
        assert_eq!(decode_packet(&packet), Some(Message::Announce(device)));
    }
}
