#![no_main]

use cowdelta::format::CowDeltaHeader;
use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fuzz_target!(|data: &[u8]| {
    let mut cursor = Cursor::new(data);
    if let Ok((header, payload_offset)) = CowDeltaHeader::read_from(&mut cursor) {
        let _ = header.payload_offset().unwrap_or(payload_offset);
    }
});
