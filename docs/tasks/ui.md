# U-1 — Jendela host memakai Wekanz Design System

**Status: selesai (2026-12-16).** ADR: `docs/adr/0006-host-ui-design-system.md`.

- [x] Token `tokens.css` (terang + gelap) dipetakan ke sRGB/GDI; tema mengikuti
      Windows (`AppsUseLightTheme`) + override uji `DESKMATE_THEME`.
- [x] Jendela custom-chrome: Titlebar 36px (mark, "Wekanz Deskmate", "Host",
      `v0.1.0`), tombol jendela 36px-nya 40×40 (minimize/maximize/close, close
      merah saat hover), sudut kotak (DWMWCP_DONOTROUND), drag via HTCAPTION.
- [x] Komponen: Stat (ID 9 digit 40px + Salin), Card Password (Input + Simpan +
      badge Tersimpan/Belum diatur + hint error), Card Sesi (badge
      Aktif/Siaga + Stop Sesi), Card Host (Checkbox "Mulai dengan Windows" +
      Keluar), StatusBar (dot tone + pesan + "Sesi 0/1").
- [x] Font Inter + Geist Mono di-bundle (OFL) dan didaftarkan per-proses;
      berat 500/600 memakai nama keluarga GDI "Inter Medium"/"Inter SemiBold".
- [x] DPI per-monitor V2 + `WM_DPICHANGED` (skala, font, posisi EDIT).
- [x] Perilaku: ✕ sembunyi ke tray; Keluar menghentikan host; peluncuran kedua
      exe memunculkan jendela yang sama (WM_APP+2); tray dobel-klik tetap.
- [x] Tanpa jendela konsol di mode GUI (`windows_subsystem`), CLI tetap bisa
      mencetak (AttachConsole).
- [x] `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`,
      `cargo test --workspace` hijau; bukti di
      `docs/test-evidence/u-1-host-ui.txt`.
- [x] U-2: dialog consent + menu tray kanan (lihat bagian U-2 di bawah).

Catatan bukti: pengujian interaksi memakai `PostMessage` WM_LBUTTONDOWN/UP ke
HWND (klik window-relatif) — alat capture desktop sempat memindahkan/menimkan
jendela saat mengambil gambar sehingga klik tidak dipakai untuk uji.

# H-10 — Indikator "sedang dikendalikan"

**Status: selesai (2026-12-16).** Bukti: `docs/test-evidence/h-10-indicator.txt`.

- [x] `indicator.rs` (lintas-platform): state `Ready`/`Controlled`, tooltip, ikon 32×32.
- [x] Tray: ikon hijau → merah (inti putih) + tooltip saat `is_busy()`; `NIM_MODIFY` tiap tick 500 ms.
- [x] Test: unit (6) + smoke UI nyata Ready → Controlled → Ready.
- [x] Overlay di layar: lencana merah "Remote control active" di tengah atas layar utama selama sesi (selalu di atas, tidak mengambil fokus, klik menembus). `ui/win_ui/overlay.rs`; muncul/hilang dalam satu tick 500 ms mengikuti `is_busy()`.

# H-7 — Whitelist ID remote

**Status: selesai (2026-12-16).** Bukti: `docs/test-evidence/h-7-allowlist.txt`.

- [x] `allowlist.rs`: `allowed_ids.txt`, kosong/tak ada = terbuka, rusak = tolak semua.
- [x] Pemeriksaan di `session.rs` memakai ID dari kunci terbukti, sebelum verifikasi password.
- [x] `SessionOutcome::NotAllowed` (log `rejected`), viewer menerima `AUTH_FAILED{rejected}`.
- [x] 5 unit + 4 test integrasi.
- [x] UI untuk mengedit daftar: tombol "Allowed devices" di kartu Host (lihat bagian H-7c di bawah).
- [x] `HELLO.viewer_id` tidak lagi dipercaya: setelah kunci Noise terbukti, ID pakai turunan `viewer_pubkey` untuk semua hasil sesi, log, dan dialog persetujuan (ID klaim hanya dipakai untuk hasil sebelum bukti kunci: versi, sibuk, SPAKE).

# U-2 — Dialog consent + menu tray

**Status: selesai (2026-12-16).** ADR-0006 (tambahan U-2). Bukti:
`docs/test-evidence/u-2-consent-tray.txt`.

- [x] Dialog consent di design system: ID berkelompok, progress + hitung mundur, Tolak/Terima.
- [x] Tidak ada pintasan Terima; Esc / tutup / habis waktu = tolak.
- [x] Menu klik kanan tray: status, Buka jendela, Stop sesi (hanya saat ada sesi), Keluar.
- [x] `prompts.rs` (model teks + menu, diuji), `paint_button` dipakai bersama.
- [x] Diuji dengan klik kanan sungguhan pada ikon tray (2026-12-17): menu native "ID 104 678 989 · Ready", Open window / Stop session (redup saat tidak ada sesi) / Quit; Open window menampilkan kembali jendela yang tersembunyi, Quit menghentikan host. Dialog consent: Accept/Deny sungguhan, auto-deny 30 s; bukti di `docs/test-evidence/ui-remaining-2026-12-17.txt`.

# V-10 — Riwayat koneksi (Android)

**Status: selesai (2026-12-16).** Bukti: `docs/test-evidence/v-10-history.txt`.

- [x] `app/lib/src/host_history.dart`: model (maks 5, terbaru dulu, tanpa duplikat) + widget daftar.
- [x] `main.dart`: history.txt, migrasi dari last_host.txt, ketuk mengisi ID, X menghapus.
- [x] 9 test Dart; `flutter analyze` bersih.
- [x] Dicoba di HP fisik: migrasi, connect, history.txt tertulis (ketuk/X belum).
- [ ] Belum: APK release baru (`dist/` masih build lama).

# UI language — professional English

**Status: selesai (2026-12-16).** Keputusan pemilik: seluruh teks yang tampil ke pengguna memakai bahasa Inggris profesional.

- [x] Host Windows (`ui.rs`, `prompts.rs`, `indicator.rs`, pesan `main.rs`): jendela, dialog persetujuan, menu/tooltip tray.
- [x] App Android (`main.dart`, `host_history.dart`, `remote_video.dart`): layar connect, status, pesan galat, tooltip.
- [x] Pesan galat viewer (`describe`, `ViewerError`) dan CLI viewer/server diinggriskan (sebelumnya campur Indonesia, melanggar konvensi `Display` = Inggris).
- [x] Tes yang menegaskan teks ikut diperbarui; `cargo test/clippy/fmt` dan `flutter analyze/test` bersih.
- [x] PRD X-5 diubah (2026-12-16): UI hanya bahasa Inggris profesional; file terjemahan dan pilihan bahasa tidak diperlukan.
- [x] Host dibangun ulang (`dist/deskmate-host.exe`) dan jendelanya dilihat: tidak ada teks terpotong; ID tetap 104678989, password tetap tersimpan. Menu tray, dialog persetujuan, dan tema terang belum dilihat ulang; APK release belum dibangun ulang.
- Komentar kode dan dokumen `docs/` tetap berbahasa Indonesia.

# H-7c — Jendela "Allowed devices" (edit allowlist dari UI)

**Status: selesai (2026-12-16).** Bukti: `docs/test-evidence/h-7c-allowed-devices.txt`.

- [x] `allowlist.rs`: `ids/with_added/with_removed/render/save/load_for_edit`, `normalize_input` (`123 456-789` → `123456789`); daftar kosong = terbuka (berkas dihapus), tulis lewat berkas sementara + rename.
- [x] `logbook.rs`: `recent_viewers` — ID dari `sessions.log`, terbaru dulu, tanpa duplikat; jadi saran "Recently seen".
- [x] `ui/win_ui/devices.rs`: jendela modeless (milik jendela host): daftar + tombol Remove, kolom input (Enter = Add, Esc = tutup), saran "Recently seen" + Add, scroll mouse-wheel, tombol Done. Setiap perubahan langsung ditulis; sesi baru membaca ulang berkas, jadi berlaku untuk koneksi berikutnya.
- [x] Berkas rusak: tidak ditimpa. Jendela menampilkan galatnya, semua perangkat ditolak (fail closed, sama seperti host), edit diblokir sampai "Clear list".
- [x] Tombol "Allowed devices" di kartu Host (kiri, sejajar Quit).
- [ ] Catatan: sesi yang sedang berjalan tidak diputus saat perangkatnya dihapus (berlaku untuk koneksi baru).
- [x] App Android menampilkan ID perangkatnya sendiri ("This device", tombol salin) lewat FFI `device_id`, jadi pemilik host bisa memasukkannya ke "Allowed devices" tanpa menunggu "Recently seen".
- [x] Diuji 2026-12-17: tema terang (`DESKMATE_THEME=light`, tangkapan layar jendela), DPI 125/150/200% (simulasi WM_DPICHANGED + rect saran, tangkapan layar; teks/kontrol tidak terpotong), klik mouse sungguhan (tray menu, dialog consent Accept/Deny). Bukti: `docs/test-evidence/ui-remaining-2026-12-17.txt`.

# Build ulang rilis (2026-12-16)

- `dist/deskmate-host.exe`: release, server 43.129.52.52 + pubkey ter-pin di-bake; memuat lencana H-10, jendela "Allowed devices".
- `dist/WekanzDeskmate-0.1.0-release.apk`: release, ditandatangani v2 (apksigner OK; kunci debug, seperti build rilis sebelumnya), `.so` memuat server+pubkey, kartu "This device", pesan penolakan netral.
- Diverifikasi end-to-end: APK release terpasang di HP fisik -> terhubung ke host baru lewat VPS (sessions.log: accepted), lencana "Remote control active" muncul di layar PC selama sesi.
- Catatan: APK masih bertanda tangan kunci debug; untuk distribusi sungguhan perlu keystore rilis.

# Bugfix: layar hitam setelah Win+L + unlock (2026-12-16)

Laporan pemilik: saat sesi Android berjalan lalu Win+L, tampilan di HP menjadi hitam dan tetap hitam walau PC sudah di-unlock.
- **Sebab:** setelah helper SYSTEM mengambil alih (layar kunci), `HybridCapture` hanya bertanya ke helper. Helper memakai DXGI yang hanya melapor saat ada perubahan, jadi setelah unlock ia terus menjawab "Timeout" (tak ada perubahan) dan host tidak pernah kembali ke capture desktop biasa.
- **Perbaikan (`capture.rs`):** tiap 400 ms saat helper Timeout, host mencoba capture lokal; bila menghasilkan frame (desktop biasa kembali) host berpindah kembali. Routing input kini mengikuti state capture (tanpa flag `locked` yang menempel). Dibuat trait `SecureDesktop` agar bisa diuji dengan tiruan.
- **Tes:** `the_viewer_gets_the_normal_desktop_back_after_an_unlock` (gagal tanpa perbaikan: "still black 2 s after the unlock"; lulus dengan perbaikan), `input_follows_the_desktop_the_capture_is_on`.
- [x] Diverifikasi di mesin nyata oleh pemilik (2026-12-16, Win+L dan unlock dari sesi HP; rincian di butir-butir di bawah).
- Putaran 2 (laporan: hitam sesekali, lalu latensi >10 s saat terkunci): frame pertama dipaksa setelah reinit, satu penghitung frame lintas lock/unlock, dan resolusi/kualitas pilihan viewer kini diteruskan ke helper layar kunci (sebelumnya 2560x1440 mentah lewat relay). host.log ditambahkan. Belum diverifikasi di mesin nyata.
- Klik trackpad (laporan: mode touch bisa klik, trackpad tidak): ketukan kini dideteksi dari event pointer mentah (Listener, tidak ikut arena gesture) dan tombol tekan/lepas dirantai agar urutannya terjamin. Bukti di HP fisik: 3 ketukan di mode trackpad = 6 event mouse di host.log, 0 gagal. Host: 584 event masuk, 0 gagal (jalur host sehat).
- Layar kunci berkedip antara "PC is locked" dan "back on the normal desktop" tiap 1-3 s (password screen tidak bergerak): capture lokal memberi frame basi saat masih terkunci. Kini kembali ke desktop biasa hanya bila desktop input memang "Default" (OpenInputDesktop), bukan karena capture lokal berhasil. Test a_stale_normal_desktop_frame_does_not_end_the_lock_screen gagal tanpa perbaikan.
- Layar password (Winlogon) macet dan menolak input: host.log mencatat `SendInput (secure desktop) injected 0 of 1 events (error 5)`. Akar: `lock_input.rs` membuka desktop tanpa hak akses, sedangkan SendInput butuh `DESKTOP_JOURNALPLAYBACK`; input lewat helper tidak pernah jalan sejak F1-14b. Tiap penolakan juga memutus helper 2 s (sumber bolak-balik dan lag; frame basi di butir sebelumnya bukan sebab utamanya). Kini hak akses diminta, penolakan tidak memutus koneksi, dan handle desktop tidak bocor per event. Test: `the_desktop_handle_carries_the_rights_sendinput_needs` (tanpa perbaikan gagal dengan error 5 yang sama), `a_refused_input_does_not_interrupt_the_lock_screen_picture`. Diuji pemilik di mesin nyata (Win+L, build 23:40): dilaporkan berhasil; host.log: 1358 event mouse, 0 gagal (sebelumnya 886 gagal).
- Kurang halus setelah lock: di uji yang sama host.log tidak pernah mencatat "back on the normal desktop", jadi gambar tetap lewat helper sampai sesi berakhir. Dugaan sebab (cocok dengan log, belum terbukti langsung): duplikasi DXGI lokal yang terbuka di sekitar lock diam terus. Kini capture lokal dilepas saat lock dan setelah tiap probe gagal, lalu dibuka baru; alasan probe gagal dicatat di log. Sesi yang dimulai saat PC terkunci juga bisa kembali (dulu capture lokalnya gagal permanen). Encoding hex frame helper memakai tabel: sebelumnya ~29 ms/frame vs ~21 ms lokal, sesudahnya setara lokal (mesin yang sama, layar berisi video, jadi angkanya kasar). Test: `a_capture_that_went_silent_during_the_lock_is_opened_anew` (gagal tanpa perbaikan), `a_suspended_dxgi_source_comes_back_with_a_frame`. Diuji pemilik (build 23:49): host.log 16:53:17 terkunci, 16:53:24 terbuka, 16:53:25 "back on the normal desktop"; 523 event mouse, 0 gagal. Belum diuji: sesi yang dimulai saat PC sudah terkunci.
