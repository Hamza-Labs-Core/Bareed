#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    bareed_fuzz_lib::pictures_decode(data);
});
