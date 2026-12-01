//! The write pipeline: partition, format, copy, split, verify.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{Duration, Instant};

use crate::blockio::{BlockCache, RawDevice, Slice};
use crate::image::{fat_label, ImageInfo, Kind, WindowsInfo};
use crate::partition::{self, Scheme};
use crate::udf::ExtentReader;
use crate::unattend::{self, Tweaks};
use crate::wim;
use crate::{human_size, Error, Result};

const CHUNK: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Preparing,
    Partitioning,
    Formatting,
    Copying,
    Writing,
    Finalizing,
    Verifying,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Preparing => "Preparing",
            Stage::Partitioning => "Partitioning",
            Stage::Formatting => "Formatting FAT32",
            Stage::Copying => "Copying files",
            Stage::Writing => "Writing image",
            Stage::Finalizing => "Flushing to drive",
            Stage::Verifying => "Verifying",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Stage::Preparing => "preparing",
            Stage::Partitioning => "partitioning",
            Stage::Formatting => "formatting",
            Stage::Copying => "copying",
            Stage::Writing => "writing",
            Stage::Finalizing => "finalizing",
            Stage::Verifying => "verifying",
        }
    }

    pub fn from_id(s: &str) -> Option<Stage> {
        [
            Stage::Preparing,
            Stage::Partitioning,
            Stage::Formatting,
            Stage::Copying,
            Stage::Writing,
            Stage::Finalizing,
            Stage::Verifying,
        ]
        .into_iter()
        .find(|st| st.id() == s)
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Stage(Stage),
    Progress { done: u64, total: u64 },
    Log(String),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub scheme: Scheme,
    /// Volume label; defaults to the image's label.
    pub label: Option<String>,
    pub tweaks: Tweaks,
    pub verify: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { scheme: Scheme::Mbr, label: None, tweaks: Tweaks::default(), verify: false }
    }
}

/// Throttles progress events and turns "cancel" into an error.
struct Reporter<'a> {
    cb: &'a mut dyn FnMut(Event) -> bool,
    done: u64,
    total: u64,
    last: Instant,
}

impl<'a> Reporter<'a> {
    fn send(&mut self, e: Event) -> Result<()> {
        if (self.cb)(e) {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    fn stage(&mut self, s: Stage, total: u64) -> Result<()> {
        self.done = 0;
        self.total = total;
        self.send(Event::Stage(s))?;
        self.send(Event::Progress { done: 0, total })
    }

    fn log(&mut self, msg: impl Into<String>) -> Result<()> {
        self.send(Event::Log(msg.into()))
    }

    fn add(&mut self, n: u64) -> Result<()> {
        self.done = (self.done + n).min(self.total);
        if self.last.elapsed() >= Duration::from_millis(100) || self.done == self.total {
            self.last = Instant::now();
            let (done, total) = (self.done, self.total);
            self.send(Event::Progress { done, total })?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.done = self.total;
        let (done, total) = (self.done, self.total);
        self.send(Event::Progress { done, total })
    }
}

/// Writes `image` to `dev`. `cb` receives progress and returns `false` to cancel.
pub fn write_image(dev: &mut dyn RawDevice, image: &ImageInfo, opts: &Options, cb: &mut dyn FnMut(Event) -> bool) -> Result<()> {
    let mut rep = Reporter { cb, done: 0, total: 0, last: Instant::now() };
    rep.stage(Stage::Preparing, 0)?;
    match &image.kind {
        Kind::Windows(w) => write_windows(dev, image, w, opts, &mut rep),
        Kind::Raw { .. } => write_raw(dev, image, opts, &mut rep),
    }
}

fn zero_range(w: &mut (impl Write + Seek + ?Sized),start: u64, len: u64) -> Result<()> {
    let zeros = vec![0u8; CHUNK];
    w.seek(SeekFrom::Start(start))?;
    let mut left = len;
    while left > 0 {
        let n = left.min(CHUNK as u64) as usize;
        w.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    Ok(())
}

fn split_path(p: &str) -> (&str, &str) {
    match p.rfind('/') {
        Some(i) => (&p[..i], &p[i + 1..]),
        None => ("", p),
    }
}

fn write_windows(dev: &mut dyn RawDevice, image: &ImageInfo, w: &WindowsInfo, opts: &Options, rep: &mut Reporter) -> Result<()> {
    let size = dev.size();
    let sector = dev.sector_size() as u64;
    let need = w.total_bytes + w.total_bytes / 50 + (64 << 20);
    if need > size {
        return Err(Error::Unsupported(format!(
            "drive is too small: this image needs about {}, the drive has {}",
            human_size(need),
            human_size(size)
        )));
    }
    let label = fat_label(opts.label.as_deref().unwrap_or(&image.label));

    // 1. Wipe old signatures and write the partition table.
    rep.stage(Stage::Partitioning, 0)?;
    let layout = partition::plan(opts.scheme, size, sector)?;
    let mut cache = BlockCache::new(dev);
    zero_range(&mut cache, 0, partition::ALIGN)?;
    zero_range(&mut cache, (size / sector * sector) - partition::ALIGN, partition::ALIGN)?;
    zero_range(&mut cache, layout.start, partition::ALIGN)?;
    match opts.scheme {
        Scheme::Mbr => partition::write_mbr(&mut cache, layout, sector)?,
        Scheme::Gpt => partition::write_gpt(&mut cache, layout, sector, size, &label)?,
    }
    rep.log(format!("{} partition table, FAT32 partition of {}", opts.scheme, human_size(layout.len)))?;

    // 2. Format.
    rep.stage(Stage::Formatting, 0)?;
    let mut label11 = [b' '; 11];
    label11[..label.len()].copy_from_slice(label.as_bytes());
    fatfs::format_volume(
        Slice::new(&mut cache, layout.start, layout.len),
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_sector(sector as u16)
            .volume_label(label11),
    )?;

    // 3. Copy files.
    rep.stage(Stage::Copying, w.total_bytes)?;
    let mut split_report = None;
    {
        let fs = fatfs::FileSystem::new(Slice::new(&mut cache, layout.start, layout.len), fatfs::FsOptions::new())?;
        let root = fs.root_dir();
        let mut buf = vec![0u8; CHUNK];
        for e in &w.files {
            if e.is_dir {
                root.create_dir(&e.path)?;
                continue;
            }
            let src = ExtentReader::for_entry(File::open(&image.path)?, e);
            if e.path == w.install_image && w.needs_split {
                let (dir, name) = split_path(&e.path);
                let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string();
                rep.log(format!("{} is {}, splitting it for FAT32", e.path, human_size(e.size)))?;
                let mut src = src;
                let report = wim::split(
                    &mut src,
                    wim::DEFAULT_PART_SIZE,
                    |n| {
                        let mut f = root.create_file(&format!("{dir}/{}", wim::part_name(&stem, n)))?;
                        f.truncate()?;
                        Ok(f)
                    },
                    &mut |n| rep.add(n).is_ok(),
                )?;
                rep.log(format!("split into {} parts", report.parts))?;
                split_report = Some((dir.to_string(), stem, report));
                continue;
            }
            let mut f = root.create_file(&e.path)?;
            f.truncate()?;
            let mut src = src;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n])?;
                rep.add(n as u64)?;
            }
            f.flush()?;
        }
        if let Some(xml) = unattend::build(&opts.tweaks, w.arch) {
            let mut f = root.create_file("autounattend.xml")?;
            f.truncate()?;
            f.write_all(xml.as_bytes())?;
            f.flush()?;
            rep.log("added autounattend.xml with the selected Windows tweaks")?;
        }
        drop(root);
        fs.unmount()?;
    }
    rep.finish()?;

    // 4. Flush everything to the hardware.
    rep.stage(Stage::Finalizing, 0)?;
    cache.sync()?;

    // 5. Optionally read everything back.
    if opts.verify {
        rep.stage(Stage::Verifying, w.total_bytes)?;
        cache.flush_and_clear()?;
        let fs = fatfs::FileSystem::new(Slice::new(&mut cache, layout.start, layout.len), fatfs::FsOptions::new())?;
        let root = fs.root_dir();
        let mut a = vec![0u8; 1 << 20];
        let mut b = vec![0u8; 1 << 20];
        for e in w.files.iter().filter(|e| !e.is_dir) {
            let mut src = ExtentReader::for_entry(File::open(&image.path)?, e);
            if e.path == w.install_image && w.needs_split {
                let (dir, stem, report) = split_report.as_ref().unwrap();
                for (i, &psize) in report.part_sizes.iter().enumerate() {
                    let part = i as u16 + 1;
                    let mut f = root.open_file(&format!("{dir}/{}", wim::part_name(stem, part)))?;
                    wim::check_part(&mut f, part, report.parts, psize)?;
                    for m in report.moved.iter().filter(|m| m.part == part) {
                        f.seek(SeekFrom::Start(m.dst_offset))?;
                        src.seek(SeekFrom::Start(m.src_offset))?;
                        let mut left = m.len;
                        while left > 0 {
                            let n = left.min(a.len() as u64) as usize;
                            f.read_exact(&mut a[..n])?;
                            src.read_exact(&mut b[..n])?;
                            if a[..n] != b[..n] {
                                return Err(Error::Verify(format!("{} part {part} differs", e.path)));
                            }
                            left -= n as u64;
                            rep.add(n as u64)?;
                        }
                    }
                }
                continue;
            }
            let mut f = root.open_file(&e.path)?;
            let mut left = e.size;
            while left > 0 {
                let n = left.min(a.len() as u64) as usize;
                f.read_exact(&mut a[..n]).map_err(|_| Error::Verify(format!("{} is truncated", e.path)))?;
                src.read_exact(&mut b[..n])?;
                if a[..n] != b[..n] {
                    return Err(Error::Verify(format!("{} differs from the image", e.path)));
                }
                left -= n as u64;
                rep.add(n as u64)?;
            }
        }
        rep.finish()?;
    }
    rep.log("done")?;
    Ok(())
}

fn write_raw(dev: &mut dyn RawDevice, image: &ImageInfo, opts: &Options, rep: &mut Reporter) -> Result<()> {
    let size = dev.size();
    let sector = dev.sector_size() as usize;
    if image.size > size {
        return Err(Error::Unsupported(format!(
            "drive is too small: the image is {}, the drive has {}",
            human_size(image.size),
            human_size(size)
        )));
    }
    // Remove a leftover backup GPT at the end of the drive.
    let tail = (size / sector as u64 * sector as u64).saturating_sub(partition::ALIGN);
    if tail >= image.size {
        zero_range(dev, tail, partition::ALIGN)?;
    }

    rep.stage(Stage::Writing, image.size)?;
    let mut src = File::open(&image.path)?;
    let mut buf = vec![0u8; CHUNK];
    dev.seek(SeekFrom::Start(0))?;
    let mut since_sync = 0u64;
    loop {
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        let padded = n.div_ceil(sector) * sector;
        buf[n..padded].fill(0);
        dev.write_all(&buf[..padded])?;
        rep.add(n as u64)?;
        since_sync += padded as u64;
        if since_sync >= 128 << 20 {
            dev.sync()?;
            since_sync = 0;
        }
    }
    rep.stage(Stage::Finalizing, 0)?;
    dev.sync()?;

    if opts.verify {
        rep.stage(Stage::Verifying, image.size)?;
        src.seek(SeekFrom::Start(0))?;
        dev.seek(SeekFrom::Start(0))?;
        let mut a = vec![0u8; CHUNK];
        loop {
            let n = read_full(&mut src, &mut buf)?;
            if n == 0 {
                break;
            }
            let padded = n.div_ceil(sector) * sector;
            dev.read_exact(&mut a[..padded])?;
            if a[..n] != buf[..n] {
                return Err(Error::Verify("drive contents differ from the image".into()));
            }
            rep.add(n as u64)?;
        }
    }
    rep.log("done")?;
    Ok(())
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}
