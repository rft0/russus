//! Looks at an image file and decides how it should be written.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::udf::{Entry, ExtentReader, Udf};
use crate::unattend::Arch;
use crate::{wim, Result};

/// Largest file FAT32 can store.
pub const FAT32_MAX_FILE: u64 = 0xFFFF_FFFF;

#[derive(Clone, Debug)]
pub enum Kind {
    /// A Windows installer: rebuild it file by file.
    Windows(WindowsInfo),
    /// A hybrid ISO or disk image (most Linux ISOs): copy it byte for byte.
    Raw { hybrid: bool },
}

/// How the Windows installer files fit on the drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Everything fits on FAT32 as-is.
    Fat32,
    /// FAT32, with `install.wim` split into .swm parts.
    Fat32Split,
    /// A file of 4 GiB or more can't be split (e.g. a solid-compressed
    /// install.esd): exFAT plus a small UEFI:NTFS boot partition.
    /// Booting it needs Secure Boot turned off.
    ExFat { file: String },
}

#[derive(Clone, Debug)]
pub struct WindowsInfo {
    pub files: Vec<Entry>,
    /// `sources/install.wim` or `sources/install.esd`, as stored in the image.
    pub install_image: String,
    pub install_size: u64,
    pub arch: Arch,
    pub layout: Layout,
    /// Total bytes of all files.
    pub total_bytes: u64,
}

impl WindowsInfo {
    pub fn needs_split(&self) -> bool {
        self.layout == Layout::Fat32Split
    }
    pub fn needs_exfat(&self) -> bool {
        matches!(self.layout, Layout::ExFat { .. })
    }
}

#[derive(Clone, Debug)]
pub struct ImageInfo {
    pub path: PathBuf,
    pub size: u64,
    pub label: String,
    pub kind: Kind,
}

impl ImageInfo {
    pub fn summary(&self) -> String {
        match &self.kind {
            Kind::Windows(w) => format!(
                "Windows installer ({}), {} files, {}{}",
                match w.arch {
                    Arch::Amd64 => "x64",
                    Arch::Arm64 => "ARM64",
                    Arch::X86 => "x86",
                },
                w.files.iter().filter(|f| !f.is_dir).count(),
                crate::human_size(w.total_bytes),
                match &w.layout {
                    Layout::Fat32 => "",
                    Layout::Fat32Split => ", install.wim will be split",
                    Layout::ExFat { .. } => ", needs exFAT (Secure Boot off)",
                }
            ),
            Kind::Raw { hybrid: true } => format!("Bootable disk image, {} (written as-is)", crate::human_size(self.size)),
            Kind::Raw { hybrid: false } => {
                format!("Disk image, {} (written as-is; may not boot from USB)", crate::human_size(self.size))
            }
        }
    }
}

fn find<'a>(files: &'a [Entry], path: &str) -> Option<&'a Entry> {
    files.iter().find(|f| f.path.eq_ignore_ascii_case(path))
}

/// Builds a FAT volume label (max 11 chars, upper case, safe characters).
pub fn fat_label(s: &str) -> String {
    let l: String = s
        .chars()
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(11)
        .collect();
    if l.is_empty() {
        "WINSETUP".into()
    } else {
        l
    }
}

pub fn inspect(path: &Path) -> Result<ImageInfo> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut r = BufReader::with_capacity(64 * 1024, file);

    if let Ok(mut udf) = Udf::open(&mut r) {
        let label = fat_label(&udf.volume_id);
        let files = udf.walk()?;
        let install = find(&files, "sources/install.wim").or_else(|| find(&files, "sources/install.esd"));
        let has_boot_wim = find(&files, "sources/boot.wim").is_some();
        if let (Some(install), true) = (install, has_boot_wim) {
            let arch = if find(&files, "efi/boot/bootx64.efi").is_some() {
                Arch::Amd64
            } else if find(&files, "efi/boot/bootaa64.efi").is_some() {
                Arch::Arm64
            } else if find(&files, "efi/boot/bootia32.efi").is_some() {
                Arch::X86
            } else {
                return Err(crate::Error::Unsupported(
                    "this Windows image has no UEFI boot files; BIOS-only images aren't supported".into(),
                ));
            };
            let other_big = files.iter().find(|f| f.size > FAT32_MAX_FILE && f.path != install.path);
            let layout = if let Some(f) = other_big {
                Layout::ExFat { file: f.path.clone() }
            } else if install.size <= FAT32_MAX_FILE {
                Layout::Fat32
            } else if wim::can_split(&mut ExtentReader::for_entry(File::open(path)?, install)) {
                Layout::Fat32Split
            } else {
                Layout::ExFat { file: install.path.clone() }
            };
            let total_bytes = files.iter().map(|f| f.size).sum();
            return Ok(ImageInfo {
                path: path.to_path_buf(),
                size,
                label,
                kind: Kind::Windows(WindowsInfo {
                    install_image: install.path.clone(),
                    install_size: install.size,
                    arch,
                    layout,
                    total_bytes,
                    files,
                }),
            });
        }
    }

    // Not a Windows installer: check for a hybrid (USB-bootable) image.
    let mut sector = [0u8; 512];
    r.seek(SeekFrom::Start(0))?;
    let has_mbr = r.read_exact(&mut sector).is_ok() && sector[510] == 0x55 && sector[511] == 0xAA;
    let mut label = String::new();
    let mut pvd = [0u8; 2048];
    if r.seek(SeekFrom::Start(16 * 2048)).is_ok() && r.read_exact(&mut pvd).is_ok() && &pvd[1..6] == b"CD001" {
        label = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
    }
    Ok(ImageInfo { path: path.to_path_buf(), size, label, kind: Kind::Raw { hybrid: has_mbr } })
}
