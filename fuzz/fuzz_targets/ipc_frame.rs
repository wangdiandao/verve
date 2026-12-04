//! IPC frames cross the privilege boundary in both directions: arbitrary bytes must never make
//! the decoder panic or allocate beyond the frame limit, and every decoded message must survive
//! an encode -> decode round trip unchanged.

#![no_main]

use libfuzzer_sys::fuzz_target;
use serde::Serialize;
use serde::de::DeserializeOwned;
use verve_protocol::{
    FRAME_HEADER_LEN, IpcRequest, IpcResponse, MAX_FRAME_LEN, MAX_WIRE_FRAME_SIZE, decode_frame,
    decode_frame_header, decode_frame_payload, encode_frame,
};

fn round_trip<T>(data: &[u8])
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let Ok(message) = decode_frame::<T>(data) else {
        return;
    };
    assert!(data.len() <= MAX_WIRE_FRAME_SIZE);
    let frame = encode_frame(&message).expect("a decoded message can be re-encoded");
    assert!(
        frame.len() <= data.len(),
        "canonical encoding is never longer than the input"
    );
    let again = decode_frame::<T>(&frame).expect("a re-encoded message can be decoded");
    assert_eq!(again, message);
}

fuzz_target!(|data: &[u8]| {
    round_trip::<IpcRequest>(data);
    round_trip::<IpcResponse>(data);

    // Streaming path used by the pipe/socket readers: header first, then exactly `len` bytes.
    if let Some((header, payload)) = data.split_first_chunk::<FRAME_HEADER_LEN>() {
        if let Ok(len) = decode_frame_header(*header) {
            assert!(len <= MAX_FRAME_LEN);
            let payload = &payload[..len.min(payload.len())];
            let _ = decode_frame_payload::<IpcRequest>(payload);
            let _ = decode_frame_payload::<IpcResponse>(payload);
        }
    }
});
