# Fase 2 — Viewer Android

Tujuan fase: aplikasi Android bisa connect ke host Windows dan mengontrolnya — setara viewer Windows (V-2..V-7 di PRD §7.2), lewat `deskmate-server` di VPS.

**Selesai bila:** aplikasi Android (Flutter) connect ke host Windows dengan fungsionalitas setara viewer Windows:
- V-2 video remote tampil, orientasi benar
- V-3 sentuh: tap = klik kiri, geser = mouse move, pinch = zoom display
- V-4 keyboard teks terkirim (backspace, enter, tab)
- V-5 tombol modifier (Ctrl, Alt, Shift, Win)
- V-6 tombol khusus (Esc, Tab, Del)
- V-9 disconnect + auto-reconnect (< 2 s menutup sesi di host)
- V-12 landscape & fullscreen

Stack (sudah diputuskan, lihat skill brief): **Flutter satu codebase** + **Rust core lewat `flutter_rust_bridge` v2** + slice Kotlin kecil bila perlu (Fase 2 viewer belum butuh MediaProjection/AccessibilityService).

---

## F2-0 — Toolchain Android + Flutter ✅ (2026-12-16)

- **Tujuan:** `flutter doctor` hijau dan bisa `flutter build apk`.
- **Keadaan PC (2026-12-16):** Android SDK di `C:\Users\USER\AppData\Local\Android\Sdk` (platforms 34–37, build-tools 35/36, NDK 28.2.13676358, platform-tools/adb ada), Java 21 ada, rustup target Android (`aarch64-linux-android`, `armv7-linux-androideabi`, `i686-linux-android`, `x86_64-linux-android`) terpasang.
- **Selesai:** Flutter 3.50.3 (Dart 3.14.3) di-extract ke `C:\flutter` (+ `C:\flutter\bin` ditambahkan ke PATH user), `flutter config --android-sdk` diset, `cmdline-tools` (17093898) dipasang di `Sdk\cmdline-tools\latest` + lisensi diterima, `cargo-ndk 4.1.2` terpasang. `flutter doctor` → **No issues found!**

## F2-1 — Scaffold aplikasi Flutter di repo ✅ (2026-12-16)

- **Tujuan:** satu proyek Flutter di repo yang sama dengan core (PRD X-2: build Windows & Android dari repo yang sama).
- **Selesai:** `app/` dibuat via `flutter create --org id.wekanz --project-name deskmate --platforms android app`; `applicationId`/`namespace` = `id.wekanz.deskmate`; `minSdk = 26`; label aplikasi `Wekanz Deskmate`; izin `android.permission.INTERNET` di manifest utama; deskripsi pubspec diisi. `flutter build apk --debug` sukses (`app-debug.apk`, 151 MB). Belum ada HP tersambung adb saat scaffold.
- **Acceptance:** `flutter build apk --debug` sukses ✅; `adb install` di HP menyusul.

## F2-2 — Jembatan Rust: `flutter_rust_bridge` v2 ✅ (2026-12-16)

- **Tujuan:** Dart bisa memakai `ViewerSession`/`ConnectConfig` dari `deskmate-viewer` + `deskmate-core` tanpa menulis ulang protokol di Dart.
- **Selesai:** crate `crates/deskmate-mobile` (cdylib+rlib) — `src/api.rs` (wrapper FRB: `resolveServerConfig`, `connectViewer`, `MobileViewer` dengan `tick`/`nextFrame`/`sendText`/`sendClick`/`close`/`stats`/`displaySize`; tipe `MobileFrame`, `MobileStats`, `MobileServerConfig`), `src/frb_generated.rs` dari `flutter_rust_bridge_codegen 2.13.0` (`app/flutter_rust_bridge.yaml`, `dart_output: lib/src/rust`, `type_64bit_int: true`); Dart hasil ada di `app/lib/src/rust/`.
- **Config (aturan 5 tetap):** `deskmate_core::config::resolve_with_local_config(Option<&str>)` baru agar Android bisa memberi teks `config.toml` dari folder app-private; env/build-default tidak berubah.
- **Storage Android:** MethodChannel `deskmate/storage` → `filesDir` (MainActivity.kt), dipakai Dart untuk path `identity.key` + `config.toml` opsional.
- **Build `.so`:** `cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o app/android/app/src/main/jniLibs build --release -p deskmate-mobile` → 3 `.so` (1.4M / 945K / 1.6M); `jniLibs/` di-gitignore.
- **UI awal:** `app/lib/main.dart` — `RustLib.init()`, tampil server config, form ID (9 digit) + password, Connect/Disconnect, status + statistik; `flutter analyze` bersih, widget test lulus, `flutter build apk --debug` sukses (188 MB).
- **Bukti:** (1) `cargo test -p deskmate-mobile` → 3 lulus (validasi ID, resolve config, sesi host↔viewer loopback: frame, `send_text`/`send_click`, stats, `close`). (2) Integration test di emulator `Pixel_10_Pro_XL` (x86_64): `flutter test integration_test/connect_smoke_test.dart -d emulator-5554 --dart-define=...` → **All tests passed!** Dart→FFI→`connectViewer` ke host Windows (via server lokal `10.0.2.2`), terima frame, `close()`; log host `session ... accepted (password_only / bye 0)`.
- **Temuan blocker (2026-12-16, sudah teratasi):** rute VPS sempat gagal (`host is offline` / `10060`) karena firewall provider menutup **TCP 21117** dan **UDP 21116**. Setelah Kak membuka TCP 21117 + UDP 21116 di panel: server mencatat `registered id=104678989 …` (UDP) dan `relay: host 104678989 parked from 140.213.190.177` (TCP), lalu integration test Android lewat VPS lulus (lihat F2-3). Verifikasi cepat: `nc -z 43.129.52.52 21117` (TCP) + echo UDP 21116 dari PC.
- **Catatan:** `flutter_rust_bridge_codegen` di Windows butuh `rust_root` path absolut di `flutter_rust_bridge.yaml` (path relatif `../` memicu "prefix not found").

## F2-3 — Tampilan video MJPEG di Flutter ✅ (2026-12-16)

- **Tujuan:** frame JPEG dari host ditampilkan (V-2).
- **Selesai:** `app/lib/src/remote_video.dart` — `RemoteVideo` mendekode JPEG (`ui.instantiateImageCodec`) di luar build path, **latest-frame-wins** (frame lama dibuang saat decode masih jalan, tanpa antrean), menggambar via `RawImage`/`BoxFit.contain`, dan membuang `ui.Image` lama lewat post-frame callback. `main.dart` menampilkan video dalam `AspectRatio` sesuai ukuran host (`displaySize`), mencatat **latensi frame pertama** (`frame pertama X ms`) dan statistik sesi.
- **Bukti:** integration test di emulator (via **VPS**, bukan loopback): `flutter test integration_test/connect_smoke_test.dart -d emulator-5554 --dart-define=…` → **All tests passed**, log `first frame decode: 107 ms`; host mencatat `session 689594581 -> accepted (password_only / bye 0)` setelah 6 frame, server relay mencatat `bridging session … ↔ 0.0.0.0:21117`. Dengan demikian frame 2560×1440 dari host nyata ter-decode < 500 ms di Android (V-2).
- **Catatan:** `flutter analyze` bersih, widget test lulus, `flutter build apk --debug` sukses.

## F2-3b — Perbaikan framing: timeout tidak boleh memutus frame ✅ (2026-12-16)

- **Gejala:** sesi putus setelah 1–2 frame dengan `codec: bad envelope magic` (app Android dan viewer Windows CLI, lewat relay maupun proxy loopback).
- **Akar masalah:** `read_frame_timeout` memasang `SO_RCVTIMEO` untuk seluruh frame; bila budget 50 ms habis di tengah frame ~250 KB, byte yang sudah dibaca hilang dan pembacaan berikutnya mulai di tengah payload.
- **Perbaikan:** `deskmate_core::transport::tcp::read_frame_after_first` baru (pisah "baca byte pertama" dari "selesaikan frame"); `read_frame_timeout` hanya membatasi penantian byte pertama, sisanya blocking. Tes regresi `a_slow_frame_is_not_abandoned_mid_frame`.
- **Bukti:** viewer CLI via VPS 15 s → 120 frame (205 KiB rata-rata), 8.0 fps, 22372 fragmen, **0 dibuang** (sebelumnya mati di 1–2 frame). `cargo test --workspace` hijau (390 tes).

## F2-4 — Layar utama + sesi (V-1, V-8, V-10) ✅ (2026-12-16)

- **Selesai:** `app/lib/main.dart` — state machine `SessionState {idle, connecting, connected}`; form ID (validasi 9 digit + cek password kosong), ID terakhir disimpan ke `last_host.txt` dan diisi otomatis; layar sesi video penuh dengan dua chip overlay (kualitas `fps • Mbps • rtt ms` dihitung dari delta `stats()` tiap ≥500 ms, status `host • state • W×H • frame pertama`) + aksi AppBar (toggle chip, disconnect); error Rust diterjemahkan ke pesan manusiawi (offline/timeout/password/refused).
- **Bukti:** screenshot emulator: chip `2.0 fps • 3.1 Mbps • 37 ms` dan `host 104678989 • terhubung • 2560×1440 • frame pertama 8320 ms`, video desktop host tampil via relay VPS. `flutter analyze` bersih, 2 widget test lulus (termasuk validasi ID). Detail di `docs/test-evidence/f2-4-session-ui.txt`.
- **Temuan tersisa (untuk F2-8):** koneksi TCP parkir host yang idle ±5 menit di belakang NAT mati diam-diam → bridging berikutnya timeout walau host hidup. Perlu TCP keepalive / park heartbeat di host.

## F2-5 — Gestur sentuh → mouse (V-3, V-12) ✅ (2026-12-16)

- **Selesai:** `app/lib/src/remote_surface.dart` — `RemoteSurface` (LayoutBuilder + `BoxFit.contain` rect) memetakan sentuhan ke koordinat normal 0..65535; tap = klik kiri, geser satu jari = tekan → move → lepas, pinch dua jari = zoom tampilan lokal 1×–4× (chip `N.N×`, tanpa event mouse ke host). Chip overlay dibungkus `IgnorePointer`. `SessionState.connected` membuka orientasi landscape dan `immersiveSticky`; disconnect/sesi berakhir memulihkan portrait + `edgeToEdge`. API Rust baru: `ViewerSession::send_move`, `send_button` (dan `MobileViewer::send_move/send_button` + binding FRB).
- **Bukti:** kursor host bergerak sesuai regresi linear koordinat (tap 672,1580 → kursor 1280,568; pita video emulator y 1282..2038 = 1440 px host); mouse hook mencatat `WM_LBUTTONDOWN/UP` di (400,301) untuk tap dan down (410,307) → up (1144,701) untuk swipe; 3 widget test gestur lulus; screenshot landscape 2992×1344 immersive dengan chip `21.7 fps • 29.3 Mbps • 966 ms`. Detail di `docs/test-evidence/f2-5-gestures.txt`.
- **Catatan:** ScaleGestureRecognizer menang atas TapGestureRecognizer → tap dideteksi di `onScaleEnd` (tanpa gerakan) dan tombol baru ditekan setelah jari bergeser, supaya pinch tidak menjadi klik.

## F2-6 — Keyboard & tombol khusus (V-4, V-5, V-6) ✅ (2026-12-16)

- **Selesai:** `app/lib/src/key_input.dart` (pemetaan HID usage + `diffTypedText`); toolbar keyboard di layar sesi (dua baris: chip sticky Ctrl/Alt/Shift/Win + tombol Esc, Tab, Del, Enter, ⌫ + ikon keyboard) dengan toggle di AppBar; TextField tersembunyi yang di-diff → `INPUT_TEXT` / `INPUT_KEY`; modifier sticky berlaku satu-kali: mengetik huruf saat modifier aktif mengirim `send_combo` (Ctrl+C, Alt+Tab), tombol khusus dengan modifier aktif juga combo. API Rust baru `ViewerSession::send_key`/`send_combo` (+ `MobileViewer`, binding FRB).
- **Bukti:** teks `halo dunia` diketik lewat keyboard Android masuk persis ke TextBox host (hook host mencatat `VK_PACKET` per karakter); hook mencatat Esc `0x1B`, Tab `0x09`, Alt+Tab (`LMenu 0xA4` + `Tab` down/up, Alt dilepas), Ctrl+C (`LCTRL 0xA2` + `C 0x43`); clipboard Edge terisi saat Edge foreground. `flutter analyze` bersih, 9 tes Flutter lulus, workspace Rust hijau. Detail di `docs/test-evidence/f2-6-keyboard.txt`.

## F2-7 — Mode trackpad + view-only (V-7, V-11) ✅ (2026-12-16)

- **Selesai:** `app/lib/src/trackpad_surface.dart` (`TrackpadSurface`: geser satu jari = MOVE_REL dengan gain `hostWidth/lebar surface`, tap = klik di posisi kursor, dua jari = scroll kelipatan 120); toggle mode trackpad & view-only di AppBar; chip status menampilkan `trackpad` / `lihat saja`; guard `_viewOnly` mematikan semua pengiriman input (mouse, trackpad, scroll, keyboard, tombol khusus). API Rust baru `send_move_rel` / `send_scroll` (+ `MobileViewer`, binding FRB).
- **Bukti:** hook mouse host (hanya event injected) — mode trackpad: tap hanya `BD/BU` di posisi kursor, geser = rangkaian `M` relatif; view-only: tap + swipe = **0 byte** event, lalu normal lagi setelah dimatikan; 3 widget test trackpad lulus; `flutter analyze` bersih, 12 tes Flutter lulus, workspace Rust hijau. Detail di `docs/test-evidence/f2-7-modes.txt`.
- **Catatan:** view-only ditegakkan di sisi viewer (app tidak mengirim input) **dan** di sisi host lewat pesan protokol baru `VIEW_ONLY` (`0x0404`, ADR-0004) — host mengabaikan `INPUT_MOUSE/KEY/TEXT` selama `enabled != 0`; toggle di app ikut mengirim `send_view_only`. Tes integrasi host `view_only_makes_the_host_ignore_input_until_cleared` lulus; `ALL_MSG_TYPES` 27 → 28, docs/protocol.md §3.4 + §5.9b diperbarui.

## F2-8 — Disconnect & auto-reconnect (V-9) ✅ (2026-12-16)

- **Selesai:** tombol disconnect mengirim `BYE` (host menutup sesi dalam **514 ms**); putus jaringan → state `reconnecting` dengan tiga percobaan backoff **3 s → 10 s → 25 s**, berhasil menyambung ulang tanpa intervensi (uji airplane mode 12 s: relay bridging lagi 11 s setelah jaringan kembali); bila gagal semua → form dengan pesan `Host sedang melayani sesi lain…` (kata `busy` kini diterjemahkan); `_manualDisconnect` mencegah auto-reconnect saat user menekan disconnect. Tambahan: keepalive TCP (`SIO_KEEPALIVE_VALS`, 15 s/3 s) pada soket parkir host (`Host::park_once`) supaya NAT tidak memutus idle 5 menit.
- **Bukti:** log host `viewer … sent BYE (code 0)` 514 ms setelah tap; log relay `session … closed` → `bridging session …` setelah airplane off; screenshot `host 104678989 • terhubung`. Detail di `docs/test-evidence/f2-8-reconnect.txt`. `flutter analyze` bersih, 12 tes Flutter lulus, `cargo clippy -D warnings` bersih. Catatan: uji idle > 5 menit untuk keepalive belum dijalankan (menyusul di F2-9).

## F2-9 — Uji end-to-end Android → Windows via VPS (emulator) ✅ (2026-12-16)

- **Tujuan:** HP/emulator Android mengontrol PC Windows lewat `deskmate-server` di VPS, item V-2..V-12 terverifikasi.
- **Selesai:** dijalankan di emulator `Pixel_10_Pro_XL` (x86_64, 1344×2992), host Windows 2560×1440, lewat relay VPS; identitas viewer emulator `610116813`. Sesi 166 dan 395 frame, BYE tercatat di log host (tombol disconnect AppBar), relay VPS `bridging session …`. Ringkasan V-2..V-12 dan bukti per item ada di `docs/test-evidence/f2-9-e2e-emulator.txt`.
- **Keterbatasan:** belum ada HP fisik terpasang — bukti diambil di emulator resmi sesuai keputusan Kak; latensi frame pertama sempat 1–40 s (ternyata bukan warm-up capture — akar masalah + perbaikan di F2-10); keepalive idle > 5 menit belum diuji di run ini.
- **Status fase:** seluruh item F2-0..F2-10 ✅ (bukti di `docs/test-evidence/f2-*.txt`), kecuali catatan emulator di atas.

## F2-10 — Frame pertama cepat (DXGI primed) ✅ (2026-12-16)

- **Masalah:** sesi pertama kadang menunggu 1–40 s sebelum frame pertama muncul; hipotesis awal "warm-up capture DXGI" ternyata salah — viewer CLI mengukur 100–150 ms pada host dingin, sementara app Android 4,5–12,4 s pada layar host statis.
- **Akar masalah:** `DxgiCapture::grab_with` mengembalikan `Timeout` setiap kali `LastPresentTime == 0 && AccumulatedFrames == 0`, termasuk **akuisisi pertama** setelah `DuplicateOutput`. DXGI memang menyerahkan gambar desktop saat ini pada akuisisi pertama walau tak ada perubahan yang dipresentasikan — frame itu dibuang, jadi viewer menunggu sampai ada gerakan di layar host.
- **Perbaikan:** `crates/deskmate-core/src/capture/windows.rs` — akuisisi pertama (`frame_seq == 0`) dipakai walau kedua penghitung nol; bila resource tetap `None` pada akuisisi pertama → `Timeout` seperti sebelumnya.
- **Bukti:** 6 siklus connect → disconnect di emulator (layar host statis): frame pertama **299, 336, 360, 374, 384, 535 ms** (byte tiba 218–419 ms, decode 86–155 ms); sebelum perbaikan siklus yang sama memberi 4 470 ms dan 12 358 ms. Detail di `docs/test-evidence/f2-10-first-frame.txt`. `cargo fmt --check` bersih, `cargo clippy -D warnings` bersih, `cargo test --workspace` hijau, `flutter analyze` bersih, 12 tes Flutter lulus.

## F2-10b — Frame pertama di app (RemoteVideo initState) + APK release ✅ (2026-12-16)

- **Masalah:** APK release di install bersih (default server dari build-time compile) tetap bisa menampilkan `menunggu frame…` 10–20 s walau host sudah mengirim frame pertama ~1 s setelah sesi mulai.
- **Akar masalah:** `RemoteVideo` hanya mulai decode di `didUpdateWidget`; bila frame pertama tiba sebelum UI sesi dibangun, widget dibuat dengan `jpeg != null` tapi `initState` tidak men-decode → placeholder bertahan sampai frame berikutnya (layar host statis = bisa lama/tak terhingga). Bukan penyebab capture host.
- **Perbaikan:** `app/lib/src/remote_video.dart` — `initState` memulai `_drain()` bila `widget.jpeg != null`; tes regresi `app/test/remote_video_test.dart` (gagal tanpa fix). Instrumentasi `debugPrint` sementara (app + host) sudah dihapus.
- **Bukti:** `frame arrived 561 ms → decoded 701 ms` (dengan instrumentasi); APK final: chip `frame pertama 620 ms` dan `602 ms` pada dua sesi berturut-turut di emulator. Detail di `docs/test-evidence/f2-10b-first-frame-app.txt`.
- **APK release:** `app-release.apk` 49,6 MB universal (arm64-v8a + armeabi-v7a + x86_64), `apksigner verify` v2 OK, server default `43.129.52.52:21116/21117` + pubkey ter-pin di-bake lewat `DESKMATE_DEFAULT_*` saat `cargo ndk … build --release -p deskmate-mobile`; install bersih tanpa `config.toml` langsung menampilkan baris server yang benar dan connect sukses. `flutter analyze` bersih, 13 tes Flutter lulus, `cargo fmt/clippy` bersih.

## F2-11 — Kursor terlihat di video (DXGI pointer shape) ✅ (2026-12-16)

- **Masalah:** DXGI Desktop Duplication tidak menyertakan kursor di gambar; di Android kursor tak pernah tampak.
- **Selesai:** `DxgiCapture` membaca `info.PointerPosition` + `GetFramePointerShape`; `composite_pointer` menggambar shape (COLOR alpha-blend, MONOCHROME AND/XOR, MASKED_COLOR) ke buffer BGRA sebelum encode; perpindahan kursor saja menghasilkan frame (staging di-pack ulang → `pointer_dirty`).
- **Bukti:** `SetCursorPos (1200,700)` di host → screenshot emulator memperlihatkan panah putih Windows di atas browser; sebelumnya tanpa panah. Tes: `composite_pointer_blends_a_color_shape`, `composite_pointer_draws_a_monochrome_shape`.
- **Batasan:** compositing di-skip saat rotasi layar ≠ 0.

## F2-12 — Pilih resolusi stream dari Android ✅ (2026-12-16)

- **Masalah:** layar 2560×1440 dikirim penuh (~300 KB/frame) → ~8 fps di HP; Kak minta pilihan resolusi.
- **Selesai:** pesan protokol `VIDEO_OPTIONS` (0x0205, ADR-0005) `max_edge: u16` + `quality: u8`; host `capture.set_max_edge` → `scaled_size` (aspek tetap, dimensi genap) + `scale_bgra` bilinear (fixed-point 16.16); host kirim `VIDEO_CONFIG` baru saat ukuran berubah. App: ikon `aspect_ratio` di AppBar → menu `Asli / 1920 × 1080 / 1280 × 720 / 854 × 480`; pilihan dikirim `viewer.setVideoOptions(maxEdge:, quality: 0)`, diulang setelah (re)connect, `_videoW/_videoH` ikut ukuran frame.
- **Bukti:** pilih 1280×720 → log host `viewer … set video options: max_edge=1280 quality=0 -> 1280x720`; chip `host 645316455 • terhubung • 1280×720`; sapu kursor 3 s → chip `30.0 fps • 16.4 Mbps • 82 ms` (native 2K ~8 fps). Tes: `scale_*` (3), `scaled_size_keeps_the_aspect_and_evens_out`, integrasi `video_options_resizes_the_stream` (64×48 → 32×24 → 64×48). Detail di `docs/test-evidence/f2-11-12-cursor-resolution.txt`.
- **Status:** `cargo test --workspace` hijau (core 300), `cargo clippy -D warnings` / `cargo fmt --check` bersih, `flutter analyze` bersih, 13 tes Flutter lulus; APK release & `dist/deskmate-host.exe` diperbarui.

## F2-13 — Latensi > 1 s: diagnosis + mitigasi ✅ (2026-12-16)

- **Pertanyaan:** apakah latensi >1000 ms karena performa VPS? **Bukan.** VPS idle (load 0.03, CPU 91% idle, eth0 errors/drops 0, qdisc backlog 0, server <1% CPU).
- **Akar masalah:** pada 2K, frame 206–300 KiB × 15 fps ⇒ 25–35 Mbit/s, uplink PC→VPS jenuh; PING/PONG berbagi koneksi TCP dengan video → RTT ikut antre (p95 86 → 305 → 961 → **1326 ms**). Di 1280×720: 30 fps 16,4 Mbit/s, rtt 82 ms.
- **Mitigasi:** default resolusi app = **1280×720** (disimpan di `max_edge.txt`; "Asli" tetap bisa dipilih); relay `TCP_NODELAY` (server Linux di-build ulang di VPS, backup `.bak.*`); host **single-instance** via `CreateMutexW "Local\\WekanzDeskmateHost"` supaya dua proses host tidak berebut slot parkir relay.
- **Bukti:** `docs/test-evidence/f2-13-latency.txt`; peluncuran host kedua tidak menambah proses (tetap 1); sesi pasca-restart server OK (frame pertama 119 ms, p95 60–80 ms).
- **Insiden:** sempat menyalin `deskmate-server.exe` (Windows) ke VPS → `Exec format error` ±15 s; dipulihkan dari backup lalu di-build ELF di VPS. Jangan salin exe Windows untuk server.
