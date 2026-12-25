# Kite patches to webrtc-sys 0.4.2

This is the upstream `webrtc-sys` crate with one fix, used through `[patch.crates-io]` in
Kite's `Cargo.toml`. Drop the copy once upstream ships the fix.

## VA-API H.264: broken start codes crash Mesa

`bitstream_put_ui` in `src/vaapi/vaapi_h264_encoder_wrapper.cpp` shifted a 32-bit word by
32 bits when a write exactly filled it. That's undefined in C++, and optimised builds turned
the `00 00 00 01` start code of every packed SPS/PPS/slice header into `00 00 00 00`.
Mesa's radeonsi driver parses packed headers, couldn't find the start code and overflowed a
buffer (`*** buffer overflow detected ***` in `vaRenderPicture`), killing the app when an
H.264 screen share started on the GPU. The libva sample this code came from guards the case
with `if (bit_left >= 32)`; the fix restores that guard.

Test: `HW=1 CODEC=H264 cargo test --release encoder_keeps_resolution -- --ignored --nocapture`
