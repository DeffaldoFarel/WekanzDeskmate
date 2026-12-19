# ADR-0010 — Jalur video di GPU: scale + BGRA→NV12 di D3D11, tekstur langsung ke encoder

- Status: Diterima (2026-12-18, disetujui pemilik); Amandemen 1 diterima (2026-12-19, disetujui pemilik)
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

## Amandemen 1 (2026-12-19, diterima) — layar diputar dan "semua layar" di GPU

### Konteks

Keputusan 6 membiarkan layar diputar dan "semua layar" di jalur CPU. Uji HP
GPU-5 (layar 2560×1440 + layar potret 1440×2560):

- "semua layar" di 1920×1228: host **83 % satu core** (satu layar lewat GPU: 3 %);
- pemilik melaporkan lag dan ping tinggi hanya di mode itu. PING dilayani thread
  sesi yang sama dengan pengolahan gambar, jadi ikut antre (pola yang sama
  dengan H264-7);
- layar potret yang dipilih sendirian juga jatuh ke jalur CPU (rotasi).

Jalur CPU "semua layar" menyalin setiap layar utuh ke CPU, memutar, menyusun
gambar 4000×2560 (±41 MB), mengecilkannya, lalu mengonversi ke NV12.

### Keputusan

Mengganti dua butir pengecualian di keputusan 6 (layar diputar; "semua layar").

1. **Rotasi di GPU.** Tekstur desktop yang diputar lebih dulu ditegakkan dengan
   satu `VideoProcessorBlt` BGRA→BGRA (`VideoProcessorSetStreamRotation`) ke
   tekstur kerja berukuran desktop. Setelah itu jalurnya sama dengan layar biasa:
   pointer ditempel di gambar yang sudah tegak (kode sekarang, tanpa hitungan
   koordinat baru), lalu scale + NV12.
2. **"Semua layar" disusun di GPU.** Semua duplikasi dibuka pada **satu device
   D3D11 bersama**. Tiap layar menghasilkan tekstur tegak berpointer; tekstur itu
   disalin (`CopySubresourceRegion`) ke satu tekstur union pada offset-nya. Area
   tanpa layar tetap hitam. Lalu satu Video Processor (union → ukuran stream) dan
   satu encoder. Frame keluar bila salah satu layar berubah, seperti sekarang.
3. **Kontrak host tidak berubah.** `DxgiAll` mendapat API GPU yang sama dengan
   `DxgiCapture` (`set_gpu_h264`, `force_keyframe`, `set_gpu_bitrate_kbps`);
   `VideoPipeline`, aturan IDR, wire protocol, dan aplikasi tidak berubah. Cara
   menyusun di ADR-0008 butir 3 tetap sama, hanya tempatnya pindah ke GPU.
4. **Cadangan CPU tetap**, otomatis dan tercatat di log, bila:
   - layar-layar tidak berada di satu adapter (device tidak bisa dibagi);
   - Video Processor tidak mendukung rotasi yang diperlukan;
   - ukuran stream melampaui batas encoder (H.264 NVENC ±4096 px per sisi;
     union layar besar di ukuran asli bisa melewatinya);
   - alasan yang sudah ada di keputusan 6 (tanpa MFT D3D11-aware, error D3D/MF).
5. **Tanpa dependensi baru.** API ada di fitur `windows` yang sudah aktif. Bila
   ternyata perlu fitur tambahan, task berhenti dan bertanya.

### Konsekuensi

- Target (diukur seperti GPU-5): layar diputar 1080p30 **≤ 20 %** satu core;
  "semua layar" 1920 px **≤ 25 %** satu core (dari 83 %), fps ≥ 29 saat ada
  gerakan.
- `DxgiCapture` harus bisa memakai device dari luar; tekstur union (±41 MB di
  GPU untuk susunan uji) hanya ada saat "semua layar" dipilih.
- Belum diverifikasi: dukungan rotasi Video Processor di driver yang ada, dan
  apakah dua layar uji berada di satu adapter. Keduanya diperiksa di awal task;
  bila gagal, jalur CPU tetap dipakai dan hasilnya dilaporkan.
- Test membandingkan hasil GPU dengan jalur CPU (rotasi 90/180/270, posisi
  layar di union, posisi pointer).

### Task

1. **GPU-6** rotasi di GPU (satu layar).
2. **GPU-7** "semua layar" di GPU, termasuk penerusan di host.
3. **GPU-8** ukur ulang CPU/ping dan uji HP.
