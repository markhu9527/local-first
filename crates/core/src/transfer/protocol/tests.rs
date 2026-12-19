use super::{Control, Item, ItemKind, Offer};
use crate::identity::Platform;
use crate::transfer::frame::{PendingFrame, WireError};
use serde_json::{Value, json};
use std::io::ErrorKind;
use uuid::Uuid;

fn example(id: Uuid, platform: Platform) -> Offer {
    Offer {
        transfer_id: id,
        sender_name: "甲".into(),
        sender_platform: platform,
        items: vec![
            Item {
                index: 0,
                kind: ItemKind::Text,
                size: 1_048_576,
            },
            Item {
                index: 1,
                kind: ItemKind::File {
                    name: "中.txt".into(),
                },
                size: 4_294_967_296,
            },
        ],
    }
}

fn body(value: &Value) -> Vec<u8> {
    let mut bytes = vec![0];
    serde_json::to_writer(&mut bytes, value).unwrap();
    bytes
}

#[test]
fn offer_wire() {
    let id = Uuid::new_v4();
    for (platform, wire) in [
        (Platform::Windows, "windows"),
        (Platform::MacOs, "macos"),
        (Platform::Linux, "linux"),
        (Platform::Android, "android"),
        (Platform::Ios, "ios"),
        (Platform::Unknown, "unknown"),
    ] {
        let msg = Control::Offer(example(id, platform));
        let mut json = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            json,
            json!({
                "type":"offer", "transferId":id, "senderName":"甲", "senderPlatform":wire,
                "items":[
                    {"index":0,"kind":"text","size":1048576},
                    {"index":1,"kind":"file","size":4294967296u64,"name":"中.txt"}
                ]
            })
        );
        let decoded = Control::decode(&body(&json)).unwrap();
        assert_eq!(decoded, msg);
        json["senderPlatform"] = json!("future-os");
        json["other"] = json!({"array":[0, 1]});
        json["items"][0]["future"] = json!(true);
        json["items"][1]["extra"] = json!(null);
        let Control::Offer(offer) = Control::decode(&body(&json)).unwrap() else {
            panic!("应收到 offer");
        };
        assert_eq!(offer.sender_platform, Platform::Unknown);
        assert_eq!(offer, example(id, Platform::Unknown));
    }
}

fn assert_protocol(bytes: &[u8]) {
    assert!(
        matches!(Control::decode(bytes), Err(WireError::Protocol)),
        "{}",
        String::from_utf8_lossy(bytes)
    );
}

#[test]
fn bad_control() {
    for bytes in [
        &[][..],
        b"\0",
        b"\0{",
        b"\x01{\"type\":\"reject\",\"reason\":\"invalid\"}",
        b"\0{\"type\":\"cancel\",\"reason\":\"protocol\",\"other\":\"\xff\"}",
        b"\0{\"type\":\"reject\"}",
        b"\0{\"type\":\"cancel\"}",
        b"\0{\"type\":\"reject\",\"reason\":\"other\"}",
        b"\0{\"type\":\"cancel\",\"reason\":\"declined\"}",
        b"\0{\"type\":\"reject\",\"reason\":0}",
    ] {
        assert_protocol(bytes);
    }

    let valid = json!({
        "type":"offer","transferId":Uuid::new_v4(),"senderName":"甲","senderPlatform":"linux",
        "items":[{"index":0,"kind":"text","size":1},{"index":1,"kind":"file","size":2,"name":"f"}]
    });
    for path in ["", "/items/0", "/items/1"] {
        for key in valid.pointer(path).unwrap().as_object().unwrap().keys() {
            let mut missing = valid.clone();
            missing
                .pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert_protocol(&body(&missing));
        }
    }
    for (path, value) in [
        ("/type", json!("unknown")),
        ("/type", json!(0)),
        ("/items/0", json!([0, 1, "text"])),
        ("/items/0/kind", json!("folder")),
        ("/items/0/kind", json!(0)),
        ("/items/0/size", json!(-1)),
        ("/items/1/index", json!(4_294_967_296u64)),
        ("/senderPlatform", json!(1)),
        ("/transferId", json!("bad")),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert_protocol(&body(&bad));
    }
    for id in [
        Uuid::nil(),
        Uuid::parse_str("12345678-1234-4234-0234-123456789012").unwrap(),
        Uuid::parse_str("12345678-1234-5234-8234-123456789012").unwrap(),
    ] {
        let offer = example(id, Platform::Unknown);
        assert!(matches!(offer.validate(), Err(WireError::Protocol)));
    }
}

#[test]
fn reasons_must_be_strings() {
    assert_protocol(&body(&json!({"type":"reject","reason":{"declined":null}})));
    assert_protocol(&body(&json!({"type":"cancel","reason":{"protocol":null}})));
}

#[test]
fn messages_require_field_names() {
    assert_protocol(&body(&json!(["reject", "declined"])));
}

#[test]
fn offer_limits() {
    let id = Uuid::new_v4();
    let mut offer = example(id, Platform::Windows);
    for name in ["中".repeat(85), "a".repeat(255)] {
        offer.items[1].kind = ItemKind::File { name: name.clone() };
        assert!(offer.validate().is_ok());
        offer.items[1].kind = ItemKind::File { name: name + "a" };
        assert!(matches!(offer.validate(), Err(WireError::Invalid)));
    }
    for name in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "C:x",
        "a\0b",
        "a\nb",
        "a\x7f",
        "a\u{0085}",
    ] {
        offer.items[1].kind = ItemKind::File { name: name.into() };
        assert!(
            matches!(offer.validate(), Err(WireError::Invalid)),
            "{name:?}"
        );
    }
    let mut offer = example(id, Platform::Windows);
    offer.items[0].size = 1_048_577;
    assert!(matches!(offer.validate(), Err(WireError::Invalid)));

    let mut msg = Control::Offer(example(id, Platform::Windows));
    let padding = 1_048_575 - serde_json::to_vec(&msg).unwrap().len();
    if let Control::Offer(offer) = &mut msg {
        offer.sender_name.push_str(&"a".repeat(padding));
    }
    assert_eq!(serde_json::to_vec(&msg).unwrap().len(), 1_048_575);
    assert!(PendingFrame::control(&msg).is_ok());
    if let Control::Offer(offer) = &mut msg {
        offer.sender_name.push('a');
    }
    assert_eq!(
        PendingFrame::control(&msg).err().unwrap().kind(),
        ErrorKind::InvalidInput
    );
}
