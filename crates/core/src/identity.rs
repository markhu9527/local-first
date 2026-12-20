//! 本机持久身份和设备展示名。

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use aws_lc_rs::{digest, pkcs8};
use tempfile::NamedTempFile;

#[cfg(test)]
mod tests;

const KEY_FILE: &str = "ed25519.pk8";
const MAX_KEY_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
    Android,
    Ios,
    Unknown,
}

impl Platform {
    fn from_os(os: &str) -> Self {
        match os {
            "windows" => Self::Windows,
            "macos" => Self::MacOs,
            "linux" => Self::Linux,
            "android" => Self::Android,
            "ios" => Self::Ios,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::MacOs => "macOS",
            Self::Linux => "Linux",
            Self::Android => "Android",
            Self::Ios => "iOS",
            Self::Unknown => "未知设备",
        }
    }
}

pub struct DeviceIdentity {
    pkcs8: pkcs8::Document,
    device_id: String,
}

impl DeviceIdentity {
    /// 仅在目录内没有密钥时创建身份。已有密钥损坏或不可读时保留原件并报错。
    pub fn load_or_create(dir: &Path) -> io::Result<Self> {
        if dir.as_os_str().is_empty() {
            return Err(io::Error::new(ErrorKind::InvalidInput, "身份目录不能为空"));
        }
        if let Some(identity) = read_identity(dir)? {
            return Ok(identity);
        }
        fs::create_dir_all(dir)?;
        create_or_read(dir)
    }

    fn from_pair(pair: &Ed25519KeyPair) -> io::Result<Self> {
        let spki: PublicKeyX509Der<'static> = pair
            .public_key()
            .as_der()
            .map_err(|_| io::Error::other("无法导出设备公钥"))?;
        let pkcs8 = pair
            .to_pkcs8()
            .map_err(|_| io::Error::other("无法编码设备私钥"))?;
        Ok(Self {
            pkcs8,
            device_id: device_id_from_spki(spki.as_ref()),
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn platform(&self) -> Platform {
        Platform::from_os(std::env::consts::OS)
    }

    pub fn display_name(&self) -> String {
        format_name(self.platform(), self.device_id())
    }

    pub(crate) fn pkcs8_der(&self) -> &[u8] {
        self.pkcs8.as_ref()
    }
}

pub(crate) fn device_id_from_spki(spki: &[u8]) -> String {
    let hash = digest::digest(&digest::SHA256, spki);
    data_encoding::BASE32_NOPAD.encode(hash.as_ref())
}

/// 按平台和设备 ID 生成展示名。调用方传入握手验证过的 ID，本函数只负责格式化。
pub fn format_name(platform: Platform, id: &str) -> String {
    format!(
        "{} · {}",
        platform.label(),
        id.chars().take(4).collect::<String>()
    )
}

fn read_identity(dir: &Path) -> io::Result<Option<DeviceIdentity>> {
    let path = dir.join(KEY_FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !metadata.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "设备密钥必须是普通文件",
        ));
    }

    let mut der = Vec::new();
    File::open(path)?
        .take(MAX_KEY_BYTES as u64 + 1)
        .read_to_end(&mut der)?;
    if der.len() > MAX_KEY_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "设备密钥文件过大"));
    }
    let pair = Ed25519KeyPair::from_pkcs8(&der)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "无效的 Ed25519 设备密钥"))?;
    let identity = DeviceIdentity::from_pair(&pair)?;
    // 解析器也接受 PKCS#8 v1。只接受本应用写出的完整 v2 编码。
    if der != identity.pkcs8_der() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "设备密钥的 PKCS#8 v2 编码不完整或不匹配",
        ));
    }
    Ok(Some(identity))
}

fn create_or_read(dir: &Path) -> io::Result<DeviceIdentity> {
    let pair = Ed25519KeyPair::generate().map_err(|_| io::Error::other("无法生成设备密钥"))?;
    let candidate = DeviceIdentity::from_pair(&pair)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(candidate.pkcs8_der())?;
    temp.as_file().sync_all()?;

    // 并发首次启动时，所有实例都使用最先发布的完整密钥。
    match temp.persist_noclobber(dir.join(KEY_FILE)) {
        Ok(_) => Ok(candidate),
        Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
            drop(err);
            read_identity(dir)?
                .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "并发创建的设备密钥已消失"))
        }
        Err(err) => Err(err.error),
    }
}
