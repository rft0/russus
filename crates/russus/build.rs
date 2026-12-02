//! Generates the app icon from `assets/icon.txt` (16x16 pixel art) and, on
//! Windows, embeds it plus the application manifest into the executable.
//!
//! Outputs in OUT_DIR:
//! - `icon-<size>.png` (16-1024); 256 is used at runtime by the GTK and
//!   AppKit front ends, the rest by the release workflow for the macOS .icns
//! - `russus.ico`    Windows icon with nearest-neighbour scaled sizes

use std::fs;
use std::path::{Path, PathBuf};

const PALETTE: &[(char, [u8; 4])] = &[
    ('k', [0x16, 0x18, 0x1C, 0xFF]),
    ('g', [0xCD, 0xD1, 0xD6, 0xFF]),
    ('G', [0x97, 0x9D, 0xA4, 0xFF]),
    ('h', [0x4A, 0x4F, 0x57, 0xFF]),
    ('b', [0x2B, 0x2F, 0x36, 0xFF]),
    ('B', [0x3B, 0x41, 0x4A, 0xFF]),
    ('y', [0xF5, 0xA5, 0x24, 0xFF]),
];

/// Sizes in the .ico. Non-multiples of 16 (20, 24, 40) are for 125%/150%/250%
/// display scaling, so Windows never has to blur the pixel art by resampling.
const ICO_SIZES: &[u32] = &[16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

type Image = Vec<[u8; 4]>; // RGBA, row-major, square

fn load_pixels(path: &Path) -> Image {
    let text = fs::read_to_string(path).expect("read assets/icon.txt");
    let rows: Vec<&str> = text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).collect();
    assert_eq!(rows.len(), 16, "icon.txt must have 16 pixel rows");
    let mut px = Vec::with_capacity(256);
    for row in rows {
        let row: Vec<char> = row.trim().chars().collect();
        assert_eq!(row.len(), 16, "each icon.txt row must be 16 pixels");
        for c in row {
            px.push(PALETTE.iter().find(|(k, _)| *k == c).map(|(_, v)| *v).unwrap_or([0; 4]));
        }
    }
    px
}

/// Nearest-neighbour scale of the 16x16 source to `size`x`size`.
fn scale(src: &Image, size: u32) -> Image {
    let mut out = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let sx = (x * 16 / size) as usize;
            let sy = (y * 16 / size) as usize;
            out.push(src[sy * 16 + sx]);
        }
    }
    out
}

/// Minimal PNG encoder (RGBA8, stored deflate blocks; the files are tiny).
fn png(img: &Image, size: u32) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32fast::hash(&c).to_be_bytes());
    }
    let mut raw = Vec::new();
    for y in 0..size as usize {
        raw.push(0); // filter: none
        for p in &img[y * size as usize..(y + 1) * size as usize] {
            raw.extend_from_slice(p);
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i == blocks.len() - 1));
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// 32-bit BMP icon image (BITMAPINFOHEADER + BGRA bottom-up + AND mask).
fn ico_bmp(img: &Image, size: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mask_row = (size.div_ceil(32) * 4) as usize;
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // XOR + AND
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    for y in (0..size as usize).rev() {
        for p in &img[y * size as usize..(y + 1) * size as usize] {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    for y in (0..size as usize).rev() {
        let mut row = vec![0u8; mask_row];
        for x in 0..size as usize {
            if img[y * size as usize + x][3] == 0 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

fn ico(src: &Image) -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
        .iter()
        .map(|&s| {
            let img = scale(src, s);
            // 256 px is stored as PNG (standard since Vista); the rest as BMP.
            (s, if s == 256 { png(&img, s) } else { ico_bmp(&img, s) })
        })
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, data) in &images {
        let d = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[d, d, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        out.extend_from_slice(data);
    }
    out
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let icon_src = manifest_dir.join("assets/icon.txt");
    let manifest = manifest_dir.join("assets/russus.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", icon_src.display());
    println!("cargo:rerun-if-changed={}", manifest.display());

    let px = load_pixels(&icon_src);
    // icon-256.png is embedded by the GTK and AppKit front ends; the full set
    // (16-1024) is used by the release workflow to build the macOS .icns.
    for size in [16, 32, 64, 128, 256, 512, 1024] {
        fs::write(out_dir.join(format!("icon-{size}.png")), png(&scale(&px, size), size)).unwrap();
    }

    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let ico_path = out_dir.join("russus.ico");
        fs::write(&ico_path, ico(&px)).unwrap();
        // Icon id 1 is what the window class loads; 24 = RT_MANIFEST.
        let rc = format!(
            "1 ICON \"{}\"\n1 24 \"{}\"\n",
            ico_path.display().to_string().replace('\\', "\\\\"),
            manifest.display().to_string().replace('\\', "\\\\")
        );
        let rc_path = out_dir.join("russus.rc");
        fs::write(&rc_path, rc).unwrap();
        embed_resource::compile(&rc_path, embed_resource::NONE).manifest_required().unwrap();
    }
}
