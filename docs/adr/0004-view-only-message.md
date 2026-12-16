# ADR-0004 — `VIEW_ONLY` (0x0404) untuk penolakan input di sisi host

- Status: Diterima (2026-12-16)
- Konteks: PRD V-11 meminta toggle view-only yang "membuat host menolak input
  injection". F2-7 awalnya hanya menegakkan di sisi viewer (app tidak mengirim
  input), sehingga host tetap akan mengeksekusi input bila ada pesan nyasar
  (mis. dari viewer versi lama atau bug di app).
- Keputusan: tambah satu pesan protokol `VIEW_ONLY` (`0x0404`, reliable,
  viewer → host, terenkripsi setelah `AUTH_OK`) berisi `enabled: u8`. Host
  menyimpan flag per sesi; selama `enabled != 0`, host mengabaikan
  `INPUT_MOUSE`, `INPUT_KEY`, dan `INPUT_TEXT` (tidak memanggil input sink),
  tetapi tetap streaming video dan menjawab PING. Default setelah `AUTH_OK`:
  input aktif. Tidak ada ack dari host.
- Konsekuensi:
  - Positif: host benar-benar menolak injeksi; viewer baru tetap kompatibel
    dengan host lama (host lama mengabaikan tipe pesan tak dikenal / tidak
    menerima flag sehingga tetap mengizinkan input — perilaku aman untuk sesi
    normal).
  - Negatif: viewer lama tidak tahu view-only; toggle di app lama tetap hanya
    lokal. Dokumen protokol harus diperbarui bersamaan (`docs/protocol.md`
    §3.4 dan §5.9b) dan tabel `ALL_MSG_TYPES` (27 → 28).
  - Mitigasi: tes integrasi host `view_only_makes_the_host_ignore_input_until_cleared`
    (input sebelum → masuk; saat aktif → tidak masuk; setelah dimatikan → masuk
    lagi), plus `send_view_only` di API viewer/mobile.
- Alternatif yang ditolak:
  - Pesan baru dengan konfirmasi (host → viewer ack): menambah state mesin dan
    belum ada UI yang membutuhkannya.
  - Menitipkan flag di `VIDEO_FEEDBACK`: menyalahgunakan pesan metrik video dan
    bisa hilang karena feedback bersifat datagram.
