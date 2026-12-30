//! Portable encoding of Linux `ioctl` request codes across C library targets.
//!
//! glibc declares the request operand as `unsigned long` while musl declares it as `int`, so
//! the fixed SOMA request constants are converted through one checked helper.

/// The request operand type expected by the target C library's `ioctl`.
#[cfg(target_env = "musl")]
pub type Request = libc::c_int;
/// The request operand type expected by the target C library's `ioctl`.
#[cfg(not(target_env = "musl"))]
pub type Request = libc::c_ulong;

/// Converts a kernel request code into the C library operand type.
///
/// Linux `ioctl` request codes are 32-bit unsigned values whose high bit (`_IOC_READ`) may be set
/// (for example `BLKGETSIZE64 = 0x8008_1272`). On musl, `ioctl` takes `c_int` so the 32-bit code
/// must be reinterpreted bit-for-bit rather than rejected as out of signed range.
#[must_use]
pub fn request(code: libc::c_ulong) -> Request {
    #[cfg(target_env = "musl")]
    {
        u32::try_from(code).map_or(-1, u32::cast_signed)
    }
    #[cfg(not(target_env = "musl"))]
    {
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_request_codes_are_representable() {
        assert_eq!(i64::try_from(request(0x4008_5203)), Ok(0x4008_5203));
        assert_eq!(i64::try_from(request(0x890B)), Ok(0x890B));
        assert_eq!(i64::try_from(request(0x7b9)), Ok(0x7b9));
        // BLKGETSIZE64 carries `_IOC_READ` (bit 31 set).
        #[cfg(target_env = "musl")]
        assert_eq!(request(0x8008_1272).cast_unsigned(), 0x8008_1272_u32);
        #[cfg(not(target_env = "musl"))]
        assert_eq!(request(0x8008_1272), 0x8008_1272);
    }
}
