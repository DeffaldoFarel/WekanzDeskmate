# ADR-0007 — Multi-monitor: satu layar per tampilan, dipilih viewer

- Status: Diterima (2026-12-16)
- Konteks: host hanya mengirim output pertama dan input absolut hanya dipetakan
  ke layar utama; monitor kedua tidak bisa dilihat maupun diklik, dan di mode
  trackpad kursor dapat keluar dari gambar. Multi-monitor semula non-goal MVP
  (PRD §4, Fase 4). Pemilik meminta fitur ini dikerjakan sekarang.
- Keputusan:
  1. **Satu layar per waktu, viewer yang memilih.** Dua pesan baru, reliable dan
     terenkripsi: `DISPLAY_LIST` (`0x0206`, host → viewer) dan `DISPLAY_SELECT`
     (`0x0207`, viewer → host). Urutan daftar: layar utama dulu, sisanya menurut
     posisi (x, lalu y). Host mengirim ulang daftar setiap kali isinya atau layar
     terpilih berubah; itu sekaligus jawaban atas `DISPLAY_SELECT`.
  2. **Kompatibilitas lewat `HELLO.caps` bit4.** Viewer lama memutus sesi saat
     menerima `msg_type` yang tidak dikenal, jadi host hanya mengirim
     `DISPLAY_LIST` bila bit itu menyala. Versi protokol tetap 1.
  3. **Layar dikenali lewat nama perangkat GDI** (`\\.\DISPLAY2`), bukan indeks:
     indeks bergeser saat monitor dicabut. Semua adapter dienumerasi dan device
     D3D dibuat di adapter pemilik output.
  4. **Koordinat `INPUT_MOUSE` kind 0 relatif terhadap layar terpilih.** Host
     memetakannya ke desktop virtual (`MOUSEEVENTF_VIRTUALDESK`). Gerak relatif
     ditahan di dalam layar terpilih; bila kursor sedang di layar lain, ia
     dipindah ke tengah layar terpilih dulu.
  5. **Secure desktop selalu layar utama.** Saat terkunci gambar dan input
     memakai layar utama, lalu kembali ke pilihan setelah unlock.
  6. **Layar terpilih hilang → layar utama**, dan viewer diberi daftar baru.
     Pilihan tetap diingat: monitor juga "hilang" saat sekadar tidur, dan
     begitu muncul lagi tampilan kembali ke sana.
  7. `VIDEO_CONFIG` dikirim setiap kali ukuran frame berubah, apa pun sebabnya
     (ganti layar, lock, resolusi), bukan hanya setelah `VIDEO_OPTIONS`.
- Konsekuensi:
  - Positif: bandwidth tetap satu layar; viewer lama tetap bekerja tanpa perubahan.
  - Negatif: `ALL_MSG_TYPES` 29 → 31; host mengecek daftar layar tiap 2 detik.
  - Tanpa dependensi baru (fitur `Win32_UI_HiDpi` dari crate `windows` yang sudah
    dipakai; koordinat harus dalam piksel fisik).
- Alternatif yang ditolak:
  - Semua layar dalam satu gambar: terlalu kecil di HP dan bandwidth berlipat.
  - `ClipCursor` untuk menahan kursor: ikut membatasi mouse orang di depan PC.
  - Menambah field ke `VIDEO_OPTIONS`/`AUTH_OK`: v1 menolak byte berlebih, jadi
    merusak versi lama.
