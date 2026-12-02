//! Legacy BIOS boot: GRUB in the MBR, chain-loading Windows' `bootmgr`.
//!
//! `boot.img` (446-byte stage) goes into the MBR's boot code area and
//! `core.img` into the free sectors right after the MBR, before the first
//! partition at 1 MiB. core.img's embedded config searches the drive for
//! `/bootmgr` and starts it. Both files come from GRUB 2 (GPL-3.0); see
//! `assets/grub/build.sh` for how they're built.

use std::io::{Read, Seek, SeekFrom, Write};

use crate::{Error, Result};

const BOOT_IMG: &[u8; 512] = include_bytes!("../assets/grub/boot.img");
const CORE_IMG: &[u8] = include_bytes!("../assets/grub/core.img");

/// Where in boot.img the "is the boot drive a hard disk?" check jumps over.
/// GRUB's own installer replaces that jump with NOPs for hard disks, to work
/// around BIOSes that pass a wrong drive number; USB drives boot as hard disks.
const DRIVE_CHECK: usize = 0x66;

/// Writes GRUB's boot code into the MBR (keeping the disk signature and
/// partition table) and core.img into sectors 1.. before `first_partition`.
pub fn install_grub<W: Read + Write + Seek>(w: &mut W, sector: u64, first_partition: u64) -> Result<()> {
    if sector != 512 {
        return Err(Error::Unsupported("legacy BIOS boot needs a drive with 512-byte sectors".into()));
    }
    // core.img is built for sector 1 onwards: its block list starts at sector 2.
    if sector + CORE_IMG.len() as u64 > first_partition {
        return Err(Error::Unsupported("not enough room before the first partition for the BIOS boot loader".into()));
    }
    let mut mbr = [0u8; 512];
    w.seek(SeekFrom::Start(0))?;
    w.read_exact(&mut mbr)?;
    mbr[..440].copy_from_slice(&BOOT_IMG[..440]);
    mbr[DRIVE_CHECK] = 0x90;
    mbr[DRIVE_CHECK + 1] = 0x90;
    w.seek(SeekFrom::Start(0))?;
    w.write_all(&mbr)?;

    let mut core = CORE_IMG.to_vec();
    core.resize(CORE_IMG.len().div_ceil(512) * 512, 0);
    w.seek(SeekFrom::Start(sector))?;
    w.write_all(&core)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn grub_assets_are_what_we_expect() {
        // boot.img loads core.img from sector 1 and has the drive-check jump.
        assert_eq!(u64::from_le_bytes(BOOT_IMG[0x5C..0x64].try_into().unwrap()), 1);
        assert_eq!(&BOOT_IMG[DRIVE_CHECK..DRIVE_CHECK + 2], &[0xEB, 0x05]);
        // core.img's first block list entry: rest of core.img from sector 2.
        let start = u64::from_le_bytes(CORE_IMG[500..508].try_into().unwrap());
        let len = u16::from_le_bytes(CORE_IMG[508..510].try_into().unwrap()) as usize;
        assert_eq!(start, 2);
        assert_eq!(len, CORE_IMG.len().div_ceil(512) - 1);
    }

    #[test]
    fn keeps_partition_table() {
        let mut disk = Cursor::new(vec![0u8; 1 << 20]);
        disk.get_mut()[446] = 0x80;
        disk.get_mut()[510] = 0x55;
        disk.get_mut()[511] = 0xAA;
        install_grub(&mut disk, 512, 1 << 20).unwrap();
        let d = disk.into_inner();
        assert_eq!(d[446], 0x80);
        assert_eq!(&d[510..512], &[0x55, 0xAA]);
        assert_eq!(&d[DRIVE_CHECK..DRIVE_CHECK + 2], &[0x90, 0x90]);
        assert_eq!(&d[512..512 + CORE_IMG.len()], CORE_IMG);
        assert!(install_grub(&mut Cursor::new(vec![0u8; 1 << 20]), 4096, 1 << 20).is_err());
    }
}
