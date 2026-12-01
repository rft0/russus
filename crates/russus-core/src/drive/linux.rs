//! Linux: sysfs for discovery, umount2 + O_EXCL for exclusive access.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

use super::DriveInfo;
use crate::{Error, Result};

const BLKRRPART: libc::c_ulong = 0x125F;

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

/// Decodes the octal escapes (`\040` for space) used in /proc/mounts.
fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// (device, mount point) pairs from /proc/mounts.
fn mounts() -> Vec<(String, String)> {
    let text = fs::read_to_string("/proc/mounts").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((unescape_mount(it.next()?), unescape_mount(it.next()?)))
        })
        .collect()
}

/// Kernel names of a disk and all its partitions (`sdb`, `sdb1`, ...).
fn disk_and_parts(name: &str) -> Vec<String> {
    let mut v = vec![name.to_string()];
    if let Ok(rd) = fs::read_dir(format!("/sys/block/{name}")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(name) && e.path().join("partition").exists() {
                v.push(n);
            }
        }
    }
    v
}

/// Mount points belonging to the disk, resolving /dev/disk/by-* symlinks.
fn disk_mounts(name: &str, all: &[(String, String)]) -> Vec<String> {
    let names = disk_and_parts(name);
    all.iter()
        .filter(|(dev, _)| {
            let real = fs::canonicalize(dev).map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| dev.clone());
            real.strip_prefix("/dev/").map(|n| names.iter().any(|x| x == n)).unwrap_or(false)
        })
        .map(|(_, mp)| mp.clone())
        .collect()
}

pub fn list() -> Result<Vec<DriveInfo>> {
    let all_mounts = mounts();
    let mut out = Vec::new();
    for e in fs::read_dir("/sys/block")?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if ["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"].iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let base = format!("/sys/block/{name}");
        let sectors: u64 = read_trim(format!("{base}/size")).and_then(|s| s.parse().ok()).unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let sector_size: u32 =
            read_trim(format!("{base}/queue/logical_block_size")).and_then(|s| s.parse().ok()).unwrap_or(512);
        let real = fs::canonicalize(&base).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let removable = read_trim(format!("{base}/removable")).as_deref() == Some("1")
            || real.contains("/usb")
            || name.starts_with("mmcblk");
        let vendor = read_trim(format!("{base}/device/vendor")).unwrap_or_default();
        let model = read_trim(format!("{base}/device/model")).unwrap_or_default();
        let mut model = format!("{vendor} {model}").trim().to_string();
        if model.is_empty() {
            model = name.clone();
        }
        let mounts = disk_mounts(&name, &all_mounts);
        let system = mounts.iter().any(|m| {
            ["/", "/boot", "/boot/efi", "/efi", "/usr", "/var", "/home"].contains(&m.as_str())
        }) || all_mounts.iter().any(|(dev, mp)| {
            mp == "[SWAP]" && disk_and_parts(&name).iter().any(|n| dev.ends_with(n.as_str()))
        });
        out.push(DriveInfo {
            id: format!("/dev/{name}"),
            model,
            size: sectors * 512, // sysfs `size` is always in 512-byte units
            sector_size,
            removable,
            system,
            mounts,
        });
    }
    Ok(out)
}

pub struct Handle {
    pub file: File,
}

impl Handle {
    pub fn finish(self) -> Result<()> {
        let _ = self.file.sync_all();
        // Re-read the partition table so the new partition shows up.
        unsafe { libc::ioctl(self.file.as_raw_fd(), BLKRRPART as _) };
        Ok(())
    }
}

pub fn open(info: &DriveInfo) -> Result<Handle> {
    let name = info.id.trim_start_matches("/dev/");
    let mut mps = disk_mounts(name, &mounts());
    // Unmount deepest mount points first.
    mps.sort_by_key(|m| std::cmp::Reverse(m.len()));
    for mp in mps {
        let c = CString::new(mp.clone()).map_err(|_| Error::Drive("bad mount point".into()))?;
        if unsafe { libc::umount2(c.as_ptr(), 0) } != 0 {
            let err = std::io::Error::last_os_error();
            return Err(Error::Drive(format!("can't unmount {mp}: {err} (close any programs using it)")));
        }
    }
    unsafe { libc::sync() };
    // O_EXCL on a block device fails if anything else (e.g. a mount) holds it.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_EXCL)
        .open(&info.id)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::EACCES) | Some(libc::EPERM) => Error::Drive("permission denied: russus must run as root".into()),
            Some(libc::EBUSY) => Error::Drive(format!("{} is busy (still mounted or in use)", info.id)),
            _ => Error::Drive(format!("can't open {}: {e}", info.id)),
        })?;
    Ok(Handle { file })
}

pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}
