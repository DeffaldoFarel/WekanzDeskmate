# Multi-monitor (ADR-0007, PRD V-13 & H-12)

- [x] **MM-1** Kontrak: PRD, ADR-0007, `docs/protocol.md`, pesan `DISPLAY_LIST` / `DISPLAY_SELECT`, caps bit4.
- [x] **MM-2** Core: daftar layar, capture per nama perangkat, pemetaan input ke desktop virtual, gerak relatif ditahan di layar terpilih.
- [ ] **MM-3** Host: pilih layar per sesi, layar utama saat terkunci, kembali ke layar utama bila monitor dicabut, `VIDEO_CONFIG` saat ukuran berubah.
- [ ] **MM-4** Viewer: CLI `--display`, API mobile, tombol layar di Android.
- [ ] **MM-5** Uji nyata: dua monitor (2560×1440 utama + 1440×2560 di kiri), HP fisik.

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
