# russus

Make bootable Windows installer USB drives — from **Windows, Linux and macOS** — in a small, Rufus-style window.

russus rebuilds the Windows ISO onto a USB drive that boots on UEFI and legacy BIOS PCs. It does everything in its own Rust code (partition table, FAT32 and exFAT file systems, UDF reader, WIM splitter), so the result is the same on every OS and no system formatting tools are needed.

## Features

- Windows 10/11 installer ISOs → bootable USB (x64 and ARM64)
- Boots on UEFI, and on legacy BIOS PCs with the MBR partition scheme
- `install.wim` larger than 4 GiB is split into `install.swm`, `install2.swm`, … automatically (native, no wimlib)
- Files over 4 GiB that can't be split (e.g. a solid-compressed `install.esd`) are written to exFAT with a small [UEFI:NTFS](https://github.com/pbatard/uefi-ntfs) boot partition
- Reads UDF 1.02 to 2.50 images, including UDF 2.5 metadata partitions
- MBR or GPT partition scheme
- Windows 11 options (via `autounattend.xml`):
  - remove the TPM 2.0 / Secure Boot / 4 GB RAM requirement
  - remove the online Microsoft account requirement
  - create a local account
  - skip the privacy questions
- Other bootable images (most Linux ISOs, `.img`) are written byte for byte
- Optional read-back verification
- Native GUI on each OS: **Win32** on Windows, **GTK 4** on Linux, **AppKit** on macOS
- Safety: only removable drives are listed by default, the system disk is never offered, and you confirm with the drive's name and size before anything is erased

## How it works

```
crates/
  russus-core/        # no GUI code
    udf.rs            # read-only UDF reader (Windows ISOs are UDF-only)
    partition.rs      # MBR / GPT writer
    blockio.rs        # sector-aligned write-back cache for raw devices
    wim.rs            # native WIM splitter
    exfat.rs          # exFAT writer (for files that can't be split)
    bios.rs           # legacy BIOS boot: GRUB in the MBR, starts Windows' bootmgr
    unattend.rs       # autounattend.xml for the Windows 11 options
    writer.rs         # the pipeline: partition → format → copy/split → verify
    drive/            # per-OS: list drives, unmount/lock, open raw
    assets/           # GRUB boot loader and UEFI:NTFS image (see below)
  russus/             # the app
    gui/mod.rs        # shared controller (validation, progress text)
    gui/win32.rs      # Windows front end
    gui/gtk.rs        # Linux front end
    gui/appkit.rs     # macOS front end
    job.rs            # runs the write, or relaunches itself with admin rights
```

The window always runs as the normal user. When you click **START**, russus relaunches itself with admin rights (UAC on Windows, `pkexec` on Linux, the standard password prompt on macOS) in an internal helper mode that does the writing and reports progress back to the window.

### Drive layouts

| Image | Partitions | Boots on |
|---|---|---|
| Everything fits FAT32, or `install.wim` can be split | one FAT32 partition | UEFI (Secure Boot works); also legacy BIOS with MBR |
| A file over 4 GiB that can't be split | exFAT + 1 MiB UEFI:NTFS partition | UEFI only, with Secure Boot turned off |

All three have been boot-tested in QEMU up to Windows Setup's edition list with a Windows 11 ISO: FAT32 on UEFI and on BIOS, and exFAT on UEFI.

## Building

Requires Rust (stable).

- **Windows:** `cargo build --release` (MSVC toolchain).
- **Linux:** install GTK 4 development files first, e.g. `sudo apt install build-essential pkg-config libgtk-4-dev`, then `cargo build --release`. Writing needs `pkexec` (polkit), which desktop distros include.
- **macOS:** `cargo build --release`.

The binary is `target/release/russus` (`russus.exe` on Windows).

## Testing without a USB drive

The end-to-end test writes a real ISO into a 16 GB sparse image file and verifies it:

```powershell
$env:RUSSUS_TEST_ISO = "C:\path\to\Win11.iso"
$env:RUSSUS_TEST_SCHEME = "mbr"        # or gpt
$env:RUSSUS_TEST_LAYOUT = "exfat"      # optional: force the exFAT layout
cargo test -p russus-core --release --test e2e -- --nocapture
```

Other checks:

- `cargo test --workspace` — unit tests
- `tests/make-udf-isos.ps1` + `tests/udf_images.rs` — reads UDF 1.02 and 2.50 images built with Windows' IMAPI2
- `tests/exfat_volume.rs` — writes an exFAT volume to check with Linux's `fsck.exfat`

## Limitations (v0.1)

- Drives that need exFAT boot on UEFI only, and need Secure Boot turned off: the exFAT driver UEFI:NTFS loads is GPLv3 and can't be Secure Boot signed. Windows' BIOS boot manager can't start Windows from exFAT.
- Legacy BIOS boot and exFAT need drives with 512-byte sectors (practically all USB drives).

## Third-party components

- `crates/russus-core/assets/grub/` — `boot.img` and `core.img` from [GRUB 2](https://www.gnu.org/software/grub/) (GPL-3.0-or-later), built from Ubuntu's GRUB packages by `build.sh` in that folder. Source: the GRUB release in `VERSION`.
- `crates/russus-core/assets/uefi-ntfs.img` — the UEFI:NTFS boot partition from [Rufus](https://github.com/pbatard/rufus) (UEFI:NTFS GPL-2.0-or-later, EfiFs drivers GPL-3.0, ntfs-3g drivers GPL-2.0-or-later). See `uefi-ntfs.txt` next to it.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
