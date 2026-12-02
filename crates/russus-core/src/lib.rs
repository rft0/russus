//! russus-core: everything needed to turn a Windows installer ISO into a
//! bootable UEFI USB drive, without calling any OS formatting tools.
//!
//! The pipeline is:
//! 1. [`image::inspect`] reads the ISO (UDF) and decides how to write it.
//! 2. [`drive::open`] unmounts/locks the target drive and opens it raw.
//! 3. [`writer::write_image`] partitions, formats FAT32, copies files and
//!    splits `install.wim` when it is larger than FAT32 allows.

pub mod bios;
pub mod blockio;
pub mod drive;
pub mod error;
pub mod exfat;
pub mod image;
pub mod partition;
pub mod udf;
pub mod unattend;
pub mod wim;
pub mod writer;

pub use error::{Error, Result};

/// Fill a buffer with cryptographically random bytes (GUIDs, disk signatures).
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system random source unavailable");
    b
}

/// Human readable byte size, e.g. "7.45 GiB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.2} {}", UNITS[u])
    }
}
