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

## F2-2 — Jembatan Rust: `flutter_rust_bridge` v2 (belum)

- **Tujuan:** Dart bisa memakyai `ViewerSession`/`ConnectConfig` dari `deskmate-viewer` + `deskmate-core` tanpa menulis ulang protokol di Dart.
- **Rencana:** crate baru `crates/deskmate-mobile` (cdylib) yang membungkus `deskmate-viewer` (open session, next frame, send_text/send_click/pointer/key, tick, close) + `flutter_rust_bridge` codegen; build Android `cargo ndk -t arm64-v8a -t armeabi-v7a build --release` → copy `.so` ke `app/android/app/src/main/jniLibs/`.
- **Aturan repo tetap:** alamat server & pubkey hanya di modul `config` (`crates/deskmate-core/src/config.rs`); string `deskmate.wekanz.id` tidak muncul di file lain (kecuali docs/README). Untuk Android: default compile-time `DESKMATE_DEFAULT_SERVER` / `DESKMATE_DEFAULT_SERVER_PUBKEY` diset saat build Rust.
- **Acceptance:** Dart memanggil `connect(host_id, password)` → membuka sesi sungguhan ke host lewat VPS; unit test bridge di host PC (tanpa HP) lulus.

## F2-3 — Tampilan video MJPEG di Flutter (belum)

- **Tujuan:** frame JPEG dari host ditampilkan (V-2).
- **Rencana:** `ui.decodeImageFromList` / `Image.memory` untuk frame JPEG (codec=3 MJPEG; decoder Flutter/Skia dipakai — belum perlu MediaCodec). Frame terakhir disimpan, replan saat frame baru datang; `RepaintBoundary` + `RawImage`.
- **Acceptance:** frame tampil ≤ 500 ms setelah handshake; orientasi benar; tidak tearing.

## F2-4 — Layar utama + sesi (V-1, V-8, V-10) (belum)

- **Tujuan:** form: input ID (validasi 9 digit), password, tombol Connect; layar sesi: video + status + overlay kualitas (fps, bitrate, latensi) real-time.
- **Rencana:** state machine: disconnected → connecting → waiting consent → connected → reconnecting; simpan ID terakhir (shared_preferences/local).
- **Acceptance:** validasi format ID; status tampil benar; fps/latensi dari tick viewer.

## F2-5 — Gestur sentuh → mouse (V-3, V-12) (belum)

- **Tujuan:** tap = klik kiri, geser = mouse move (drag), pinch = zoom display (bukan zoom host); landscape & fullscreen (sembunyikan toolbar, immersive).
- **Rencana:** `GestureDetector`/`Listener`; koordinat layar dinormalisasi ke 65535 (protocol `INPUT_MOUSE`); `SystemChrome.setPreferredOrientations` + `setEnabledSystemUIMode(immersiveSticky)`.
- **Acceptance:** ketiga aksi terverifikasi di host (klik, move, zoom lokal).

## F2-6 — Keyboard & tombol khusus (V-4, V-5, V-6) (belum)

- **Tujuan:** ketikan teks (termasuk backspace, enter, tab) terkirim ke host; tombol modifier Ctrl/Alt/Shift/Win menempel (sticky); Esc/Tab/Del.
- **Rencana:** `InputMethod`/`TextField` tersembunyi dengan `TextInputAction` → `send_text`; tombol modifier bar; `INPUT_KEY` dengan HID usage (`input/hid_map.rs`).
- **Acceptance:** mengetik di kolom teks host persis sama; `Ctrl+C` dan `Alt+Tab` berfungsi; Esc & Tab berfungsi.

## F2-7 — Mode trackpad + view-only (V-7, V-11) (belum)

- **Tujuan:** dua mode input: sentuh langsung vs trackpad relatif; toggle view-only (host menolak input).
- **Acceptance:** kedua mode switchable; view-only tidak mengirim input.

## F2-8 — Disconnect & auto-reconnect (V-9) (belum)

- **Tujuan:** tombol disconnect menutup sesi di host < 2 s; putus jaringan → auto-reconnect (3 percobaan, backoff).
- **Acceptance:** host mencatat `bye`/sesi ditutup < 2 s; reconnect berhasil.

## F2-9 — Uji end-to-end Android → Windows via VPS (belum)

- **Tujuan:** HP Android sungguhan mengontrol PC Windows lewat `deskmate-server` di VPS (WAN), semua item V-2..V-12 terverifikasi.
- **Acceptance:** semua item V di atas lulus pada perangkat nyata; bukti dicatat di `docs/test-evidence/f2-*.txt`; log server bersih dari payload.
