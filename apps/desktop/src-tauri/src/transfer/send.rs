use std::ffi::OsStr;
use std::io::ErrorKind;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};

use local_first_core::discovery::DeviceInfo;
use local_first_core::transfer::{ItemKind, OutgoingItem, TransferService};
use uuid::Uuid;

use super::TransferError;
use super::source::FileSource;

const MAX_FILE_NAME_BYTES: usize = 255;

pub(super) struct Batch {
    pub(super) peer: DeviceInfo,
    pub(super) candidates: Vec<SocketAddrV4>,
    pub(super) items: Vec<OutgoingItem>,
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
    let (peer, candidates) = lookup();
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
    service
        .send_candidates(&batch.peer.device_id, batch.candidates, batch.items)
        .await
        .map_err(|error| {
            if error.kind() == ErrorKind::InvalidInput {
                TransferError::TooManyFiles
            } else {
                TransferError::StartFailed
            }
        })
}

#[cfg(test)]
mod tests {
    use super::TransferError;
    use super::{Batch, checked_name, enqueue, prepare};
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::{DeviceIdentity, Platform};
    use local_first_core::transfer::{ItemKind, ListenConfig, TransferService};
    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddrV4};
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
        service.shutdown().await.unwrap();
        assert!(events.try_recv().is_err());
    }
}
