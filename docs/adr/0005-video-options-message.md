# ADR-0005 — `VIDEO_OPTIONS` (0x0205) untuk memilih resolusi stream

- Status: Diterima (2026-12-16)
- Konteks: layar host 2560×1440 bikin setiap frame JPEG ~300 KB; di HP (relay
  VPS) hasilnya ~8 fps dan latensi tinggi. Kak minta fitur pilih resolusi dari
  sisi Android. Host sudah punya `--fps/--quality` saat start, tapi keputusan
  per-sesi harus bisa diambil viewer tanpa restart host.
- Keputusan: tambah pesan protokol `VIDEO_OPTIONS` (`0x0205`, reliable,
  viewer → host, terenkripsi setelah `AUTH_OK`) berisi `max_edge: u16`
  (sisi terpanjang frame dalam piksel; 0 = native) dan `quality: u8`
  (25..85; 0 = pakai setelan host saat ini). Host memanggil
  `capture.set_max_edge(max_edge)` — capture tetap membaca surface native,
  frame di-downscale bilinear sebelum encode JPEG (rasio aspek tetap, dimensi
  dibulatkan ke bawah ke angka genap). Bila ukuran output berubah host
  mengirim `VIDEO_CONFIG` baru. Default: native.
- Konsekuensi:
  - Positif: viewer bisa menukar fps/latensi tanpa restart host; capture native
    tidak berubah sehingga kualitas maksimum tetap tersedia saat diminta.
  - Negatif: `ALL_MSG_TYPES` 28 → 29, dokumen protokol §3.2/§5.4b
    diperbarui; downscale menambah beban CPU host ~beberapa ms per frame;
    rotasi layar non-0 melewati jalur composite cursor (didukung sejak MM-2, ADR-0007).
  - Mitigasi: tes unit `scale_bgra` (warna solid, salinan 1:1, rata-rata
    bilinear), `scaled_size` (rasio aspek, genap), dan tes integrasi host
    `video_options_resizes_the_stream` (minta 1280 → frame berikutnya 1280×720
    dan `VIDEO_CONFIG` baru dikirim).
- Alternatif yang ditolak:
  - Flag CLI host `--max-edge`: butuh restart host saat Kak ganti resolusi dan
    tak bisa dipilih dari HP.
  - Kirim resolusi lewat `VIDEO_FEEDBACK`: pesan itu metrik datagram; bisa
    hilang dan bukan permintaan.
  - Re-encode di viewer (decode + scale di Android): tetap menerima 300 KB per
    frame lewat relay — tidak menyelesaikan masalah bandwidth/latensi.
