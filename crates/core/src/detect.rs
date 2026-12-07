//! Game detection: engine, layout, exe, title.

use crate::engine::{self, EngineKind};
use anyhow::Result;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Game {
    pub path: PathBuf,
    pub engine: EngineKind,
    pub exe: Option<String>,
    pub title: String,
    pub js_base: String,   // path relative to the game root
    pub data_base: String, // path relative to the game root
}

#[derive(Debug)]
pub(crate) struct UnsupportedEngine {
    pub kind: EngineKind,
    pub(crate) name: &'static str,
}

impl std::fmt::Display for UnsupportedEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RPG Maker {} is not supported yet", self.name)
    }
}

impl std::error::Error for UnsupportedEngine {}

pub const SOURCE_MARKER: &str = ".rpgmrt-source";

pub fn copy_path(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

pub(crate) fn has_copy_marker(path: &Path) -> bool {
    // Even an older, empty or unreadable marker excludes the folder from discovery.
    copy_path(path, SOURCE_MARKER).symlink_metadata().is_ok()
}

pub(crate) fn is_windows_installer(path: &Path) -> Result<bool> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Ok(false);
    }
    has_windows_installer_signature(path)
}

pub(crate) fn has_windows_installer_signature(path: &Path) -> Result<bool> {
    // Self-extractors can be hundreds of MB. Inspect the executable stub and
    // the beginning of the embedded archive without opening the payload.
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    let Some(offset) = bytes.get(0x3c..0x40) else {
        return Ok(false);
    };
    let pe = u32::from_le_bytes(offset.try_into()?) as usize;
    if !bytes.starts_with(b"MZ")
        || !bytes
            .get(pe..)
            .is_some_and(|header| header.starts_with(b"PE\0\0"))
    {
        return Ok(false);
    }

    // The reference InstallShield archive exposes a CAB header after the
    // PE stub. Other installers carry their loader or archive signatures.
    let markers: &[&[u8]] = &[
        b"InstallShield",
        b"MSCF\0\0\0\0",
        b"Inno Setup Setup Data",
        b"Inno Setup Setup Loader",
        b"\xef\xbe\xad\xdeNullsoftInst",
        b"7z\xbc\xaf\x27\x1c",
        b"Rar!\x1a\x07",
        b"!@Install@!UTF-8!",
    ];
    Ok(markers
        .iter()
        .any(|marker| bytes.windows(marker.len()).any(|window| window == *marker)))
}

impl Game {
    pub fn detect(path: &str) -> Result<Game> {
        crate::engine::detect(path)
    }

    pub fn assets(&self) -> Box<dyn crate::engine::AssetIndex> {
        engine::data_for(self).assets(self)
    }

    pub fn data_files(&self) -> Vec<String> {
        let data = engine::data_for(self);
        if data.can_scan(self) {
            data.data_files(self)
        } else {
            Vec::new()
        }
    }

    /// Working copy path for the configured target under `<app dir>/games/`.
    pub fn workdir_path(&self) -> PathBuf {
        crate::workdir::workdir_path(self)
    }
}
