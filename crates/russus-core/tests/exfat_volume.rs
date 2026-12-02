//! Writes a small exFAT volume image so it can be checked with Linux's
//! fsck.exfat (exfatprogs). Skipped unless RUSSUS_EXFAT_OUT is set:
//!
//!   RUSSUS_EXFAT_OUT=/tmp/test.exfat cargo test -p russus-core --test exfat_volume
//!   fsck.exfat -n -v /tmp/test.exfat

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};

use russus_core::exfat::{Item, Layout};

#[test]
fn write_exfat_volume_for_fsck() {
    let Ok(out) = std::env::var("RUSSUS_EXFAT_OUT") else {
        eprintln!("RUSSUS_EXFAT_OUT not set, skipping");
        return;
    };
    let mut items = vec![
        Item { path: "sources".into(), is_dir: true, size: 0 },
        Item { path: "sources/install.esd".into(), is_dir: false, size: 50_000_123 },
        Item { path: "efi".into(), is_dir: true, size: 0 },
        Item { path: "efi/boot".into(), is_dir: true, size: 0 },
        Item { path: "efi/boot/bootx64.efi".into(), is_dir: false, size: 70_000 },
        Item { path: "Ünïcödé dir".into(), is_dir: true, size: 0 },
        Item { path: "Ünïcödé dir/日本語 with a rather long file name to need several entries.txt".into(), is_dir: false, size: 12 },
        Item { path: "empty.txt".into(), is_dir: false, size: 0 },
        Item { path: "many".into(), is_dir: true, size: 0 },
    ];
    for i in 0..300 {
        items.push(Item { path: format!("many/file_with_a_longish_name_{i}.txt"), is_dir: false, size: 100 + i });
    }

    let size = 200u64 << 20;
    let layout = Layout::build(&items, size, 512, 2048, "RUSSUS").unwrap();
    let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&out).unwrap();
    f.set_len(size).unwrap();
    layout.write_metadata(&mut f).unwrap();
    for (i, it) in items.iter().enumerate() {
        if let Some(off) = layout.data_offset(i) {
            f.seek(SeekFrom::Start(off)).unwrap();
            let byte = (i % 251) as u8;
            f.write_all(&vec![byte; it.size as usize]).unwrap();
        }
    }
    println!("wrote {out}");
}
