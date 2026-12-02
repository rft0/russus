//! End-to-end test against a real ISO, written into an image file instead of
//! a USB drive. Skipped unless RUSSUS_TEST_ISO is set:
//!
//!   $env:RUSSUS_TEST_ISO = "C:\path\to\Win11.iso"
//!   $env:RUSSUS_TEST_OUT = "D:\scratch\russus-test.img"   # optional
//!   cargo test -p russus-core --release --test e2e -- --nocapture

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Instant;

use russus_core::blockio::{BlockCache, ImageFile, Slice};
use russus_core::image::{self, Kind, Layout};
use russus_core::partition::Scheme;
use russus_core::unattend::Tweaks;
use russus_core::writer::{self, Event, Options};

#[test]
fn write_iso_to_image_file() {
    let Ok(iso) = std::env::var("RUSSUS_TEST_ISO") else {
        eprintln!("RUSSUS_TEST_ISO not set, skipping");
        return;
    };
    let out: PathBuf = std::env::var("RUSSUS_TEST_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("russus-e2e.img"));
    let scheme: Scheme = std::env::var("RUSSUS_TEST_SCHEME").unwrap_or("gpt".into()).parse().unwrap();

    let mut info = image::inspect(iso.as_ref()).expect("inspect");
    let force_exfat = std::env::var("RUSSUS_TEST_LAYOUT").as_deref() == Ok("exfat");
    if force_exfat {
        if let Kind::Windows(w) = &mut info.kind {
            w.layout = Layout::ExFat { file: w.install_image.clone() };
        }
    }
    println!("{}", info.summary());
    let size = 16u64 << 30;
    let mut dev = ImageFile::create(&out, size).expect("create image");
    let opts = Options {
        scheme,
        label: None,
        tweaks: Tweaks { bypass_requirements: true, bypass_online_account: true, ..Default::default() },
        verify: true,
    };
    let t = Instant::now();
    let mut last = String::new();
    writer::write_image(&mut dev, &info, &opts, &mut |e| {
        match e {
            Event::Stage(s) => println!("[{:>6.1}s] {}", t.elapsed().as_secs_f64(), s.label()),
            Event::Log(m) => println!("[{:>6.1}s]   {m}", t.elapsed().as_secs_f64()),
            Event::Progress { done, total } if total > 0 => {
                let p = format!("{}%", done * 100 / total);
                if p != last && done * 100 / total % 10 == 0 {
                    println!("           {p}");
                    last = p;
                }
            }
            _ => {}
        }
        true
    })
    .expect("write");
    println!("finished in {:.1}s", t.elapsed().as_secs_f64());

    if force_exfat {
        // Checked separately with fsck.exfat and by booting it.
        return;
    }
    // Independently re-open the result: partition table + FAT32 contents.
    let dev = ImageFile::open(&out).unwrap();
    let mut cache = BlockCache::new(dev);
    let mut mbr = [0u8; 512];
    cache.seek(SeekFrom::Start(0)).unwrap();
    cache.read_exact(&mut mbr).unwrap();
    assert_eq!(&mbr[510..], &[0x55, 0xAA]);
    let start = 1u64 << 20;
    let len = match scheme {
        Scheme::Mbr => u32::from_le_bytes(mbr[458..462].try_into().unwrap()) as u64 * 512,
        Scheme::Gpt => {
            let mut hdr = [0u8; 512];
            cache.seek(SeekFrom::Start(512)).unwrap();
            cache.read_exact(&mut hdr).unwrap();
            assert_eq!(&hdr[..8], b"EFI PART");
            let mut ent = [0u8; 128];
            cache.seek(SeekFrom::Start(1024)).unwrap();
            cache.read_exact(&mut ent).unwrap();
            let first = u64::from_le_bytes(ent[32..40].try_into().unwrap());
            let last = u64::from_le_bytes(ent[40..48].try_into().unwrap());
            assert_eq!(first * 512, start);
            (last - first + 1) * 512
        }
    };
    let fs = fatfs::FileSystem::new(Slice::new(&mut cache, start, len), fatfs::FsOptions::new()).unwrap();
    assert_eq!(fs.fat_type(), fatfs::FatType::Fat32);
    let root = fs.root_dir();
    let Kind::Windows(w) = &info.kind else { panic!("not a Windows image") };
    for e in w.files.iter().filter(|e| !e.is_dir && e.path != w.install_image) {
        let f = root.open_file(&e.path).unwrap_or_else(|_| panic!("missing {}", e.path));
        drop(f);
    }
    assert!(root.open_file("autounattend.xml").is_ok());
    assert!(root.open_file("efi/boot/bootx64.efi").is_ok() || root.open_file("efi/boot/bootaa64.efi").is_ok());
    if w.needs_split() {
        let mut parts = Vec::new();
        for e in root.open_dir("sources").unwrap().iter() {
            let e = e.unwrap();
            if e.file_name().to_ascii_lowercase().ends_with(".swm") {
                parts.push((e.file_name(), e.len()));
            }
        }
        parts.sort();
        println!("split parts: {parts:?}");
        assert!(parts.len() >= 2);
        assert!(parts.iter().all(|(_, l)| *l < 4 << 30));

        // Optionally extract the parts so DISM can check them.
        if let Ok(dir) = std::env::var("RUSSUS_TEST_EXTRACT") {
            std::fs::create_dir_all(&dir).unwrap();
            for (name, _) in &parts {
                let mut src = root.open_file(&format!("sources/{name}")).unwrap();
                let mut dst = std::fs::File::create(PathBuf::from(&dir).join(name)).unwrap();
                std::io::copy(&mut src, &mut dst).unwrap();
            }
            println!("extracted parts to {dir}");
        }
    }
}
