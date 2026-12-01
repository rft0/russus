//! macOS: `diskutil` for discovery and unmounting, `/dev/rdiskN` for raw I/O.

use std::fs::{File, OpenOptions};
use std::process::Command;

use plist::Value;

use super::DriveInfo;
use crate::{Error, Result};

fn diskutil_plist(args: &[&str]) -> Result<Value> {
    let out = Command::new("/usr/sbin/diskutil")
        .args(args)
        .output()
        .map_err(|e| Error::Drive(format!("can't run diskutil: {e}")))?;
    if !out.status.success() {
        return Err(Error::Drive(format!("diskutil {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr))));
    }
    Value::from_reader_xml(&out.stdout[..]).map_err(|e| Error::Drive(format!("bad diskutil output: {e}")))
}

fn get_str(d: &plist::Dictionary, k: &str) -> String {
    d.get(k).and_then(|v| v.as_string()).unwrap_or_default().to_string()
}
fn get_u64(d: &plist::Dictionary, k: &str) -> u64 {
    d.get(k).and_then(|v| v.as_unsigned_integer()).unwrap_or(0)
}
fn get_bool(d: &plist::Dictionary, k: &str) -> bool {
    d.get(k).and_then(|v| v.as_boolean()).unwrap_or(false)
}

pub fn list() -> Result<Vec<DriveInfo>> {
    let all = diskutil_plist(&["list", "-plist", "physical"])?;
    let all = all.as_dictionary().ok_or_else(|| Error::Drive("bad diskutil list output".into()))?;
    let disks: Vec<String> = all
        .get("WholeDisks")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_string().map(String::from)).collect())
        .unwrap_or_default();

    // Mount points per whole disk.
    let mut mounts_of = std::collections::HashMap::<String, Vec<String>>::new();
    if let Some(parts) = all.get("AllDisksAndPartitions").and_then(|v| v.as_array()) {
        for d in parts.iter().filter_map(|v| v.as_dictionary()) {
            let id = get_str(d, "DeviceIdentifier");
            let mut mps = Vec::new();
            let mp = get_str(d, "MountPoint");
            if !mp.is_empty() {
                mps.push(mp);
            }
            for key in ["Partitions", "APFSVolumes"] {
                if let Some(ps) = d.get(key).and_then(|v| v.as_array()) {
                    for p in ps.iter().filter_map(|v| v.as_dictionary()) {
                        let mp = get_str(p, "MountPoint");
                        if !mp.is_empty() {
                            mps.push(mp);
                        }
                    }
                }
            }
            mounts_of.insert(id, mps);
        }
    }

    let mut out = Vec::new();
    for disk in disks {
        let Ok(info) = diskutil_plist(&["info", "-plist", &disk]) else { continue };
        let Some(d) = info.as_dictionary() else { continue };
        let size = get_u64(d, "TotalSize").max(get_u64(d, "Size"));
        if size == 0 {
            continue;
        }
        let internal = get_bool(d, "Internal");
        let protocol = get_str(d, "BusProtocol");
        let removable = !internal
            || get_bool(d, "Removable")
            || get_bool(d, "RemovableMedia")
            || protocol == "USB"
            || protocol == "Secure Digital";
        let mounts = mounts_of.remove(&disk).unwrap_or_default();
        let system = mounts.iter().any(|m| m == "/" || m.starts_with("/System/Volumes"));
        let mut model = get_str(d, "MediaName");
        if model.is_empty() {
            model = disk.clone();
        }
        out.push(DriveInfo {
            id: format!("/dev/{disk}"),
            model,
            size,
            sector_size: (get_u64(d, "DeviceBlockSize") as u32).max(512),
            removable,
            system,
            mounts,
        });
    }
    Ok(out)
}

pub struct Handle {
    pub file: File,
    disk: String,
}

impl Handle {
    pub fn finish(self) -> Result<()> {
        let _ = self.file.sync_all();
        drop(self.file);
        let _ = Command::new("/usr/sbin/diskutil").args(["mountDisk", &self.disk]).output();
        Ok(())
    }
}

pub fn open(info: &DriveInfo) -> Result<Handle> {
    let out = Command::new("/usr/sbin/diskutil")
        .args(["unmountDisk", "force", &info.id])
        .output()
        .map_err(|e| Error::Drive(format!("can't run diskutil: {e}")))?;
    if !out.status.success() {
        return Err(Error::Drive(format!("can't unmount {}: {}", info.id, String::from_utf8_lossy(&out.stderr).trim())));
    }
    // The raw ("r") device bypasses the buffer cache and is much faster.
    let raw = info.id.replacen("/dev/disk", "/dev/rdisk", 1);
    let file = OpenOptions::new().read(true).write(true).open(&raw).map_err(|e| match e.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => Error::Drive("permission denied: russus must run as root".into()),
        _ => Error::Drive(format!("can't open {raw}: {e}")),
    })?;
    Ok(Handle { file, disk: info.id.clone() })
}

pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}
