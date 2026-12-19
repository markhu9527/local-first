use super::frame::WireError;
use crate::identity::Platform;
use serde::de::{Error, IntoDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use uuid::{Uuid, Variant};

const MAX_TEXT_SIZE: u64 = 1_048_576;
const MAX_FILE_NAME_BYTES: usize = 255;

/// 对端自报的名称和平台仅供展示。身份取自连接的握手结果。
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub transfer_id: Uuid,
    pub sender_name: String,
    pub sender_platform: Platform,
    pub items: Vec<Item>,
}

impl Offer {
    pub(super) fn validate(&self) -> Result<(), WireError> {
        self.checked_sizes().map(drop)
    }

    pub(super) fn checked_sizes(&self) -> Result<BTreeMap<u32, u64>, WireError> {
        if self.transfer_id.get_variant() != Variant::RFC4122
            || self.transfer_id.get_version_num() != 4
        {
            return Err(WireError::Protocol);
        }
        let mut sizes = BTreeMap::new();
        for item in &self.items {
            if sizes.insert(item.index, item.size).is_some() {
                return Err(WireError::Protocol);
            }
            let valid = match &item.kind {
                ItemKind::Text => item.size <= MAX_TEXT_SIZE,
                ItemKind::File { name } => {
                    !matches!(name.as_str(), "" | "." | "..")
                        && name.len() <= MAX_FILE_NAME_BYTES
                        && !name.contains(['/', '\\', ':'])
                        && !name.contains(char::is_control)
                }
            };
            if !valid {
                return Err(WireError::Invalid);
            }
        }
        Ok(sizes)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub index: u32,
    pub size: u64,
    #[serde(flatten)]
    pub kind: ItemKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ItemKind {
    Text,
    File { name: String },
}

// 展平的枚举标签默认也接受数字序号，协议只允许字符串。
impl<'de> Deserialize<'de> for ItemKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            kind: String,
            name: Option<String>,
        }

        let Fields { kind, name } = Fields::deserialize(d)?;
        match kind.as_str() {
            "text" => Ok(Self::Text),
            "file" => Ok(Self::File {
                name: name.ok_or_else(|| D::Error::missing_field("name"))?,
            }),
            _ => Err(D::Error::unknown_variant(&kind, &["text", "file"])),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum RejectReason {
    Busy,
    Declined,
    Invalid,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CancelReason {
    User,
    Shutdown,
    Protocol,
    Storage,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Accepted {
    pub index: u32,
    pub offset: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum Control {
    Offer(Offer),
    Accept {
        #[serde(deserialize_with = "accepted_items")]
        items: Vec<Accepted>,
    },
    ItemReceived {
        index: u32,
    },
    Reject {
        #[serde(deserialize_with = "reason_string")]
        reason: RejectReason,
    },
    Cancel {
        #[serde(deserialize_with = "reason_string")]
        reason: CancelReason,
    },
    Ping,
}

// 与 offer 条目一样，只接受有字段名的对象，不能用 [index, offset] 代替。
fn accepted_items<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Accepted>, D::Error> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(flatten)]
        item: Accepted,
    }
    Ok(Vec::<Entry>::deserialize(d)?
        .into_iter()
        .map(|e| e.item)
        .collect())
}

// 限定为 JSON 字符串，避免把 {"declined":null} 等对象解析成用户决定。
fn reason_string<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(d)?.into_deserializer())
}

impl Control {
    pub(super) fn decode(body: &[u8]) -> Result<Self, WireError> {
        let json = body.strip_prefix(&[0]).ok_or(WireError::Protocol)?;
        let text = std::str::from_utf8(json).map_err(|_| WireError::Protocol)?;
        // Serde 也能按字段顺序从数组解码，此处必须有具名字段。
        if !text.trim_start().starts_with('{') {
            return Err(WireError::Protocol);
        }
        serde_json::from_str(text).map_err(|_| WireError::Protocol)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod data_tests {
    use super::*;
    use serde_json::{Value, json};

    fn decode(value: Value) -> Result<Control, WireError> {
        Control::decode(format!("\0{value}").as_bytes())
    }

    #[test]
    fn control_shapes() {
        for (control, mut wire) in [
            (
                Control::Accept {
                    items: vec![Accepted {
                        index: 7,
                        offset: 0,
                    }],
                },
                json!({"type":"accept","items":[{"index":7,"offset":0}]}),
            ),
            (
                Control::ItemReceived { index: 7 },
                json!({"type":"itemReceived","index":7}),
            ),
            (
                Control::Cancel {
                    reason: CancelReason::Storage,
                },
                json!({"type":"cancel","reason":"storage"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&control).unwrap(), wire);
            wire["future"] = json!(true);
            assert_eq!(decode(wire).unwrap(), control);
        }
        assert_eq!(
            decode(json!({"type":"accept","items":[{"index":7,"offset":u64::MAX,"x":0}]})).unwrap(),
            Control::Accept {
                items: vec![Accepted {
                    index: 7,
                    offset: u64::MAX
                }]
            }
        );
        for bad in [
            json!({"type":"accept"}),
            json!({"type":"accept","items":[{"index":7}]}),
            json!({"type":"accept","items":[{"offset":0}]}),
            json!({"type":"accept","items":[[7,0]]}),
            json!({"type":"itemReceived"}),
        ] {
            assert!(matches!(decode(bad), Err(WireError::Protocol)));
        }
    }
}
