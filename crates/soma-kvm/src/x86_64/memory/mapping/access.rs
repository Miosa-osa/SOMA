//! Bounded raw-pointer and single-instruction atomic reads, writes, and zeroing over guest RAM.

use std::{
    ptr,
    sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering},
};

use super::RamMapping;

impl RamMapping {
    /// Copies guest bytes at `offset` into `buf` after a bounds check.
    ///
    /// Aligned 1-, 2-, 4-, and 8-byte accesses use single-instruction atomic loads so
    /// concurrently updated virtqueue indices (`avail->idx`, `avail->flags`, `used->idx`)
    /// can never be torn by a byte-by-byte `memcpy` (`rep movsb` under musl).
    #[allow(unsafe_code, clippy::cast_ptr_alignment)]
    pub(crate) fn read(&self, offset: u64, buf: &mut [u8]) -> bool {
        let Some(start) = self.range(offset, buf.len()) else {
            return false;
        };
        // SAFETY: `range` proved `[start, start + buf.len())` lies inside the live mapping, and
        // `buf` is a distinct host slice. Every atomic branch verifies alignment before forming
        // an atomic pointer, and no Rust reference into the mapping ever escapes.
        unsafe {
            let src = self.base.as_ptr().add(start);
            match buf.len() {
                1 => {
                    buf[0] = AtomicU8::from_ptr(src).load(Ordering::Acquire);
                }
                2 if src.addr().is_multiple_of(2) => {
                    let val = AtomicU16::from_ptr(src.cast::<u16>()).load(Ordering::Acquire);
                    buf.copy_from_slice(&val.to_ne_bytes());
                }
                4 if src.addr().is_multiple_of(4) => {
                    let val = AtomicU32::from_ptr(src.cast::<u32>()).load(Ordering::Acquire);
                    buf.copy_from_slice(&val.to_ne_bytes());
                }
                8 if src.addr().is_multiple_of(8) => {
                    let val = AtomicU64::from_ptr(src.cast::<u64>()).load(Ordering::Acquire);
                    buf.copy_from_slice(&val.to_ne_bytes());
                }
                _ => {
                    ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), buf.len());
                }
            }
        }
        true
    }

    /// Copies `bytes` to guest offset `offset` after a bounds check.
    ///
    /// Aligned 1-, 2-, 4-, and 8-byte accesses use single-instruction atomic stores so the
    /// guest never observes torn virtqueue ring headers (`used->idx`, `used->flags`).
    #[allow(unsafe_code, clippy::cast_ptr_alignment)]
    pub(crate) fn write(&self, offset: u64, bytes: &[u8]) -> bool {
        let Some(start) = self.range(offset, bytes.len()) else {
            return false;
        };
        // SAFETY: `range` proved the destination lies inside the live mapping and `bytes` is a
        // distinct host slice. Every atomic branch verifies alignment before forming an atomic
        // pointer.
        unsafe {
            let dst = self.base.as_ptr().add(start);
            match bytes.len() {
                1 => {
                    AtomicU8::from_ptr(dst).store(bytes[0], Ordering::Release);
                }
                2 if dst.addr().is_multiple_of(2) => {
                    let val = u16::from_ne_bytes([bytes[0], bytes[1]]);
                    AtomicU16::from_ptr(dst.cast::<u16>()).store(val, Ordering::Release);
                }
                4 if dst.addr().is_multiple_of(4) => {
                    let val = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    AtomicU32::from_ptr(dst.cast::<u32>()).store(val, Ordering::Release);
                }
                8 if dst.addr().is_multiple_of(8) => {
                    let val = u64::from_ne_bytes([
                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6],
                        bytes[7],
                    ]);
                    AtomicU64::from_ptr(dst.cast::<u64>()).store(val, Ordering::Release);
                }
                _ => {
                    ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                }
            }
        }
        true
    }

    /// Reads `buf.len()` bytes at `offset` with volatile loads so a concurrently written page
    /// is observed as it is now rather than as a cached earlier value.
    #[allow(unsafe_code)]
    pub(crate) fn read_volatile(&self, offset: u64, buf: &mut [u8]) -> bool {
        let Some(start) = self.range(offset, buf.len()) else {
            return false;
        };
        for (index, byte) in buf.iter_mut().enumerate() {
            // SAFETY: `range` proved `start + buf.len()` stays inside the live mapping, so every
            // `start + index` is a valid one-byte volatile read.
            *byte = unsafe { ptr::read_volatile(self.base.as_ptr().add(start + index)) };
        }
        true
    }

    /// Zero-fills `count` bytes at `offset` after a bounds check.
    #[allow(unsafe_code)]
    pub(crate) fn zero(&self, offset: u64, count: usize) -> bool {
        let Some(start) = self.range(offset, count) else {
            return false;
        };
        // SAFETY: `range` proved `[start, start + count)` lies inside the live mapping.
        unsafe {
            ptr::write_bytes(self.base.as_ptr().add(start), 0, count);
        }
        true
    }
}
