//! Finding USB drives, taking them away from the OS, and opening them raw.
//!
//! This is the only part of the core with per-OS code.

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::blockio::RawDevice;
use crate::Result;

#[cfg(target_os = "linux")]
#[path = "drive/linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "drive/macos.rs"]
mod os;
#[cfg(windows)]
#[path = "drive/windows.rs"]
mod os;

/// A whole disk the user could write to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveInfo {
    /// OS path: `\\.\PhysicalDrive2`, `/dev/sdb`, `/dev/disk4`.
    pub id: String,
    /// Vendor and model as reported by the drive.
    pub model: String,
    pub size: u64,
    pub sector_size: u32,
    /// Connected over USB / SD / MMC, or flagged as removable media.
    pub removable: bool,
    /// Holds the running OS. Never writable.
    pub system: bool,
    /// Mount points / drive letters currently in use.
    pub mounts: Vec<String>,
}

impl DriveInfo {
    /// e.g. `SanDisk Ultra (sdb) – 28.64 GiB [E:]`
    pub fn display_name(&self) -> String {
        let short = self.id.rsplit(['/', '\\']).next().unwrap_or(&self.id);
        let mut s = format!("{} ({short}) – {}", self.model.trim(), crate::human_size(self.size));
        if !self.mounts.is_empty() {
            s += &format!(" [{}]", self.mounts.join(", "));
        }
        s
    }
}

/// Lists drives. Unless `all` is set, only removable non-system drives are returned.
pub fn list(all: bool) -> Result<Vec<DriveInfo>> {
    let mut v = os::list()?;
    if !all {
        v.retain(|d| d.removable && !d.system);
    }
    v.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(v)
}

/// An exclusively opened drive. Dropping it (or calling [`OpenDrive::close`])
/// releases locks and tells the OS to re-read the partition table.
pub struct OpenDrive {
    pub info: DriveInfo,
    inner: Option<os::Handle>,
}

impl OpenDrive {
    fn h(&mut self) -> &mut os::Handle {
        self.inner.as_mut().expect("drive already closed")
    }

    /// Releases the drive and lets the OS pick up the new partitions.
    pub fn close(mut self) -> Result<()> {
        match self.inner.take() {
            Some(h) => h.finish(),
            None => Ok(()),
        }
    }
}

impl Drop for OpenDrive {
    fn drop(&mut self) {
        if let Some(h) = self.inner.take() {
            let _ = h.finish();
        }
    }
}

/// Unmounts/locks the drive and opens it for raw writing. Refuses system drives.
pub fn open(id: &str) -> Result<OpenDrive> {
    let info = os::list()?
        .into_iter()
        .find(|d| d.id == id)
        .ok_or_else(|| crate::Error::Drive(format!("drive {id} not found")))?;
    if info.system {
        return Err(crate::Error::Drive(format!("{id} holds the running operating system; refusing to touch it")));
    }
    let h = os::open(&info)?;
    Ok(OpenDrive { info, inner: Some(h) })
}

/// Whether this process can write to raw drives (root / Administrator).
pub fn is_elevated() -> bool {
    os::is_elevated()
}

impl Read for OpenDrive {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.h().file.read(buf)
    }
}
impl Write for OpenDrive {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.h().file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.h().file.flush()
    }
}
impl Seek for OpenDrive {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // Some raw devices can't seek relative to the end; resolve it ourselves.
        let pos = match pos {
            SeekFrom::End(d) => SeekFrom::Start((self.info.size as i64 + d) as u64),
            p => p,
        };
        self.h().file.seek(pos)
    }
}
impl RawDevice for OpenDrive {
    fn size(&self) -> u64 {
        self.info.size
    }
    fn sector_size(&self) -> u32 {
        self.info.sector_size
    }
    fn sync(&mut self) -> io::Result<()> {
        self.h().file.sync_all()
    }
}
