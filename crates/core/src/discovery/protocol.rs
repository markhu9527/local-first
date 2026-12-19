use std::io;
use std::num::NonZeroU16;

use data_encoding::BASE32_NOPAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use super::DeviceInfo;
use crate::identity::Platform;

const VERSION: u8 = 2;
const MAX_PACKET_SIZE: usize = 512;

impl Serialize for Platform {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Windows => "windows",
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Unknown => "unknown",
        })
    }
}

impl<'de> Deserialize<'de> for Platform {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(deserializer)?.as_str() {
            "windows" => Self::Windows,
            "macos" => Self::MacOs,
            "linux" => Self::Linux,
            "android" => Self::Android,
            "ios" => Self::Ios,
            _ => Self::Unknown,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Announcement {
    #[serde(flatten)]
    pub device: DeviceInfo,
    pub instance_id: Uuid,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_port"
    )]
    pub transfer_port: Option<NonZeroU16>,
}

// 只有字段缺失才表示未开启传输服务，显式 null 和 0 都是非法端口。
fn present_port<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU16>, D::Error> {
    NonZeroU16::deserialize(deserializer).map(Some)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Message {
    Announce(Announcement),
    Goodbye {
        device_id: String,
        instance_id: Uuid,
    },
}

impl Message {
    fn has_valid_device_id(&self) -> bool {
        let id = match self {
            Self::Announce(a) => &a.device.device_id,
            Self::Goodbye { device_id, .. } => device_id,
        };
        id.len() == 52 && BASE32_NOPAD.decode_mut(id.as_bytes(), &mut [0; 32]).is_ok()
    }
}

#[derive(Serialize, Deserialize)]
struct Packet {
    version: u8,
    #[serde(flatten)]
    message: Message,
}

pub(super) fn encode_announce(a: &Announcement) -> io::Result<Vec<u8>> {
    encode_packet(Message::Announce(a.clone()))
}

pub(super) fn encode_goodbye(device_id: &str, instance_id: Uuid) -> io::Result<Vec<u8>> {
    encode_packet(Message::Goodbye {
        device_id: device_id.to_owned(),
        instance_id,
    })
}

fn encode_packet(message: Message) -> io::Result<Vec<u8>> {
    if !message.has_valid_device_id() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "设备 ID 格式无效",
        ));
    }
    let packet = serde_json::to_vec(&Packet {
        version: VERSION,
        message,
    })?;
    if packet.len() > MAX_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("设备发现报文超过 {MAX_PACKET_SIZE} 字节"),
        ));
    }
    Ok(packet)
}

pub(super) fn decode_packet(packet: &[u8]) -> Option<Message> {
    if packet.len() > MAX_PACKET_SIZE {
        return None;
    }
    let packet: Packet = serde_json::from_slice(packet).ok()?;
    (packet.version == VERSION && packet.message.has_valid_device_id()).then_some(packet.message)
}

#[cfg(test)]
mod tests {
    use super::{Announcement, Message, decode_packet, encode_announce, encode_goodbye};
    use crate::discovery::DeviceInfo;
    use crate::identity::Platform;
    use serde_json::{Value, json};
    use std::io::ErrorKind;
    use std::num::NonZeroU16;
    use uuid::Uuid;

    fn announcement() -> Announcement {
        Announcement {
            device: DeviceInfo {
                device_id: format!("K7QD{}", "A".repeat(48)),
                display_name: "Windows · K7QD".into(),
                platform: Platform::Windows,
            },
            instance_id: Uuid::new_v4(),
            transfer_port: None,
        }
    }

    #[test]
    fn v2_wire_contract() {
        let mut a = announcement();
        let id = a.device.device_id.clone();
        let uuid = a.instance_id;
        let packet = encode_announce(&a).unwrap();
        let online: Value = serde_json::from_slice(&packet).unwrap();
        assert_eq!(
            online,
            json!({
                "version": 2, "type": "announce", "deviceId": id, "instanceId": uuid,
                "displayName": "Windows · K7QD", "platform": "windows"
            })
        );
        assert_eq!(decode_packet(&packet), Some(Message::Announce(a.clone())));

        let goodbye = encode_goodbye(&id, uuid).unwrap();
        let offline: Value = serde_json::from_slice(&goodbye).unwrap();
        assert_eq!(
            offline,
            json!({
                "version": 2, "type": "goodbye", "deviceId": id, "instanceId": uuid
            })
        );
        assert_eq!(
            decode_packet(&goodbye),
            Some(Message::Goodbye {
                device_id: id,
                instance_id: uuid
            })
        );

        for port in [1, 45679, 65535] {
            a.transfer_port = NonZeroU16::new(port);
            let packet = encode_announce(&a).unwrap();
            let mut with_port: Value = serde_json::from_slice(&packet).unwrap();
            assert_eq!(with_port["transferPort"], port);
            with_port.as_object_mut().unwrap().remove("transferPort");
            assert_eq!(with_port, online);
            assert_eq!(decode_packet(&packet), Some(Message::Announce(a.clone())));
        }
    }

    #[test]
    fn v2_limits() {
        let mut a = announcement();
        for mut bytes in [
            encode_announce(&a).unwrap(),
            encode_goodbye(&a.device.device_id, a.instance_id).unwrap(),
        ] {
            let expected = decode_packet(&bytes).unwrap();
            bytes.resize(512, b' ');
            assert_eq!(decode_packet(&bytes), Some(expected));
            bytes.push(b' ');
            assert_eq!(decode_packet(&bytes), None);
        }

        a.device.display_name = "中".into();
        let padding = 512 - encode_announce(&a).unwrap().len();
        a.device.display_name.push_str(&"x".repeat(padding));
        let bytes = encode_announce(&a).unwrap();
        assert_eq!(bytes.len(), 512);
        assert_eq!(decode_packet(&bytes), Some(Message::Announce(a.clone())));
        a.device.display_name.push('x');
        assert_eq!(
            encode_announce(&a).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn v2_rejects_noncanonical_ids_on_send() {
        let mut a = announcement();
        for id in [
            "A".repeat(51),
            "a".repeat(52),
            format!("{}B", "A".repeat(51)),
        ] {
            a.device.device_id = id;
            assert_eq!(
                encode_announce(&a).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            assert_eq!(
                encode_goodbye(&a.device.device_id, a.instance_id)
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn v2_platforms() {
        let mut a = announcement();
        for (platform, wire, label) in [
            (Platform::Windows, "windows", "Windows"),
            (Platform::MacOs, "macos", "macOS"),
            (Platform::Linux, "linux", "Linux"),
            (Platform::Android, "android", "Android"),
            (Platform::Ios, "ios", "iOS"),
            (Platform::Unknown, "unknown", "未知设备"),
        ] {
            a.device.platform = platform;
            let packet = encode_announce(&a).unwrap();
            let online: Value = serde_json::from_slice(&packet).unwrap();
            assert_eq!(online["platform"], wire);
            assert_eq!(a.device.platform.label(), label);
            assert_eq!(decode_packet(&packet), Some(Message::Announce(a.clone())));
        }

        let mut future: Value = serde_json::from_slice(&encode_announce(&a).unwrap()).unwrap();
        future["platform"] = "future-os".into();
        let Some(Message::Announce(decoded)) = decode_packet(&serde_json::to_vec(&future).unwrap())
        else {
            panic!("unknown platform should still be discoverable");
        };
        assert_eq!(decoded.device.platform, Platform::Unknown);
        let online: Value = serde_json::from_slice(&encode_announce(&decoded).unwrap()).unwrap();
        assert_eq!(online["platform"], "unknown");
    }
}
