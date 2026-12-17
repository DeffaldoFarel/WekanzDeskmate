# Multi-monitor (ADR-0007, PRD V-13 & H-12)

- [x] **MM-1** Kontrak: PRD, ADR-0007, `docs/protocol.md`, pesan `DISPLAY_LIST` / `DISPLAY_SELECT`, caps bit4.
- [x] **MM-2** Core: daftar layar, capture per nama perangkat, pemetaan input ke desktop virtual, gerak relatif ditahan di layar terpilih.
- [x] **MM-3** Host: pilih layar per sesi, layar utama saat terkunci, kembali ke layar utama bila monitor dicabut, `VIDEO_CONFIG` saat ukuran berubah.
- [x] **MM-4** Viewer: CLI `--display`, API mobile, tombol layar di Android.
- [x] **MM-5** Uji nyata: dua monitor (2560×1440 utama + 1440×2560 di kiri), HP fisik.
- [x] **MM-6** Semua layar dalam satu gambar (ADR-0008): entri sintetis bit1 di `DISPLAY_LIST`, capture gabungan host, menu Android "All displays", CLI `--display all`.

## Catatan

- **MM-2 (2026-12-17), diukur di PC dua monitor:** koordinat absolut tepat atau
  meleset paling banyak 1 piksel; gerak relatif ±9000 ke empat arah selalu
  berhenti di dalam layar terpilih. `display::list()` ± 11 ms.
- Dua bug lama ikut diperbaiki karena membuat monitor kedua tidak terpakai:
  1. Layar yang diputar selalu hitam: DXGI memberi ukuran *setelah* rotasi,
     sedangkan teksturnya belum diputar, jadi penyalinan gagal tanpa error.
     Kursor juga belum digambar di layar seperti itu.
  2. Kursor hilang dari gambar saat isi layar berubah tanpa gerakan mouse
     (semua layar): posisi dari DXGI hanya berlaku bila `LastMouseUpdateTime` ≠ 0.
- **MM-5, sebagian (2026-12-17):** lewat VPS asli, host rilis + viewer CLI 6 detik
  per layar: `--display 1` 73 frame (12,1 fps), `--display 2` 88 frame (14,6 fps),
  0 fragmen dibuang; `--display 3` ditolak (`the host has 2 display(s), not 3`).
  Resolusi penuh, jadi fps dibatasi jaringan. APK debug terpasang di HP.
- **MM-5, diuji pemilik (2026-12-17):** tombol layar dan klik dari HP fisik,
  kunci/buka PC saat layar kedua dipilih, dan mencabut kabel monitor —
  dilaporkan aman.
- **MM-6 (2026-12-17), permintaan pemilik:** selain Display 1/2, ada pilihan
  "semua layar" — satu gambar berisi semua monitor pada tempatnya. Jalur uji:
  tes otomatis gabungan + `--display all` lewat viewer CLI/host rilis, lalu HP
  fisik (menu "All displays", klik pada gambar gabungan, kunci/buka).
  Diuji pemilik di HP fisik (2026-12-17): dilaporkan aman.
