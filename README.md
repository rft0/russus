# russus

Make bootable Windows installer USB drives — from **Windows, Linux and macOS** — in a small, Rufus-style window.

russus rebuilds the Windows ISO onto a FAT32 USB drive that boots on UEFI PCs. It does everything in its own Rust code (partition table, FAT32 file system, UDF reader, WIM splitter), so the result is the same on every OS and no system formatting tools are needed.

## Features

- Windows 10/11 installer ISOs → bootable UEFI USB (x64 and ARM64)
- `install.wim` larger than 4 GiB is split into `install.swm`, `install2.swm`, … automatically (native, no wimlib)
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
    unattend.rs       # autounattend.xml for the Windows 11 options
    writer.rs         # the pipeline: partition → format → copy/split → verify
    drive/            # per-OS: list drives, unmount/lock, open raw
  russus/             # the app
    gui/mod.rs        # shared controller (validation, progress text)
    gui/win32.rs      # Windows front end
    gui/gtk.rs        # Linux front end
    gui/appkit.rs     # macOS front end
    job.rs            # runs the write, or relaunches itself with admin rights
```

The window always runs as the normal user. When you click **START**, russus relaunches itself with admin rights (UAC on Windows, `pkexec` on Linux, the standard password prompt on macOS) in an internal helper mode that does the writing and reports progress back to the window.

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
cargo test -p russus-core --release --test e2e -- --nocapture
```

Unit tests: `cargo test --workspace`.

## Limitations (v0.1)

- UEFI boot only (no legacy BIOS / CSM)
- Solid-compressed `install.esd` files larger than 4 GiB can't be split
- UDF 2.5+ images with a metadata partition aren't supported (Microsoft ISOs use UDF 1.02)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
