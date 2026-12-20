use super::{DeviceIdentity, Platform, create_or_read, device_id_from_spki, format_name};
use rcgen::PublicKeyData;
use std::{fs, io::ErrorKind, path::Path, sync::Barrier, thread};
use tempfile::tempdir;

#[test]
fn spki_vector() {
    // RFC 8032 §7.1 测试 1 的公钥，包含完整的 Ed25519 SPKI 头。
    let spki = data_encoding::HEXLOWER
        .decode(b"302a300506032b6570032100d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
        .unwrap();
    assert_eq!(
        device_id_from_spki(&spki),
        "A3R73D62FG5WBK2ZKV66MHW3BLWNWIYRGS7DBZ23IVPY4G3ZF6UQ"
    );
}

#[test]
fn verified_peer_name() {
    let dir = tempdir().unwrap();
    let local = DeviceIdentity::load_or_create(dir.path()).unwrap();
    assert_eq!(
        format_name(local.platform(), local.device_id()),
        local.display_name()
    );
    assert_eq!(format_name(Platform::Windows, "K7QDA"), "Windows · K7QD");
    assert_eq!(format_name(Platform::Unknown, "甲乙"), "未知设备 · 甲乙");
}

#[test]
fn platform_names() {
    use Platform::*;

    let id = format!("K7QD{}", "A".repeat(48));
    for (os, platform, label) in [
        ("windows", Windows, "Windows"),
        ("macos", MacOs, "macOS"),
        ("linux", Linux, "Linux"),
        ("android", Android, "Android"),
        ("ios", Ios, "iOS"),
        ("unknown", Unknown, "未知设备"),
        ("other-os", Unknown, "未知设备"),
    ] {
        assert_eq!(Platform::from_os(os), platform);
        assert_eq!(platform.label(), label);
        assert_eq!(format_name(platform, &id), format!("{label} · K7QD"));
    }
}

#[test]
fn reload_and_import() {
    let root = tempdir().unwrap();
    let dir = root.path().join("甲/identity");
    let first = DeviceIdentity::load_or_create(&dir).unwrap();
    let path = dir.join("ed25519.pk8");
    let before = fs::read(&path).unwrap();
    let again = DeviceIdentity::load_or_create(&dir).unwrap();
    let other = DeviceIdentity::load_or_create(&root.path().join("乙/identity")).unwrap();

    assert_eq!(first.device_id(), again.device_id());
    assert_ne!(first.device_id(), other.device_id());
    assert_eq!(again.device_id().len(), 52);
    assert!(
        again
            .device_id()
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
    );
    assert_eq!(first.display_name(), again.display_name());
    assert!(before == again.pkcs8_der() && before == fs::read(&path).unwrap());
    let pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
        &again.pkcs8_der().into(),
        &rcgen::PKCS_ED25519,
    )
    .unwrap();
    assert_eq!(
        device_id_from_spki(&pair.subject_public_key_info()),
        again.device_id()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn empty_directory_is_rejected() {
    assert_eq!(
        DeviceIdentity::load_or_create(Path::new(""))
            .err()
            .unwrap()
            .kind(),
        ErrorKind::InvalidInput
    );
}

#[test]
fn invalid_key_is_preserved() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ed25519.pk8");
    let load = || DeviceIdentity::load_or_create(dir.path());
    let original = load().unwrap();
    let der = original.pkcs8_der();
    let mut mismatched = der.to_vec();
    *mismatched.last_mut().unwrap() ^= 1;
    let p256 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();

    for bad in [
        vec![],
        der[..der.len() - 1].to_vec(),
        mismatched,
        [der, &[0]].concat(),
        vec![0; 4097],
        p256.serialize_der(),
    ] {
        fs::write(&path, &bad).unwrap();
        assert_eq!(load().err().unwrap().kind(), ErrorKind::InvalidData);
        assert!(fs::read(&path).unwrap() == bad);
    }
}

#[test]
fn read_failure_is_not_absence() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ed25519.pk8");
    let load = || DeviceIdentity::load_or_create(dir.path());
    fs::create_dir(&path).unwrap();
    assert!(load().is_err() && path.is_dir());

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        fs::remove_dir(&path).unwrap();
        let original = load().unwrap();
        let open = |share| {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(share)
                .open(&path)
                .unwrap()
        };
        let read_only = open(1);
        assert_eq!(load().unwrap().device_id(), original.device_id());
        drop(read_only);
        let exclusive = open(0);
        assert!(load().is_err());
        drop(exclusive);
        assert_eq!(load().unwrap().device_id(), original.device_id());
    }
}

#[test]
fn concurrent_first_open() {
    let root = tempdir().unwrap();
    let dir = root.path().join("identity");
    let barrier = Barrier::new(8);
    let ids = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    DeviceIdentity::load_or_create(&dir)
                        .unwrap()
                        .device_id()
                        .to_owned()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let reloaded = DeviceIdentity::load_or_create(&dir).unwrap();
    assert_eq!(ids.len(), 8);
    assert!(ids.iter().all(|id| id == reloaded.device_id()));
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn publish_conflict_reloads_winner() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ed25519.pk8");
    let original = DeviceIdentity::load_or_create(dir.path()).unwrap();
    assert_eq!(
        create_or_read(dir.path()).unwrap().device_id(),
        original.device_id()
    );
    fs::write(&path, []).unwrap();
    assert_eq!(
        create_or_read(dir.path()).err().unwrap().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(path.metadata().unwrap().len(), 0);
}
