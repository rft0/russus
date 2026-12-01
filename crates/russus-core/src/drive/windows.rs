//! Windows: `\\.\PhysicalDriveN`, volume locking via DeviceIoControl.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::{io, ptr, thread, time::Duration};

use super::DriveInfo;
use crate::{Error, Result};

type Handle_ = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn DeviceIoControl(
        h: Handle_,
        code: u32,
        inbuf: *const c_void,
        insize: u32,
        outbuf: *mut c_void,
        outsize: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn FindFirstVolumeW(name: *mut u16, len: u32) -> Handle_;
    fn FindNextVolumeW(h: Handle_, name: *mut u16, len: u32) -> i32;
    fn FindVolumeClose(h: Handle_) -> i32;
    fn GetVolumePathNamesForVolumeNameW(vol: *const u16, names: *mut u16, len: u32, ret: *mut u32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
}

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;

const BUS_USB: i32 = 7;
const BUS_SD: i32 = 12;
const BUS_MMC: i32 = 13;

const SHARE_RW: u32 = 0x1 | 0x2;
const INVALID_HANDLE: Handle_ = -1isize as Handle_;

fn ioctl(f: &File, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
    let mut n = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as Handle_,
            code,
            if input.is_empty() { ptr::null() } else { input.as_ptr() as *const c_void },
            input.len() as u32,
            if out.is_empty() { ptr::null_mut() } else { out.as_mut_ptr() as *mut c_void },
            out.len() as u32,
            &mut n,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

fn u32at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Opens a device for queries only (no admin rights needed).
fn open_query(path: &str) -> io::Result<File> {
    OpenOptions::new().access_mode(0).share_mode(SHARE_RW).open(path)
}

fn c_string_at(b: &[u8], off: usize) -> String {
    if off == 0 || off >= b.len() {
        return String::new();
    }
    let end = b[off..].iter().position(|&c| c == 0).map(|p| off + p).unwrap_or(b.len());
    String::from_utf8_lossy(&b[off..end]).trim().to_string()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(b: &[u16]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..end])
}

/// Disk numbers a volume lives on.
fn volume_disks(f: &File) -> Vec<u32> {
    let mut out = vec![0u8; 1024];
    match ioctl(f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut out) {
        Ok(_) => {
            let n = u32at(&out, 0) as usize;
            (0..n.min(40)).map(|i| u32at(&out, 8 + i * 24)).collect()
        }
        Err(_) => Vec::new(),
    }
}

struct Volume {
    guid_path: String, // \\?\Volume{...}  (no trailing backslash)
    letters: Vec<String>,
    disks: Vec<u32>,
}

fn volumes() -> Vec<Volume> {
    let mut out = Vec::new();
    let mut name = [0u16; 260];
    let h = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if h == INVALID_HANDLE {
        return out;
    }
    loop {
        let with_slash = from_wide(&name);
        let guid_path = with_slash.trim_end_matches('\\').to_string();
        let mut paths = [0u16; 1024];
        let mut ret = 0u32;
        let mut letters = Vec::new();
        let w = wide(&with_slash);
        if unsafe { GetVolumePathNamesForVolumeNameW(w.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut ret) } != 0 {
            for p in paths.split(|&c| c == 0).take_while(|p| !p.is_empty()) {
                letters.push(String::from_utf16_lossy(p).trim_end_matches('\\').to_string());
            }
        }
        let disks = open_query(&guid_path).map(|f| volume_disks(&f)).unwrap_or_default();
        out.push(Volume { guid_path, letters, disks });
        if unsafe { FindNextVolumeW(h, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(h) };
    out
}

fn system_disks() -> Vec<u32> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    open_query(&format!(r"\\.\{}", drive.trim_end_matches('\\'))).map(|f| volume_disks(&f)).unwrap_or_default()
}

pub fn list() -> Result<Vec<DriveInfo>> {
    let vols = volumes();
    let sys = system_disks();
    let mut out = Vec::new();
    for n in 0..64u32 {
        let id = format!(r"\\.\PhysicalDrive{n}");
        let Ok(f) = open_query(&id) else { continue };

        let mut geo = vec![0u8; 256];
        if ioctl(&f, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut geo).is_err() {
            continue; // no media (e.g. empty card reader)
        }
        let sector_size = u32at(&geo, 20).max(512);
        let size = u64::from_le_bytes(geo[24..32].try_into().unwrap());
        if size == 0 {
            continue;
        }

        // STORAGE_PROPERTY_QUERY { StorageDeviceProperty, PropertyStandardQuery }
        let query = [0u8; 12];
        let mut desc = vec![0u8; 1024];
        let (mut model, mut removable) = (String::new(), false);
        if ioctl(&f, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut desc).is_ok() {
            let vendor = c_string_at(&desc, u32at(&desc, 12) as usize);
            let product = c_string_at(&desc, u32at(&desc, 16) as usize);
            model = format!("{vendor} {product}").trim().to_string();
            let bus = u32at(&desc, 28) as i32;
            removable = desc[10] != 0 || matches!(bus, BUS_USB | BUS_SD | BUS_MMC);
        }
        if model.is_empty() {
            model = format!("Disk {n}");
        }
        let mut mounts: Vec<String> =
            vols.iter().filter(|v| v.disks.contains(&n)).flat_map(|v| v.letters.iter().cloned()).collect();
        mounts.sort();
        out.push(DriveInfo { id, model, size, sector_size, removable, system: sys.contains(&n), mounts });
    }
    Ok(out)
}

pub struct Handle {
    pub file: File,
    /// Locked + dismounted volumes; kept open until we're done.
    locked: Vec<File>,
}

impl Handle {
    pub fn finish(self) -> Result<()> {
        let _ = self.file.sync_all();
        drop(self.locked);
        // Ask Windows to re-read the new partition table and mount it.
        let _ = ioctl(&self.file, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        Ok(())
    }
}

pub fn open(info: &DriveInfo) -> Result<Handle> {
    let n: u32 = info
        .id
        .trim_start_matches(r"\\.\PhysicalDrive")
        .parse()
        .map_err(|_| Error::Drive(format!("bad drive id {}", info.id)))?;

    // Lock and dismount every volume on the disk, otherwise Windows blocks raw writes.
    let mut locked = Vec::new();
    for v in volumes().into_iter().filter(|v| v.disks.contains(&n)) {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(SHARE_RW)
            .open(&v.guid_path)
            .map_err(|e| Error::Drive(format!("can't open volume {}: {e}", v.letters.join(", "))))?;
        let mut ok = false;
        for _ in 0..20 {
            if ioctl(&f, FSCTL_LOCK_VOLUME, &[], &mut []).is_ok() {
                ok = true;
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        if !ok {
            return Err(Error::Drive(format!(
                "volume {} is in use; close any programs or windows using it and try again",
                if v.letters.is_empty() { v.guid_path.clone() } else { v.letters.join(", ") }
            )));
        }
        ioctl(&f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])
            .map_err(|e| Error::Drive(format!("can't dismount volume: {e}")))?;
        locked.push(f);
    }

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(SHARE_RW)
        .open(&info.id)
        .map_err(|e| match e.raw_os_error() {
            Some(5) => Error::Drive("access denied: run russus as Administrator".into()),
            _ => Error::Drive(format!("can't open {}: {e}", info.id)),
        })?;
    Ok(Handle { file, locked })
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}
