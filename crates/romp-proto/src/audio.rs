//! Lock-free single-producer/single-consumer shared-memory PCM ring buffer for tapping
//! emulator audio from `romp-runner` to `romp-app` when Netplay hosting is active.
//!
//! When inactive (`active == 0`), the writer checks one relaxed atomic and returns immediately,
//! adding virtually zero overhead to normal single-player sessions.

#[cfg(unix)]
use std::ffi::CString;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: u64 = 0xCA27_A0D1_0000_0001;
const HEADER: usize = 64;
/// Number of interleaved `i16` samples (power of two; 65536 samples = ~682 ms at 48 kHz stereo).
pub const CAPACITY: usize = 65_536;
const MASK: usize = CAPACITY - 1;
const SIZE: usize = HEADER + CAPACITY * std::mem::size_of::<i16>();

struct Shm {
    ptr: *mut u8,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: the mapping is shared memory; concurrent access is coordinated through header atomics.
unsafe impl Send for Shm {}
// SAFETY: reader and writer only mutate disjoint atomic indices and disjoint ring regions.
unsafe impl Sync for Shm {}

#[cfg(unix)]
impl Shm {
    fn open(name: &str, create: bool) -> io::Result<Self> {
        let name = CString::new(name)?;
        let flags = if create {
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR
        } else {
            libc::O_RDWR
        };
        let fd = unsafe { libc::shm_open(name.as_ptr(), flags, 0o600 as libc::c_uint) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mapped = Self::map(fd, create);
        unsafe { libc::close(fd) };
        if mapped.is_err() && create {
            unsafe { libc::shm_unlink(name.as_ptr()) };
        }
        mapped
    }

    fn map(fd: libc::c_int, create: bool) -> io::Result<Self> {
        if create && unsafe { libc::ftruncate(fd, SIZE as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_size as usize) < SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "audio buffer too small",
            ));
        }
        // SAFETY: fd is a valid shm descriptor at least SIZE bytes long (checked above).
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: ptr.cast() })
    }
}

#[cfg(unix)]
impl Drop for Shm {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr.cast(), SIZE) };
    }
}

#[cfg(windows)]
impl Shm {
    fn open(name: &str, create: bool) -> io::Result<Self> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, OpenFileMappingW, FILE_MAP_ALL_ACCESS,
            PAGE_READWRITE,
        };
        let name: Vec<u16> = format!("Local\\{}", name.trim_start_matches('/'))
            .encode_utf16()
            .chain([0])
            .collect();
        let handle = unsafe {
            if create {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    (SIZE as u64 >> 32) as u32,
                    SIZE as u32,
                    name.as_ptr(),
                )
            } else {
                OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name.as_ptr())
            }
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        if create && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SIZE) };
        if view.Value.is_null() {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        Ok(Self {
            ptr: view.Value.cast(),
            handle,
        })
    }
}

#[cfg(windows)]
impl Drop for Shm {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr.cast(),
            });
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

impl Shm {
    fn atomic(&self, offset: usize) -> &AtomicU64 {
        // SAFETY: header offsets 0..40 are 8-aligned inside the mapping.
        unsafe { &*(self.ptr.add(offset) as *const AtomicU64) }
    }

    fn write_pos(&self) -> &AtomicU64 {
        self.atomic(8)
    }

    fn read_pos(&self) -> &AtomicU64 {
        self.atomic(16)
    }

    fn active(&self) -> &AtomicU64 {
        self.atomic(24)
    }

    fn sample_rate(&self) -> &AtomicU64 {
        self.atomic(32)
    }

    fn samples_ptr(&self) -> *mut i16 {
        // SAFETY: HEADER is 64-byte aligned, which satisfies i16 alignment.
        unsafe { self.ptr.add(HEADER).cast::<i16>() }
    }
}

pub struct AudioReader {
    shm: Shm,
    name: String,
}

impl AudioReader {
    pub fn create(name: &str) -> io::Result<Self> {
        let shm = Shm::open(name, true)?;
        shm.write_pos().store(0, Ordering::Relaxed);
        shm.read_pos().store(0, Ordering::Relaxed);
        shm.active().store(0, Ordering::Relaxed);
        shm.sample_rate().store(48_000, Ordering::Relaxed);
        shm.atomic(0).store(MAGIC, Ordering::Release);
        Ok(Self {
            shm,
            name: name.to_string(),
        })
    }

    /// Enables or disables audio tapping in the runner process.
    pub fn set_active(&self, active: bool) {
        if active {
            let w = self.shm.write_pos().load(Ordering::Acquire);
            self.shm.read_pos().store(w, Ordering::Release);
            self.shm.active().store(1, Ordering::Release);
        } else {
            self.shm.active().store(0, Ordering::Release);
        }
    }

    pub fn is_active(&self) -> bool {
        self.shm.active().load(Ordering::Relaxed) != 0
    }

    pub fn sample_rate(&self) -> u32 {
        self.shm.sample_rate().load(Ordering::Acquire) as u32
    }

    /// Appends all currently available interleaved stereo `i16` samples into `out`.
    pub fn read_into(&self, out: &mut Vec<i16>) -> usize {
        let w = self.shm.write_pos().load(Ordering::Acquire);
        let r = self.shm.read_pos().load(Ordering::Relaxed);
        let avail = w.saturating_sub(r) as usize;
        if avail < 2 {
            return 0;
        }
        let count = avail.min(CAPACITY) & !1;
        let start = (r as usize) & MASK;
        let first = count.min(CAPACITY - start);
        let second = count - first;
        let base = out.len();
        out.resize(base + count, 0);
        let src = self.shm.samples_ptr();
        // SAFETY: indices are masked within [0, CAPACITY), disjoint from writer's next writes.
        unsafe {
            std::ptr::copy_nonoverlapping(src.add(start), out.as_mut_ptr().add(base), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(src, out.as_mut_ptr().add(base + first), second);
            }
        };
        self.shm
            .read_pos()
            .store(r.wrapping_add(count as u64), Ordering::Release);
        count
    }
}

impl Drop for AudioReader {
    fn drop(&mut self) {
        let _ = unlink(&self.name);
    }
}

pub struct AudioWriter {
    shm: Shm,
}

impl AudioWriter {
    pub fn open(name: &str) -> io::Result<Self> {
        let shm = Shm::open(name, false)?;
        if shm.atomic(0).load(Ordering::Acquire) != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not an audio buffer",
            ));
        }
        Ok(Self { shm })
    }

    pub fn is_active(&self) -> bool {
        self.shm.active().load(Ordering::Relaxed) != 0
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.shm
            .sample_rate()
            .store(u64::from(rate), Ordering::Release);
    }

    /// Writes stereo interleaved `i16` samples without ever blocking the emulator thread.
    pub fn write(&self, samples: &[i16]) {
        if !self.is_active() {
            return;
        }
        let len = samples.len() & !1;
        if len == 0 {
            return;
        }
        let w = self.shm.write_pos().load(Ordering::Relaxed);
        let r = self.shm.read_pos().load(Ordering::Acquire);
        let used = w.saturating_sub(r) as usize;
        let free = CAPACITY.saturating_sub(used) & !1;
        let count = len.min(free);
        if count == 0 {
            return;
        }
        let start = (w as usize) & MASK;
        let first = count.min(CAPACITY - start);
        let second = count - first;
        let dst = self.shm.samples_ptr();
        // SAFETY: indices are within [0, CAPACITY) and reserved via free-space check above.
        unsafe {
            std::ptr::copy_nonoverlapping(samples.as_ptr(), dst.add(start), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(samples.as_ptr().add(first), dst, second);
            }
        };
        self.shm
            .write_pos()
            .store(w.wrapping_add(count as u64), Ordering::Release);
    }
}

#[cfg(unix)]
pub fn unlink(name: &str) -> io::Result<()> {
    let name = CString::new(name)?;
    if unsafe { libc::shm_unlink(name.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
pub fn unlink(_name: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn unique_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            "/romp-at{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn inactive_writer_is_a_noop_and_active_round_trips() {
        let name = unique_name();
        let reader = AudioReader::create(&name).unwrap();
        let writer = AudioWriter::open(&name).unwrap();
        writer.set_sample_rate(48_000);
        assert_eq!(reader.sample_rate(), 48_000);

        writer.write(&[10, -10, 20, -20]);
        let mut out = Vec::new();
        assert_eq!(reader.read_into(&mut out), 0);

        reader.set_active(true);
        writer.write(&[100, -100, 200, -200]);
        assert_eq!(reader.read_into(&mut out), 4);
        assert_eq!(out, vec![100, -100, 200, -200]);
    }

    #[test]
    fn wraps_around_ring_cleanly() {
        let name = unique_name();
        let reader = AudioReader::create(&name).unwrap();
        let writer = AudioWriter::open(&name).unwrap();
        reader.set_active(true);

        let chunk = vec![42i16; 10_000];
        let mut out = Vec::new();
        for _ in 0..10 {
            writer.write(&chunk);
            out.clear();
            assert_eq!(reader.read_into(&mut out), 10_000);
            assert!(out.iter().all(|&s| s == 42));
        }
    }
}
