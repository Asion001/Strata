//! The RAW preview extractor on arbitrary bytes: never panics, never reads
//! outside the file, and whatever it returns is a JPEG it validated.
#![no_main]
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use strata_server::previews::raw::{self, SliceSource};

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_current_thread().build().unwrap())
}

fuzz_target!(|data: &[u8]| {
    rt().block_on(async {
        for want in [320, 2048] {
            if let Ok(Some(x)) = raw::extract(&mut SliceSource(data), want).await {
                assert!(raw::jpeg_size(&x.jpeg).is_some());
                assert!(x.orientation.is_none_or(|o| (1..=8).contains(&o)));
            }
        }
    });
    for e in raw::scan(data) {
        assert!(e.offset + e.len <= data.len() as u64);
    }
});
