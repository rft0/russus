//! Block-level I/O helpers.
//!
//! Raw disk devices on Windows (`\\.\PhysicalDriveN`) and macOS (`/dev/rdiskN`)
//! only accept reads and writes that are whole sectors at sector-aligned
//! offsets. The FAT32 library does lots of small unaligned I/O, so
//! [`BlockCache`] sits in between: it buffers 1 MiB blocks, tracks which
//! sectors were written, and only reads the device when it really needs to
//! merge a partial sector.

use std::io::{self, Read, Seek, SeekFrom, Write};

/// A raw block device (or an image file standing in for one).
pub trait RawDevice: Read + Write + Seek + Send {
    /// Total size in bytes.
    fn size(&self) -> u64;
    /// Logical sector size in bytes (usually 512).
    fn sector_size(&self) -> u32;
    /// Flush OS caches all the way to the hardware.
    fn sync(&mut self) -> io::Result<()>;
}

impl<T: RawDevice + ?Sized> RawDevice for &mut T {
    fn size(&self) -> u64 {
        (**self).size()
    }
    fn sector_size(&self) -> u32 {
        (**self).sector_size()
    }
    fn sync(&mut self) -> io::Result<()> {
        (**self).sync()
    }
}

impl<T: RawDevice + ?Sized> RawDevice for Box<T> {
    fn size(&self) -> u64 {
        (**self).size()
    }
    fn sector_size(&self) -> u32 {
        (**self).sector_size()
    }
    fn sync(&mut self) -> io::Result<()> {
        (**self).sync()
    }
}

/// A regular file used as a target, for testing without a real drive.
pub struct ImageFile {
    file: std::fs::File,
    size: u64,
}

impl ImageFile {
    /// Creates (or truncates) `path` to exactly `size` bytes. The file is sparse
    /// on file systems that support it.
    pub fn create(path: &std::path::Path, size: u64) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
        #[cfg(windows)]
        make_sparse(&file);
        file.set_len(size)?;
        Ok(ImageFile { file, size })
    }

    pub fn open(path: &std::path::Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len();
        Ok(ImageFile { file, size })
    }
}

/// NTFS would otherwise physically zero-fill the whole file as soon as we
/// write near its end (e.g. the backup GPT).
#[cfg(windows)]
fn make_sparse(file: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h: *mut std::ffi::c_void,
            code: u32,
            inbuf: *const std::ffi::c_void,
            insize: u32,
            outbuf: *mut std::ffi::c_void,
            outsize: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    let mut n = 0u32;
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut n,
            std::ptr::null_mut(),
        );
    }
}

impl Read for ImageFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}
impl Write for ImageFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Seek for ImageFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}
impl RawDevice for ImageFile {
    fn size(&self) -> u64 {
        self.size
    }
    fn sector_size(&self) -> u32 {
        512
    }
    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

struct Block {
    idx: u64,
    data: Vec<u8>,
    /// Data was read from the device (all sectors valid).
    loaded: bool,
    dirty: Vec<bool>,
    any_dirty: bool,
    last_used: u64,
}

/// Write-back cache of aligned blocks over a [`RawDevice`].
pub struct BlockCache<D: RawDevice> {
    dev: D,
    len: u64,
    sector: u64,
    block: u64,
    pos: u64,
    blocks: Vec<Block>,
    capacity: usize,
    tick: u64,
    /// Bytes written since the last device sync; we sync every 128 MiB so
    /// progress reflects what actually reached the drive.
    since_sync: u64,
}

impl<D: RawDevice> BlockCache<D> {
    pub fn new(dev: D) -> Self {
        let sector = dev.sector_size().max(512) as u64;
        let len = dev.size() / sector * sector;
        BlockCache { dev, len, sector, block: 1 << 20, pos: 0, blocks: Vec::new(), capacity: 32, tick: 0, since_sync: 0 }
    }

    pub fn into_inner(mut self) -> io::Result<D> {
        self.flush()?;
        // Moving `dev` out requires taking it apart; Drop is not implemented, so this is fine.
        Ok(self.dev)
    }

    pub fn device(&mut self) -> &mut D {
        &mut self.dev
    }

    fn block_len(&self, idx: u64) -> usize {
        (self.len - idx * self.block).min(self.block) as usize
    }

    fn find(&mut self, idx: u64) -> io::Result<usize> {
        self.tick += 1;
        if let Some(i) = self.blocks.iter().position(|b| b.idx == idx) {
            self.blocks[i].last_used = self.tick;
            return Ok(i);
        }
        if self.blocks.len() >= self.capacity {
            let lru = (0..self.blocks.len()).min_by_key(|&i| self.blocks[i].last_used).unwrap();
            self.flush_block(lru)?;
            self.blocks.swap_remove(lru);
        }
        let len = self.block_len(idx);
        let sectors = len.div_ceil(self.sector as usize);
        self.blocks.push(Block {
            idx,
            data: vec![0; len],
            loaded: false,
            dirty: vec![false; sectors],
            any_dirty: false,
            last_used: self.tick,
        });
        Ok(self.blocks.len() - 1)
    }

    fn load(&mut self, i: usize) -> io::Result<()> {
        if self.blocks[i].loaded {
            return Ok(());
        }
        let start = self.blocks[i].idx * self.block;
        let mut tmp = vec![0u8; self.blocks[i].data.len()];
        self.dev.seek(SeekFrom::Start(start))?;
        self.dev.read_exact(&mut tmp)?;
        let s = self.sector as usize;
        let b = &mut self.blocks[i];
        for (n, dirty) in b.dirty.iter().enumerate() {
            if !dirty {
                b.data[n * s..(n + 1) * s].copy_from_slice(&tmp[n * s..(n + 1) * s]);
            }
        }
        b.loaded = true;
        Ok(())
    }

    fn flush_block(&mut self, i: usize) -> io::Result<()> {
        if !self.blocks[i].any_dirty {
            return Ok(());
        }
        let s = self.sector as usize;
        let start = self.blocks[i].idx * self.block;
        let n = self.blocks[i].dirty.len();
        let mut k = 0;
        while k < n {
            if !self.blocks[i].dirty[k] {
                k += 1;
                continue;
            }
            let run_start = k;
            while k < n && self.blocks[i].dirty[k] {
                k += 1;
            }
            self.dev.seek(SeekFrom::Start(start + (run_start * s) as u64))?;
            self.dev.write_all(&self.blocks[i].data[run_start * s..k * s])?;
            self.since_sync += ((k - run_start) * s) as u64;
        }
        let b = &mut self.blocks[i];
        b.dirty.iter_mut().for_each(|d| *d = false);
        b.any_dirty = false;
        if self.since_sync >= 128 << 20 {
            self.since_sync = 0;
            self.dev.sync()?;
        }
        Ok(())
    }

    /// Writes all dirty blocks and drops the cache (so later reads hit the device).
    pub fn flush_and_clear(&mut self) -> io::Result<()> {
        self.flush()?;
        self.blocks.clear();
        Ok(())
    }

    /// Flushes everything and asks the OS to push it to the hardware.
    pub fn sync(&mut self) -> io::Result<()> {
        self.flush()?;
        self.dev.sync()
    }
}

impl<D: RawDevice> Read for BlockCache<D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let idx = self.pos / self.block;
        let off = (self.pos % self.block) as usize;
        let i = self.find(idx)?;
        self.load(i)?;
        let b = &self.blocks[i];
        let n = buf.len().min(b.data.len() - off);
        buf[..n].copy_from_slice(&b.data[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<D: RawDevice> Write for BlockCache<D> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.len {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write past end of device"));
        }
        let idx = self.pos / self.block;
        let off = (self.pos % self.block) as usize;
        let i = self.find(idx)?;
        let s = self.sector as usize;
        let n = buf.len().min(self.blocks[i].data.len() - off);
        let end = off + n;
        let first = off / s;
        let last = (end - 1) / s;
        // A sector we only partly overwrite must first hold its real contents.
        let partial_first = off % s != 0 && !self.blocks[i].dirty[first];
        let partial_last = end % s != 0 && !self.blocks[i].dirty[last];
        if partial_first || partial_last {
            self.load(i)?;
        }
        let b = &mut self.blocks[i];
        b.data[off..end].copy_from_slice(&buf[..n]);
        for d in &mut b.dirty[first..=last] {
            *d = true;
        }
        b.any_dirty = true;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        for i in 0..self.blocks.len() {
            self.flush_block(i)?;
        }
        self.dev.flush()
    }
}

impl<D: RawDevice> Seek for BlockCache<D> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = resolve_seek(pos, self.pos, self.len)?;
        Ok(self.pos)
    }
}

fn resolve_seek(pos: SeekFrom, cur: u64, len: u64) -> io::Result<u64> {
    let new = match pos {
        SeekFrom::Start(p) => p as i128,
        SeekFrom::End(d) => len as i128 + d as i128,
        SeekFrom::Current(d) => cur as i128 + d as i128,
    };
    if new < 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
    }
    Ok(new as u64)
}

/// A window `[start, start+len)` of an inner stream, e.g. one partition.
pub struct Slice<T> {
    inner: T,
    start: u64,
    len: u64,
    pos: u64,
}

impl<T: Read + Write + Seek> Slice<T> {
    pub fn new(inner: T, start: u64, len: u64) -> Self {
        Slice { inner, start, len, pos: 0 }
    }
}

impl<T: Read + Write + Seek> Read for Slice<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - self.pos) as usize;
        self.inner.seek(SeekFrom::Start(self.start + self.pos))?;
        let r = self.inner.read(&mut buf[..n])?;
        self.pos += r as u64;
        Ok(r)
    }
}

impl<T: Read + Write + Seek> Write for Slice<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pos >= self.len {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write past end of partition"));
        }
        let n = (buf.len() as u64).min(self.len - self.pos) as usize;
        self.inner.seek(SeekFrom::Start(self.start + self.pos))?;
        let w = self.inner.write(&buf[..n])?;
        self.pos += w as u64;
        Ok(w)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Read + Write + Seek> Seek for Slice<T> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = resolve_seek(pos, self.pos, self.len)?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In-memory device that rejects unaligned I/O like a real raw disk.
    pub struct StrictDisk {
        pub data: Vec<u8>,
        pos: u64,
    }
    impl StrictDisk {
        pub fn new(size: usize) -> Self {
            StrictDisk { data: vec![0xAA; size], pos: 0 }
        }
        fn check(&self, n: usize) -> io::Result<()> {
            if self.pos % 512 != 0 || n % 512 != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "unaligned"));
            }
            Ok(())
        }
    }
    impl Read for StrictDisk {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.check(buf.len())?;
            let p = self.pos as usize;
            buf.copy_from_slice(&self.data[p..p + buf.len()]);
            self.pos += buf.len() as u64;
            Ok(buf.len())
        }
    }
    impl Write for StrictDisk {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.check(buf.len())?;
            let p = self.pos as usize;
            self.data[p..p + buf.len()].copy_from_slice(buf);
            self.pos += buf.len() as u64;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Seek for StrictDisk {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.pos = resolve_seek(pos, self.pos, self.data.len() as u64)?;
            Ok(self.pos)
        }
    }
    impl RawDevice for StrictDisk {
        fn size(&self) -> u64 {
            self.data.len() as u64
        }
        fn sector_size(&self) -> u32 {
            512
        }
        fn sync(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn unaligned_writes_preserve_neighbours() {
        let mut c = BlockCache::new(StrictDisk::new(3 << 20));
        c.seek(SeekFrom::Start(1000)).unwrap();
        c.write_all(b"hello").unwrap();
        c.seek(SeekFrom::Start((1 << 20) - 3)).unwrap();
        c.write_all(b"across").unwrap();
        let disk = c.into_inner().unwrap();
        assert_eq!(&disk.data[1000..1005], b"hello");
        assert_eq!(disk.data[999], 0xAA);
        assert_eq!(disk.data[1005], 0xAA);
        assert_eq!(&disk.data[(1 << 20) - 3..(1 << 20) + 3], b"across");
        assert_eq!(disk.data[(1 << 20) + 3], 0xAA);
    }

    #[test]
    fn slice_maps_offsets() {
        let mut c = BlockCache::new(StrictDisk::new(4 << 20));
        {
            let mut s = Slice::new(&mut c, 1 << 20, 1 << 20);
            assert_eq!(s.seek(SeekFrom::End(0)).unwrap(), 1 << 20);
            s.seek(SeekFrom::Start(10)).unwrap();
            s.write_all(b"x").unwrap();
        }
        let disk = c.into_inner().unwrap();
        assert_eq!(disk.data[(1 << 20) + 10], b'x');
    }
}
