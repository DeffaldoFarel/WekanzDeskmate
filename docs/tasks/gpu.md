# Jalur video di GPU (ADR-0010)

Satu task = satu commit (`GPU-N: …`). Mulai setelah ADR-0010 diterima pemilik.

- [x] **GPU-1** Core: konverter GPU `capture::gpu::Nv12Converter` (`#[cfg(windows)]`): D3D11 Video Processor, tekstur BGRA → tekstur NV12 dengan scale, BT.601 limited range, cek dukungan format/ukuran; `ADR-0010` status → Diterima.
  - File: `docs/adr/0010-gpu-video-path.md`, `crates/deskmate-core/src/capture/gpu.rs` (baru), `crates/deskmate-core/src/capture/mod.rs`, `crates/deskmate-core/src/video/h264/mf.rs` (baris benchmark `encoder_cost`).
  - Terima: test gambar uji 2560×1440 → 1920×1080 dan 1280×720 di GPU, dibaca balik, dibandingkan dengan `scale_bgra` + `bgra_to_nv12` CPU: selisih rata-rata Y/UV ≤ 3, maks ≤ 16 di luar tepi tajam; ukuran ganjil / format tak didukung → error `Unavailable`, bukan panic; benchmark mencetak waktu GPU per frame. Skip bila tidak ada adapter hardware.
- [ ] **GPU-2** Core: encoder dengan masukan tekstur: `H264Encoder::with_device(cfg, &device)` (DXGI device manager, MFT di adapter yang sama via `MFT_ENUM_ADAPTER_LUID`, wajib `MF_SA_D3D11_AWARE`) + `encode_texture(&nv12, ts)`; pool tekstur dengan `IMFTrackedSample`.
  - File: `crates/deskmate-core/src/video/h264/mf.rs`, `crates/deskmate-core/src/video/h264/mod.rs`.
  - Terima: 60 frame tekstur sintetis 1280×720 → frame pertama SPS+PPS+IDR, `force_keyframe()` → IDR di frame berikutnya, ganti bitrate tanpa IDR (test yang sama dengan H264-2, jalur tekstur); bitstream ter-decode `ffmpeg` tanpa error; tanpa MFT D3D11-aware → `Unavailable`; benchmark: CPU per frame jalur tekstur.
- [ ] **GPU-3** Core: `DxgiCapture` mode GPU H.264: desktop → tekstur kerja → pointer (salin area kecil, `composite_pointer`, `UpdateSubresource`) → `Nv12Converter` → encoder; keluaran `Frame` `codec = 0`. Rotasi ≠ identity / error → BGRA mentah (jalur CPU) otomatis.
  - File: `crates/deskmate-core/src/capture/windows.rs`, `crates/deskmate-core/src/capture/gpu.rs`.
  - Terima: test desktop asli (skip bila tidak ada): frame `codec = 0`, pertama IDR, ukuran = `max_edge`; ganti `max_edge` → IDR baru di ukuran baru; pointer tampak di gambar hasil decode `ffmpeg` pada posisi yang sama dengan jalur CPU (±2 px); paksa gagal → frame BGRA mentah.
- [ ] **GPU-4** Host: pakai sumber yang meng-encode sendiri: `FrameSource` + cara minta keyframe dan ubah bitrate di sumber; `VideoPipeline` meneruskan `KEYFRAME_REQUEST`, IDR setelah JPEG, dan bitrate dari `QualityController`/`VIDEO_OPTIONS`; fallback ke encoder CPU; log jalur yang dipakai.
  - File: `crates/deskmate-host/src/session.rs`, `crates/deskmate-host/src/video.rs`, `crates/deskmate-host/src/capture.rs`.
  - Terima: test integrasi loopback H264-4 tetap lulus; test baru: sumber GPU palsu → frame `codec = 0` diteruskan dengan `frame_seq` berurutan, `KEYFRAME_REQUEST` dan "setelah JPEG" sampai ke sumber, bitrate berubah saat quality berubah; sumber gagal → jalur CPU.
- [ ] **GPU-5** Ukur ulang dengan setup H264-7 (VPS + relay lokal, 1080p / 720p / asli, ffplay testsrc2), catat di `docs/test-evidence/`.
  - Terima: H.264 1080p30 dari layar 1440p **≤ 20 % satu core** CPU host (H264-7: 57 %), fps ≥ 29, bitrate dalam ±25 % H264-7, semua file `.h264` ter-decode tanpa error; uji manual di HP (APK debug): gambar dan pointer tampil benar, ganti layar dan kunci/buka PC tetap jalan.

## Catatan

- **GPU-1 (2026-12-18):** `capture::gpu` — `create_device` (hardware, `BGRA_SUPPORT | VIDEO_SUPPORT`; device capture di GPU-3 juga perlu `VIDEO_SUPPORT`), `create_nv12_texture` (DEFAULT, `BIND_RENDER_TARGET`), `Nv12Converter::new/convert/convert_into` (view input terakhir dan maks. 16 view output di-cache). Warna: masuk RGB full range, keluar YCbCr BT.601 16–235, auto-processing driver dimatikan. Di RTX 5060 Ti hasil GPU vs `scale_bgra` + `bgra_to_nv12`: selisih maks **1** (rata-rata Y 0,10–0,15, UV 0,15–0,19) untuk 2560×1440 → 1920×1080 / 1280×720 / tanpa scale, dengan dan tanpa kotak bertepi tajam (tepi tidak perlu dikecualikan dalam praktik). Benchmark `encoder_cost`: scale + NV12 di GPU **0,16 ms** (1080p) / 0,12 ms (720p) per frame termasuk menunggu GPU, CPU 0,26 / 0,16 ms — vs CPU 11,4 + 2,3 ms.
