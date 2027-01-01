#![forbid(unsafe_code)]
//! Shared IEEE CRC32 for archive streams, headers and WAL records.

const fn crc_table() -> [u32; 256] {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = i as u32;
        let mut k = 0;
        while k < 8 {
            x = if x & 1 != 0 {
                (x >> 1) ^ 0xedb88320
            } else {
                x >> 1
            };
            k += 1;
        }
        t[i] = x;
        i += 1;
    }
    t
}
const CRC_TABLE: [u32; 256] = crc_table();
pub(crate) fn crc32_update(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c = (c >> 8) ^ CRC_TABLE[((c ^ u32::from(b)) & 255) as usize];
    }
    c
}
pub(crate) fn crc32(data: &[u8]) -> u32 {
    !crc32_update(!0, data)
}
