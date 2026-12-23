// SPDX-License-Identifier: GPL-3.0-or-later
//! avconferenced uses the host encoder's rate control. VideoProcessing's
//! Apple-specific HEVC path instead requires per-picture statistics that
//! MediaCodec cannot produce and drops every encoded picture (-12902).
//! See https://github.com/tiann/iDroid/commit/2ec513e1 (phone-11).

use super::*;
use sha2::{Digest, Sha256};

struct Stream {
    uuid: [u8; 16],
    site: u64,
    digest: [u8; 32],
}

// Both V54 builds use the same HEVC stream decision and the same distance
// to the ordinary encoder path. Check the decision, the block and the
// destination together, including the relocated calls specific to each OS.
const BEFORE: u64 = 32;
const LENGTH: usize = 196;
const TARGET: u64 = 124;
const STREAMS: &[Stream] = &[
    Stream {
        // iOS 27.2.1 24B156, VideoProcessing in .38.
        uuid: 0x78b55cff20f43a3981afb6530b7e9789u128.to_be_bytes(),
        site: 0x22c7a5298,
        digest: [
            0xa6, 0x1d, 0xe7, 0xd2, 0x1e, 0x64, 0x9f, 0x58, 0x14, 0x1f, 0xf1, 0x16, 0xab, 0x0b, 0x60, 0xa9, 0xd1, 0xc9,
            0xe6, 0x55, 0x22, 0xeb, 0x6c, 0x8e, 0xa8, 0xe0, 0xa2, 0x1b, 0xac, 0xed, 0xe7, 0x54,
        ],
    },
    Stream {
        // iOS 27.3 24C69, VideoProcessing in .40.
        uuid: 0x5ecb950532b932afbb5beee0ff200944u128.to_be_bytes(),
        site: 0x230435f28,
        digest: [
            0x18, 0xe6, 0xd6, 0xbd, 0x9f, 0xa0, 0x44, 0x54, 0x58, 0xeb, 0xc4, 0x92, 0x0d, 0x90, 0x74, 0xb0, 0xd4, 0x9e,
            0xa5, 0x4f, 0xbc, 0x55, 0x12, 0x33, 0xee, 0xb9, 0x59, 0xdc, 0xd2, 0x79, 0x5d, 0xa8,
        ],
    },
];

fn is_sender(path: &CStr) -> bool {
    matches!(
        path.to_bytes(),
        b"/usr/libexec/avconferenced"
            | b"/System/Cryptexes/OS/usr/libexec/avconferenced"
            | b"/private/preboot/Cryptexes/OS/usr/libexec/avconferenced"
    )
}

fn stream(uuid: [u8; 16], ro: &[vm::Range]) -> Option<&'static Stream> {
    STREAMS.iter().find(|s| {
        let first = s.site - BEFORE;
        uuid == s.uuid && ro.iter().any(|r| r.lo <= first && first + LENGTH as u64 <= r.hi)
    })
}

fn host_rate(s: &Stream, bytes: &[u8]) -> Option<u32> {
    (bytes.len() == LENGTH && Sha256::digest(bytes)[..] == s.digest).then_some(0x1400_0000 | ((TARGET / 4) as u32))
}

pub(crate) fn prepare(path: &CStr) {
    if !is_sender(path) || !crate::codec::is_available() {
        return;
    }
    // SAFETY: the cache was mapped or reused by this single-threaded exec.
    // Its read-only ranges are final and no guest initializer has run.
    let Some(layout) = (unsafe {
        if !*g_cache_ready.get() {
            return;
        }
        stream((*g_cache.get()).uuid, &(&*g_ro_ranges.get())[..*g_nro_ranges.get()])
    }) else {
        return;
    };
    // SAFETY: stream() checked the complete window inside one mapped range.
    let bytes = unsafe { core::slice::from_raw_parts((layout.site - BEFORE) as *const u8, LENGTH) };
    let Some(word) = host_rate(layout, bytes) else {
        logf!("ikernel: avconferenced: unknown VideoProcessing code, keeping guest rate control");
        return;
    };
    // Only this process's private copy changes. write_code marks the RO
    // mapping dirty so that the next exec cannot reuse this modification.
    if vm::write_code(layout.site, (&raw const word).cast(), size_of::<u32>()) {
        logf!("ikernel: avconferenced: using host rate control for HEVC streams");
    } else {
        logf!("ikernel: avconferenced: cannot select host HEVC rate control");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_stock_sender_with_an_exact_cache_and_complete_window() {
        assert!(is_sender(c"/usr/libexec/avconferenced"));
        assert!(is_sender(c"/System/Cryptexes/OS/usr/libexec/avconferenced"));
        assert!(!is_sender(c"/tmp/avconferenced"));
        assert!(!is_sender(c"/usr/libexec/avconferenced-other"));
        assert!(!is_sender(c"/usr/libexec/airplayd"));
        assert!(!is_sender(c"/usr/sbin/cameracaptured"));
        for s in STREAMS {
            let lo = s.site - BEFORE;
            let hi = lo + LENGTH as u64;
            assert_eq!(stream(s.uuid, &[vm::Range { lo, hi }]).unwrap().site, s.site);
            assert!(stream([0; 16], &[vm::Range { lo, hi }]).is_none());
            assert!(stream(s.uuid, &[vm::Range { lo: lo + 1, hi }]).is_none());
            assert!(stream(s.uuid, &[vm::Range { lo, hi: hi - 1 }]).is_none());
            assert_eq!(host_rate(s, &[0; LENGTH]), None);
        }
    }

    #[test]
    fn verifies_the_destination_as_well_as_the_original_site() {
        let mut buf = [0x71; LENGTH];
        let s = Stream { uuid: [0; 16], site: 0x4200, digest: Sha256::digest(buf).into() };
        let branch = host_rate(&s, &buf).unwrap();
        assert_eq!(branch >> 26, 5); // unconditional B
        assert_eq!(s.site + u64::from(branch & 0x3ff_ffff) * 4, 0x427c);
        assert_eq!(host_rate(&s, &buf[..LENGTH - 1]), None);
        for i in [0, BEFORE as usize, (BEFORE + TARGET) as usize, LENGTH - 1] {
            buf[i] ^= 1;
            assert_eq!(host_rate(&s, &buf), None);
            buf[i] ^= 1;
        }
    }

    #[test]
    #[ignore = "requires both local V54 dyld cache fixtures"]
    fn checks_v54_video_processing_in_stock_caches() {
        use std::os::unix::fs::FileExt;
        let sources =
            [("ONEIOS_TEST_CACHE_24B156", ".38", 0x22c7a5314u64), ("ONEIOS_TEST_CACHE_24C69", ".40", 0x230435fa4u64)];
        for (env, suffix, destination) in sources {
            let dir = std::path::PathBuf::from(std::env::var_os(env).unwrap());
            let base = "dyld_shared_cache_arm64e";
            let mut id = [0; 16];
            std::fs::File::open(dir.join(base)).unwrap().read_exact_at(&mut id, 0x58).unwrap();
            let file = std::fs::File::open(dir.join(format!("{base}{suffix}"))).unwrap();
            let mut offset = [0; 4];
            file.read_exact_at(&mut offset, 16).unwrap();
            let mut map = [0; 32];
            file.read_exact_at(&mut map, u32::from_le_bytes(offset).into()).unwrap();
            assert_ne!(rd_u32(&map[28..]) & 4, 0);
            let lo = rd_u64(&map);
            let hi = lo + rd_u64(&map[8..]);
            let s = stream(id, &[vm::Range { lo, hi }]).unwrap();
            let mut window = [0; LENGTH];
            file.read_exact_at(&mut window, rd_u64(&map[16..]) + s.site - BEFORE - lo).unwrap();
            let word = host_rate(s, &window).unwrap();
            assert_eq!(s.site + u64::from(word & 0x3ff_ffff) * 4, destination);
        }
    }
}
