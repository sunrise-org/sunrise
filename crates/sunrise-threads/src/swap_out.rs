//! Move unused anonymous memory to swap on Linux (`MADV_PAGEOUT`).

/// Advise a few MiB at a time: the kernel holds the process's mmap lock for
/// reading during `madvise`, so advising a whole arena at once can stall
/// threads that need it for writing (mapping memory, starting a thread).
#[cfg(target_os = "linux")]
const PAGEOUT_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Ask Linux to move this process's private, writable, anonymous memory to swap,
/// checking `keep_going` before each chunk.
///
/// Returns how much `VmSwap` in `/proc/self/status` grew (saturating at `0`), or
/// `None` if `keep_going` returned `false` before all mappings were advised.
#[cfg(target_os = "linux")]
pub fn swap_out_memory(keep_going: impl Fn() -> bool) -> std::io::Result<Option<u64>> {
    let before = read_vm_swap_bytes()?;
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    for line in maps.lines() {
        let Some((addr, len)) = parse_swappable_mapping(line) else {
            continue;
        };
        let mut offset = 0;
        while offset < len {
            if !keep_going() {
                return Ok(None);
            }
            let chunk = (len - offset).min(PAGEOUT_CHUNK_BYTES);
            // SAFETY: `MADV_PAGEOUT` only advises the kernel to move pages to swap and
            // never changes their contents or unmaps them; if another thread unmaps or
            // replaces the range before the call runs, the kernel handles it safely
            // (`ENOMEM` for an unmapped hole, ignored below).
            let rc = unsafe {
                libc::madvise(
                    std::ptr::without_provenance_mut(addr + offset),
                    chunk,
                    libc::MADV_PAGEOUT,
                )
            };
            offset += chunk;
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENOMEM | libc::EINVAL)) {
                    continue;
                }
                return Err(err);
            }
        }
    }
    let after = read_vm_swap_bytes()?;
    Ok(Some(after.saturating_sub(before)))
}

/// Moving unused memory to swap is only implemented on Linux.
#[cfg(not(target_os = "linux"))]
pub fn swap_out_memory(_keep_going: impl Fn() -> bool) -> std::io::Result<Option<u64>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "moving unused memory to swap is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn read_vm_swap_bytes() -> std::io::Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    status
        .lines()
        .find(|l| l.starts_with("VmSwap:"))
        .and_then(|l| l.split_ascii_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .map(|kib| kib * 1024)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "could not read VmSwap from /proc/self/status",
            )
        })
}

/// Returns `(addr, len)` for a `/proc/self/maps` line describing a private,
/// writable, anonymous mapping (including `[heap]` and `[anon:...]`, which
/// mimalloc v3 uses on Linux 5.17+), excluding special mappings like `[stack]`,
/// `[vdso]` and `[vvar]`.
#[cfg(target_os = "linux")]
fn parse_swappable_mapping(line: &str) -> Option<(usize, usize)> {
    let mut fields = line.split_ascii_whitespace();
    let range = fields.next()?;
    let perms = fields.next()?;
    let _ = (fields.next()?, fields.next()?);
    let inode = fields.next()?;
    let name = fields.next();

    let [_, b'w', _, b'p'] = perms.as_bytes() else {
        return None;
    };
    if inode != "0" {
        return None;
    }
    let anonymous = match name {
        None | Some("[heap]") => true,
        Some(name) => name.starts_with("[anon:"),
    };
    if !anonymous {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    let start = usize::from_str_radix(start, 16).ok()?;
    let end = usize::from_str_radix(end, 16).ok()?;
    Some((start, end - start))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn memory_reads_back_identical_after_swap_out() {
        const LEN: usize = 8 << 20;
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        swap_out_memory(|| true).unwrap();
        assert!(data.iter().enumerate().all(|(i, &b)| b == (i % 251) as u8));
    }

    #[test]
    fn filters_private_writable_anonymous_mappings() {
        let cases = [
            ("1000-3000 rw-p 00000000 00:00 0", Some((0x1000, 0x2000))),
            (
                "1000-3000 rw-p 00000000 00:00 0 [heap]",
                Some((0x1000, 0x2000)),
            ),
            (
                "1000-3000 rw-p 00000000 00:00 0 [anon:mimalloc]",
                Some((0x1000, 0x2000)),
            ),
            (
                "1000-3000 rw-p 00000000 00:00 0 [anon:glibc: malloc]",
                Some((0x1000, 0x2000)),
            ),
            ("1000-3000 rw-p 00000000 00:00 0 [stack]", None),
            ("1000-3000 rw-s 00000000 00:00 0", None),
            ("1000-3000 r--p 00000000 00:00 0", None),
            ("1000-3000 rw-p 00000000 08:02 12345 /lib/libc.so", None),
        ];
        for (line, expected) in cases {
            assert_eq!(parse_swappable_mapping(line), expected, "{line}");
        }
    }
}
