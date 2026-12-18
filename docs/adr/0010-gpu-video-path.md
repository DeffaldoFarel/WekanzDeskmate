# ADR-0010 — Jalur video di GPU: scale + BGRA→NV12 di D3D11, tekstur langsung ke encoder

- Status: Diterima (2026-12-18, disetujui pemilik)
- Konteks: ADR-0009 §1 menunda jalur GPU "bila CPU host masih > 15 % (PRD §8)".
  Pengukuran H264-7 (`docs/test-evidence/h264-7-measurements-2026-12-18.txt`)
  menunjukkan H.264 1080p dari layar 2560×1440 memakan **57 % satu core** di host,
  dan rinciannya per frame:
  scale CPU 2560×1440→1920×1080 **11,6 ms**, BGRA→NV12 2,3 ms, NVENC ±0,7 ms.
  Ditambah salin GPU→CPU (staging + `Map`) dan `pack_bgra` untuk 14,7 MB per frame.
  Encoder-nya sendiri murah; yang mahal adalah memindahkan dan mengolah piksel
  di CPU. Di laptop 4 core angka yang sama ≈ 14 % CPU total, persis di batas PRD §8
  (< 15 %), tanpa ruang untuk aplikasi lain.

## Keputusan

1. **Bila memungkinkan, piksel tidak pernah meninggalkan GPU di jalur H.264.**
   Urutannya: tekstur desktop dari `AcquireNextFrame` → `CopyResource` ke tekstur
   kerja BGRA (`D3D11_USAGE_DEFAULT`) → pointer ditempel (§3) →
   `ID3D11VideoContext::VideoProcessorBlt` (scale + BGRA→NV12 sekaligus) ke
   tekstur NV12 → `MFCreateDXGISurfaceBuffer` → MFT H.264. Yang turun ke CPU
   hanya bitstream H.264 (±10 KB per frame).
2. **D3D11 Video Processor, bukan shader buatan sendiri.** API ini sudah ada di
   fitur crate `windows` yang dipakai (`Win32_Graphics_Direct3D11`), tersedia
   di driver NVIDIA/Intel/AMD, dan tidak butuh compiler HLSL atau bytecode
   shader di repo. Ruang warna keluaran BT.601 limited range, sama dengan
   `bgra_to_nv12` di CPU (VIDEO_CONFIG tidak berubah).
3. **Pointer tetap digambar dengan kode yang sudah ada.** Area kecil di bawah
   pointer (maks. 128×128) disalin ke tekstur staging kecil, `composite_pointer`
   menempelkan bentuk pointer di CPU (termasuk pointer monokrom/XOR), lalu
   `UpdateSubresource` mengembalikannya ke tekstur kerja. Biayanya ±64 KB per
   frame, bukan 14,7 MB, dan tampilan pointer identik dengan jalur CPU.
4. **Encoder memakai device D3D11 milik capture.** `MFCreateDXGIDeviceManager` +
   `ResetDevice`, `MFT_MESSAGE_SET_D3D_MANAGER` sebelum tipe media diset,
   `ID3D11Multithread::SetMultithreadProtected(TRUE)` karena MFT async memakai
   device dari thread-nya sendiri. MFT dipilih yang **berada di adapter yang
   sama** dengan output yang ditangkap (atribut `MFT_ENUM_ADAPTER_LUID`), dan
   harus melaporkan `MF_SA_D3D11_AWARE`. Tekstur NV12 masukan diambil dari
   kumpulan (pool) yang dilacak dengan `IMFTrackedSample`, jadi tekstur yang
   masih dibaca encoder tidak ditimpa.
5. **Siapa yang meng-encode.** Di jalur GPU, sumber capture menghasilkan frame
   H.264 jadi (`codec = 0`) dan `VideoPipeline` host hanya memberi `frame_seq`,
   seperti frame JPEG dari helper layar kunci. `FrameSource` mendapat cara untuk
   meminta keyframe dan mengubah bitrate di sumber; aturan IDR ADR-0009 §1
   (awal, setelah JPEG, `KEYFRAME_REQUEST`, ganti ukuran) tetap berlaku sama.
   Wire protocol **tidak berubah**; viewer tidak tahu jalur mana yang dipakai.
6. **Jalur CPU yang sekarang tetap ada sebagai cadangan, dipilih otomatis:**
   - tidak ada Video Processor, atau tidak mendukung BGRA→NV12 pada ukuran itu;
   - tidak ada MFT hardware yang D3D11-aware di adapter yang sama (mis. laptop
     hybrid yang layarnya di iGPU tanpa encoder, encoder software Windows);
   - layar diputar (rotasi ≠ identity): rotasi dan posisi pointer sekarang
     ditangani `pack_bgra` di CPU; dipindah ke GPU nanti bila diperlukan;
   - "Semua layar" (ADR-0008): gambar gabungan tetap disusun di CPU;
   - viewer tanpa H.264 (MJPEG), dan layar kunci: tidak berubah;
   - error D3D/MF di tengah sesi → jalur CPU untuk sisa sesi, dengan log `warn`.
   Jalur yang dipakai ditulis di log `info` saat sesi mulai.
7. **Tidak ada dependensi baru.** Semua API ada di fitur `windows` yang sudah
   aktif (`Win32_Graphics_Direct3D11`, `Win32_Graphics_Dxgi`,
   `Win32_Media_MediaFoundation`). Bila ternyata butuh fitur tambahan, task-nya
   berhenti dan bertanya dulu.

## Konsekuensi

- Target: H.264 1080p30 dari layar 1440p **≤ 20 % satu core** di host (dari 57 %),
  fps dan bitrate setara H264-7. Diukur ulang dengan setup H264-7 (task GPU-5).
- Kode baru `unsafe` di `deskmate-core` (COM D3D11/MF) — setiap blok dengan
  komentar `// SAFETY:` (aturan AGENTS.md 8), semuanya di bawah `#[cfg(windows)]`.
- Dua jalur yang harus dijaga tetap setara (GPU dan CPU). Test membandingkan
  NV12 hasil GPU dengan `bgra_to_nv12` hasil CPU pada gambar uji yang sama.
- Test yang butuh GPU/desktop asli di-skip bila tidak ada adapter hardware
  (seperti test DXGI yang sudah ada).
- Jalur CPU untuk MJPEG tetap memakai scale CPU; memindahkannya ke GPU
  (scale di GPU lalu baca gambar kecil) bisa menyusul tanpa ADR baru.

## Alternatif yang ditolak

- **Video Processor MFT (`CLSID_VideoProcessorMFT`) di depan encoder:** satu
  lapis MF lagi dengan negosiasi tipe dan sample allocator sendiri; D3D11 Video
  Processor langsung lebih sederhana dan kita sudah memegang device-nya.
- **Pixel shader buatan sendiri:** butuh HLSL compiler (fxc/dxc) di build atau
  bytecode biner di repo, untuk hasil yang sama dengan Video Processor.
- **Scale di GPU saja, NV12 tetap di CPU:** menghemat ±11 ms tapi masih salin
  GPU→CPU→GPU; separuh jalan dengan kerumitan yang hampir sama.
- **Turunkan default `max_edge` saja:** sudah dipakai di HP (1280), tapi tidak
  menolong viewer yang memilih 1080p atau ukuran asli.
