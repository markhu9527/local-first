use std::ffi::OsStr;
use std::io::{Cursor, ErrorKind};
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};

use local_first_core::discovery::DeviceInfo;
use local_first_core::transfer::{ItemKind, OutgoingItem, TransferService};
use uuid::Uuid;

use super::TransferError;
use super::source::FileSource;

const MAX_FILE_NAME_BYTES: usize = 255;
pub(super) const MAX_TEXT_BYTES: usize = 1_048_576;

pub(super) struct Batch {
    pub(super) peer: DeviceInfo,
    pub(super) candidates: Vec<SocketAddrV4>,
    pub(super) items: Vec<OutgoingItem>,
}

pub(super) fn validate_text(text: &str) -> Result<(), TransferError> {
    match text.len() {
        0 => Err(TransferError::EmptyText),
        1..=MAX_TEXT_BYTES => Ok(()),
        _ => Err(TransferError::TextTooLarge),
    }
}

pub(super) fn prepare_text(
    text: String,
    lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>),
) -> Result<Batch, TransferError> {
    validate_text(&text)?;
    let item = OutgoingItem {
        kind: ItemKind::Text,
        size: text.len() as u64,
        source: Box::new(Cursor::new(text.into_bytes())),
    };
    target_batch(vec![item], lookup())
}

pub(super) fn checked_name(name: &OsStr) -> Result<String, TransferError> {
    let display = name.to_string_lossy();
    let Some(utf8) = name.to_str() else {
        return Err(TransferError::FileNameTooLong {
            file_name: display.into_owned(),
        });
    };
    if utf8.len() > MAX_FILE_NAME_BYTES {
        return Err(TransferError::FileNameTooLong {
            file_name: utf8.to_owned(),
        });
    }
    if matches!(utf8, "" | "." | "..")
        || utf8.contains(['/', '\\', ':'])
        || utf8.contains(char::is_control)
    {
        return Err(unreadable_name(utf8));
    }
    Ok(utf8.to_owned())
}

fn unreadable_name(name: &str) -> TransferError {
    TransferError::FileUnreadable {
        file_name: name.to_owned(),
    }
}

fn path_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) async fn prepare(
    paths: &[PathBuf],
    lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>),
) -> Result<Batch, TransferError> {
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|_| unreadable_name(&path_label(path)))?;
        if metadata.is_dir() {
            return Err(TransferError::FolderUnsupported);
        }
        let name = path
            .file_name()
            .ok_or_else(|| unreadable_name(&path_label(path)))
            .and_then(checked_name)?;
        if !metadata.is_file() {
            return Err(unreadable_name(&name));
        }
        let (source, size) = FileSource::open(path)
            .await
            .map_err(|_| unreadable_name(&name))?;
        items.push(OutgoingItem {
            kind: ItemKind::File { name },
            size,
            source: Box::new(source),
        });
    }
    target_batch(items, lookup())
}

fn target_batch(
    items: Vec<OutgoingItem>,
    (peer, candidates): (Option<DeviceInfo>, Vec<SocketAddrV4>),
) -> Result<Batch, TransferError> {
    let Some(peer) = peer.filter(|_| !candidates.is_empty()) else {
        return Err(TransferError::PeerOffline);
    };
    Ok(Batch {
        peer,
        candidates,
        items,
    })
}

pub(super) async fn enqueue(
    service: &TransferService,
    batch: Batch,
) -> Result<Uuid, TransferError> {
    let files = batch
        .items
        .first()
        .is_some_and(|item| matches!(item.kind, ItemKind::File { .. }));
    service
        .send_candidates(&batch.peer.device_id, batch.candidates, batch.items)
        .await
        .map_err(|error| {
            if files && error.kind() == ErrorKind::InvalidInput {
                TransferError::TooManyFiles
            } else {
                TransferError::StartFailed
            }
        })
}

#[cfg(test)]
mod tests {
    use super::TransferError;
    use super::{Batch, checked_name, enqueue, prepare, prepare_text};
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::{DeviceIdentity, Platform};
    use local_first_core::transfer::{ItemKind, ListenConfig, TransferService};
    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use tokio::io::AsyncReadExt;
    use tokio::sync::mpsc::unbounded_channel;

    fn peer() -> DeviceInfo {
        DeviceInfo {
            device_id: "A".repeat(52),
            display_name: "Windows · AAAA".into(),
            platform: Platform::Windows,
        }
    }

    fn addr() -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)
    }

    fn sample() -> Vec<u8> {
        (0..65_539).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn text_source() {
        let online = || (Some(peer()), vec![addr()]);
        let mut batch = prepare_text("\t甲🙂\n".into(), online).unwrap();
        assert_eq!(batch.peer, peer());
        assert_eq!(batch.candidates, [addr()]);
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].kind, ItemKind::Text);
        assert_eq!(batch.items[0].size, 9);
        let mut bytes = Vec::new();
        batch.items[0].source.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, "\t甲🙂\n".as_bytes());

        assert_eq!(prepare_text(" ".into(), online).unwrap().items[0].size, 1);
        assert_eq!(
            prepare_text(" ".repeat(1_048_576), online).unwrap().items[0].size,
            1_048_576
        );
        assert!(matches!(
            prepare_text(String::new(), || panic!()),
            Err(TransferError::EmptyText)
        ));
        assert!(matches!(
            prepare_text("a".repeat(1_048_577), || panic!()),
            Err(TransferError::TextTooLarge)
        ));
        assert!(matches!(
            prepare_text("🙂".repeat(262_144) + "a", || panic!()),
            Err(TransferError::TextTooLarge)
        ));
        for target in [(None, vec![]), (None, vec![addr()]), (Some(peer()), vec![])] {
            assert!(matches!(
                prepare_text("甲".into(), || target),
                Err(TransferError::PeerOffline)
            ));
        }
    }

    #[test]
    fn name_bytes() {
        let n = "中".repeat(85);
        assert_eq!(checked_name(OsStr::new(&n)).unwrap(), n);
        assert_eq!(
            checked_name(OsStr::new(&format!("{n}a"))).unwrap_err(),
            TransferError::FileNameTooLong {
                file_name: format!("{n}a")
            }
        );
        #[cfg(windows)]
        {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt;
            assert_eq!(
                checked_name(&OsString::from_wide(&[0xd800])).unwrap_err(),
                TransferError::FileNameTooLong {
                    file_name: "\u{fffd}".into()
                }
            );
        }
    }

    #[tokio::test]
    async fn batch_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("样本.bin");
        let zero = dir.path().join("空.txt");
        let folder = dir.path().join("dir");
        let lost = dir.path().join("丢失.txt");
        std::fs::write(&ok, sample()).unwrap();
        std::fs::write(&zero, []).unwrap();
        std::fs::create_dir(&folder).unwrap();
        #[cfg(windows)]
        let long = {
            let path = dir.path().join(format!("{}a", "中".repeat(85)));
            std::fs::write(&path, b"x").unwrap();
            path
        };

        let peer = peer();
        let addr = addr();
        let target = || (Some(peer.clone()), vec![addr]);
        let b = prepare(&[ok.clone(), zero], target).await.unwrap();
        assert_eq!(
            (&b.peer, b.candidates.as_slice()),
            (&peer, [addr].as_slice())
        );
        assert_eq!(
            b.items.iter().map(|i| i.size).collect::<Vec<_>>(),
            [65_539, 0]
        );
        assert_eq!(
            b.items[0].kind,
            ItemKind::File {
                name: "样本.bin".into()
            }
        );
        for (bad, message) in [
            (folder, TransferError::FolderUnsupported),
            (
                lost,
                TransferError::FileUnreadable {
                    file_name: "丢失.txt".into(),
                },
            ),
        ] {
            assert_eq!(
                prepare(&[ok.clone(), bad], || panic!())
                    .await
                    .err()
                    .unwrap(),
                message
            );
        }
        #[cfg(windows)]
        assert_eq!(
            prepare(&[ok.clone(), long], || panic!())
                .await
                .err()
                .unwrap(),
            TransferError::FileNameTooLong {
                file_name: format!("{}a", "中".repeat(85))
            }
        );
        for p in [Some(peer.clone()), None] {
            assert_eq!(
                prepare(std::slice::from_ref(&ok), || (p, vec![]))
                    .await
                    .err()
                    .unwrap(),
                TransferError::PeerOffline
            );
        }
    }

    #[tokio::test]
    async fn oversize_before_enqueue() {
        let identity_dir = tempfile::tempdir().unwrap();
        let identity = DeviceIdentity::load_or_create(identity_dir.path()).unwrap();
        let (tx, mut events) = unbounded_channel();
        let service = TransferService::start(
            &tokio::runtime::Handle::current(),
            &identity,
            ListenConfig {
                interface: Ipv4Addr::LOCALHOST,
                port: 0,
            },
            move |event| {
                tx.send(event).unwrap();
            },
        )
        .unwrap();
        let batch = Batch {
            peer: peer(),
            candidates: vec![addr()],
            items: (0..4096)
                .map(|_| local_first_core::transfer::OutgoingItem {
                    kind: ItemKind::File {
                        name: "a".repeat(255),
                    },
                    size: 0,
                    source: Box::new(tokio::io::empty()),
                })
                .collect(),
        };
        assert_eq!(
            enqueue(&service, batch).await.unwrap_err(),
            TransferError::TooManyFiles
        );
        let mut text = prepare_text("甲".into(), || (Some(peer()), vec![addr()])).unwrap();
        text.items[0].size = 1_048_577;
        assert_eq!(
            enqueue(&service, text).await.unwrap_err(),
            TransferError::StartFailed
        );
        service.shutdown().await.unwrap();
        assert!(events.try_recv().is_err());
    }
}
