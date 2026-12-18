# PRD — Wekanz Deskmate

| Field | Isi |
|---|---|
| **Produk** | Wekanz Deskmate |
| **Nama teknis / paket** | `wekanz-deskmate` · `id.wekanz.deskmate` |
| **Versi dokumen** | 1.0 (14 Desember 2026) |
| **Status** | Draft — siap dipakai sebagai brief coding agent |
| **Pemilik** | Kak (internal Wekanz) |
| **Jenis produk** | Alat pribadi / internal keluarga & tim (bukan produk komersial) |

---

## 1. Ringkasan

Wekanz Deskmate adalah aplikasi remote desktop untuk kebutuhan internal: **mengendalikan komputer Windows dari jarak jauh memakai perangkat Android** (juga antar-Windows untuk pengujian), dengan **akses tanpa pengawasan (unattended)** sebagai kemampuan wajib sejak MVP.

Kalau dijelaskan dalam satu kalimat:

> *"Dari HP Android, sambung ke komputer Windows di rumah/kantor lewat ID + password tetap, lihat layarnya, dan kendalikan seolah duduk di depannya."*

---

## 2. Masalah yang diselesaikan

| Masalah | Dampak |
|---|---|
| Perlu bantuan cepat ke komputer keluarga/tim tanpa harus di depan mesinnya | Harus menunggu orang di lokasi, atau pakai aplikasi pihak ketiga yang butuh akun cloud |
| Komputer sering ditinggal dalam keadaan terkunci / tanpa operator | Butuh akses unattended, bukan sekadar "minta izin tiap sesi" |
| Tidak ingin bergantung pada layanan komersial (batas waktu, harga, data lewat server orang lain) | Solusi sendiri, self-hosted, kendali penuh |

**Kenapa sekarang:** sudah ada core Rust + stack Flutter yang matang, dan ada server sendiri (VPS) untuk rendezvous/relay bila diperlukan.

---

## 3. Tujuan (Goals)

| # | Tujuan | Terukur |
|---|---|---|
| G1 | Menghubungkan Android → Windows hanya dengan ID + password, tanpa login akun | Sesi terbentuk < 5 detik di jaringan yang sama |
| G2 | Akses unattended | Komputer Windows bisa dikendalikan walau layar terkunci, tanpa persetujuan di sisi remote |
| G3 | Latensi cukup untuk dipakai kerja | Input-to-display < 150 ms di LAN; ≥ 24 fps pada 1080p |
| G4 | Aman secara default | Semua trafik terenkripsi end-to-end; relay tidak bisa membaca isi |
| G5 | Satu codebase UI + satu core | Satu repo, Flutter untuk Windows & Android, Rust untuk protokol/transport |

## 4. Non-tujuan (Out of scope — jangan dikerjakan di MVP)

- macOS, Linux, iOS, web client
- **Android sebagai host** (dikendalikan dari jauh) — fase 2, butuh MediaProjection + AccessibilityService
- Audio streaming, voice chat
- File transfer, clipboard sync dua arah
- Port forwarding / VPN / tunnel
- Akun cloud, billing, langganan, dashboard admin
- Wake-on-LAN
- Mode privasi (monitor dimatikan saat remote)
- Rekaman sesi

> Catatan untuk agent: daftar ini adalah **batas keras**. Jika sebuah tugas tampak membutuhkan salah satu item di atas, berhenti dan tanya, jangan implementasikan.

---

## 5. Pengguna & persona

| Persona | Kebutuhan |
|---|---|
| **Kak (operator)** | Dari HP atau laptop, sambung ke PC Windows rumah/kantor kapan saja untuk ambil file, jalankan sesuatu, atau perbaiki masalah |
| **Anggota keluarga / tim (sesekali)** | Minta bantuan lewat remote, tidak perlu setup rumit — cukup masukkan ID + password yang dikasih |

**Skenario utama (happy path)**

1. Di PC Windows: Wekanz Deskmate jalan di background, menampilkan **ID 9 digit** dan menerima **password tetap** yang di-set pemilik.
2. Di Android: buka app → masukkan ID → masukkan password → tekan Connect.
3. Dalam < 5 detik layar Windows tampil di Android.
4. Pengguna menggeser/ketuk/mengetik → input sampai ke Windows.
5. Putus koneksi → sesi ditutup, status kembali "siap".

---

## 6. Keputusan teknis yang sudah dipatok

| Area | Keputusan | Alasan |
|---|---|---|
| **Core** | Rust, satu crate, compile ke Windows (.dll) & Android (.so) | protokol/crypto/transport ditulis sekali |
| **UI** | Flutter, satu codebase untuk Windows & Android | satu skill, `Texture` widget untuk video, terbukti (RustDesk) |
| **Jembatan** | `flutter_rust_bridge` v2 | FFI paling mulus untuk Flutter + Rust |
| **Arah koneksi MVP** | Android = viewer/controller, Windows = host | menghindari bagian tersulit Android (capture + input injection) |
| **Pengujian tanpa Android** | Windows bisa berjalan sebagai host **dan** viewer (dua instance) | agar MVP bisa diuji end-to-end sebelum app Android ada |
| **Fase** | Fase 1: Windows↔Windows. Fase 2: Android viewer. Fase 3: Android host | de-risking |
| **Transport** | UDP untuk video (loss-tolerant), TCP/channel reliable untuk kontrol | latency rendah, kontrol tidak boleh hilang |
| **Keamanan** | Keypair device (Ed25519) + `Noise_XX_25519_ChaChaPoly_BLAKE2s` + password via SPAKE2 + `server_pubkey` dipin (ADR-0002) | relay tidak boleh bisa membaca isi |
| **Codec** | H.264 lewat Windows Media Foundation di host (hardware NVENC/QSV/AMF bila tersedia, encoder software Windows sebagai cadangan), MediaCodec di Android; MJPEG tetap untuk layar kunci dan fallback (ADR-0009, 2026-12-18; semula FFmpeg) | hemat CPU & bandwidth, tanpa DLL tambahan |
| **Auth unattended** | ID permanen + password tetap (disimpan terenkripsi DPAPI, dibuktikan ke peer via SPAKE2), opsional PIN 2FA nanti | syarat G2 |

**Server (rendezvous/relay):** ✅ diputuskan di `docs/adr/0001-server-architecture.md` — satu proses `deskmate-server` di `deskmate.wekanz.id` (VPS 43.129.52.52): rendezvous UDP/TCP 21116, relay TCP 21117. Komponen ini:
- mencatat `ID → alamat terakhir` (heartbeat),
- membantu hole punching (STUN-like),
- meneruskan paket terenkripsi kalau NAT gagal (relay buta isi).

---

## 7. Kebutuhan fungsional

Prioritas: **M** = wajib MVP, **S** = seharusnya ada, **C** = bisa nanti.

### 7.1 Host (Windows)

| ID | Kebutuhan | Pri | Acceptance criteria |
|---|---|---|---|
| H-1 | Host punya ID unik 9 digit, permanen per instalasi | M | ID tampil di UI, tersimpan di file konfigurasi, sama setelah restart; `GET /api/id` (atau IPC setara) mengembalikan ID yang sama |
| H-2 | Host menerima password tetap yang di-set pengguna | M | Password disimpan terenkripsi dengan Windows DPAPI (bukan hash — SPAKE2 butuh password asli di sisi host, lihat ADR-0002); tidak pernah plaintext di disk/log; bisa diganti dari UI; kosong = hanya mode approval |
| H-3 | Mode unattended: koneksi masuk diterima tanpa dialog persetujuan | M | Dengan password benar, sesi terbentuk walau host tidak menyentuh PC, termasuk saat layar terkunci |
| H-4 | Mode approval: notifikasi "X ingin terhubung" dengan Terima/Tolak | M | Tanpa persetujuan, sesi tidak terbentuk dalam 30 detik; penolakan menutup koneksi dengan alasan jelas |
| H-5 | Host bisa dilihat statusnya (siap / ada koneksi / diblokir) | M | Indikator status di UI + log sesi (waktu, ID remote, durasi) |
| H-6 | Host menolak sesi kalau count limit tercapai (1 sesi aktif) | M | Koneksi kedua ditolak dengan pesan "sedang dipakai" |
| H-7 | Whitelist ID remote (opsional per perangkat) | S | Hanya ID terdaftar yang boleh connect; default semua dengan password benar |
| H-8 | Host bisa pause/stop sesi aktif dari sisi lokal (tombol darurat) | M | Menekan Stop memutus koneksi < 1 detik dan menghentikan streaming |
| H-9 | Autostart saat login Windows + jalan di tray | M | Setelah reboot & login, host aktif tanpa membuka jendela; ikon tray menampilkan status |
| H-10 | Indikator visual di sisi remote saat sesi aktif | S | Overlay kecil/tray icon berubah warna saat dikendalikan |
| H-11 | Host mendukung layar terkunci (input tidak "hilang" saat lock screen) | M | Sesi unattended saat lock screen tetap menerima keyboard/mouse setelah unlock via password Windows |
| H-12 | Host mengirim layar yang dipilih viewer; input dipetakan ke layar itu; termasuk pilihan "semua layar" dalam satu gambar (ADR-0008) | S | Di PC dua monitor, klik di gambar monitor kedua mengenai titik yang sama di monitor itu; pada pilihan "semua layar" klik mengenai titik yang sama di monitor aslinya |

### 7.2 Viewer (Android, dan viewer Windows untuk pengujian)

| ID | Kebutuhan | Pri | Acceptance criteria |
|---|---|---|---|
| V-1 | Layar utama: input ID, password, tombol Connect | M | Validasi format ID (9 digit) sebelum connect |
| V-2 | Menampilkan video remote dengan orientasi yang benar | M | Frame tampil ≤ 500 ms setelah handshake selesai; tidak ada tearing/rotasi salah |
| V-3 | Input sentuh: tap = klik kiri, geser = mouse move, pinch = zoom display (bukan zoom host) | M | Ketiga aksi terverifikasi di sisi host |
| V-4 | Keyboard: ketikan teks terkirim ke host (termasuk backspace, enter, tab) | M | Mengetik di kolom teks host muncul persis sama |
| V-5 | Tombol modifier: Ctrl, Alt, Win, Shift | M | Kombinasi `Ctrl+C`, `Alt+Tab` berfungsi |
| V-6 | Tombol khusus: Esc, Tab, Del, Ctrl+Alt+Del (bila teknis memungkinkan), tombol Windows | M | Minimal Esc & Tab berfungsi |
| V-7 | Tracker mouse / mode trackpad (sentuh untuk menggerakkan kursor relatif) | S | Dua mode input switchable |
| V-8 | Indikator kualitas: fps, bitrate, latensi | S | Angka tampil di overlay debug, real-time |
| V-9 | Disconnect button + auto-reconnect | M | Putus manual menutup sesi di host < 2 detik |
| V-10 | Riwayat koneksi (ID terakhir) | C | ID terakhir tersimpan di daftar |
| V-11 | Mode view-only (tanpa input) | S | Toggle yang membuat host menolak input injection |
| V-12 | Orientasi landscape & fullscreen | M | Layar penuh tanpa toolbar, kembali via swipe gesture |
| V-13 | Pilih monitor host bila ada lebih dari satu, termasuk "semua layar" dalam satu gambar | S | Ganti monitor dari HP menampilkan monitor itu; bila dicabut, tampilan kembali ke monitor utama; "semua layar" menampilkan semua monitor sekaligus |

### 7.3 Server (rendezvous + relay)

| ID | Kebutuhan | Pri | Acceptance criteria |
|---|---|---|---|
| S-1 | Registrasi ID → alamat (host heartbeat tiap N detik) | M | Server tahu alamat host dalam ≤ 30 detik setelah host online |
| S-2 | Bantuan hole punching (STUN-like) | M | Dua peer di NAT yang sama-sama "mudah" dapat P2P langsung |
| S-3 | Relay fallback untuk paket terenkripsi | M | Koneksi tetap jalan saat hole punching gagal; server tidak bisa membaca payload |
| S-4 | Tidak menyimpan isi sesi | M | Log server hanya metadata koneksi (ID, waktu, durasi, bytes) |
| S-5 | Kata sandi/identitas tidak pernah dikirim ke server | M | Audit: payload handshake hanya antara dua peer |

### 7.4 Lintas-platform / umum

| ID | Kebutuhan | Pri | Acceptance criteria |
|---|---|---|---|
| X-1 | Semua pesan protokol punya kontrak terdokumentasi + berversi | M | ✅ `docs/protocol.md` v1 (26 tipe pesan, envelope 24 byte); perubahan format = naik versi |
| X-2 | Satu repo, build Windows & Android dari repo yang sama | M | `cargo build --workspace` (host/core) dan `flutter build apk` (Fase 2) jalan dari root repo |
| X-3 | Log terstruktur + level (debug/info/warn/error) | M | Log bisa diaktifkan tanpa build ulang |
| X-4 | Crash/sesi gagal punya kode alasan yang jelas (bukan "error") | M | Minimal 10 kode: auth_failed, peer_offline, nat_failed, timeout, busy, rejected, version_mismatch, dll. |
| X-5 | Bahasa UI: Inggris profesional saja (keputusan pemilik, 2026-12-16; sebelumnya Indonesia & Inggris) | C | String boleh tetap di kode; file terjemahan hanya bila bahasa lain diminta kelak |
| X-6 | Alamat server bisa dikonfigurasi (bukan hardcoded): env → config pengguna → default build → fallback | M | `DESKMATE_SERVER=...` meng-override; config.toml dipakai bila env kosong; build dengan `DESKMATE_DEFAULT_SERVER` mengubah default; alamat hanya ada di satu modul config |
| X-7 | `server_pubkey` di-pin; handshake ditolak bila kunci server tidak cocok | M | Ganti pubkey server → klien menolak dengan error `server_key_mismatch`, bukan diam-diam menyambung |

---

## 8. Kebutuhan non-fungsional

| Aspek | Target |
|---|---|
| **Latensi** | < 150 ms (LAN), < 250 ms (WAN via relay) |
| **Framerate** | ≥ 24 fps @ 720p/1080p, adaptif turun saat jaringan buruk |
| **Bitrate** | 1–4 Mbps adaptif, target ~2 Mbps 1080p |
| **CPU host** | < 15% saat streaming 1080p 30fps (dengan hardware encoder) |
| **Ukuran unduhan** | Windows ≤ 15 MB, Android ≤ 20 MB |
| **Cold start** | Host ready < 3 detik |
| **Handshake** | < 1 detik (P2P), < 2 detik (relay) |
| **Kepemilikan data** | 100% lokal; tidak ada telemetri ke pihak ketiga |
| **Ketahanan** | Putus jaringan → auto-reconnect (3 percobaan, backoff), sesi tidak mendadak "mati" tanpa alasan |

---

## 9. Keamanan (ringkas)

1. **Identitas perangkat**: setiap instalasi punya keypair; ID 9 digit diturunkan dari/terkait publik key.
2. **Handshake**: Noise XX (X25519/ChaCha20-Poly1305/BLAKE2s) untuk kanal + SPAKE2 untuk membuktikan password tanpa membocorkannya; key confirmation mengikat seluruh transcript, mencegah replay.
3. **Enkripsi**: semua channel (video, kontrol, clipboard nanti) dienkripsi E2E. Relay hanya meneruskan ciphertext.
4. **Password unattended**: disimpan terenkripsi (DPAPI), tidak pernah dikirim ke server dan tidak pernah melintas wire, dibuktikan lewat SPAKE2, disarankan minimal 8 karakter.
5. **Rate limit**: brute force password dibatasi per ID (mis. 5 percobaan/menit, lockout 60 detik).
6. **Audit lokal**: host mencatat semua sesi masuk (sumber, waktu, hasil) — bisa dilihat pengguna.
7. **Privasi**: tidak ada cloud, tidak ada akun, tidak ada telemetri.

---

## 10. Ukuran keberhasilan (Definition of Success)

MVP dianggap selesai bila **semua** ini terpenuhi:

- [x] Dari Windows viewer (instance kedua), bisa connect ke host Windows lain di jaringan yang sama memakai ID + password, unattended, tanpa dialog persetujuan. _(2026-12-16: satu PC lewat VPS; dua mesin LAN belum — `docs/test-evidence/dos-2026-12-16.txt`)_
- [x] Layar host tampil di viewer pada ≥ 24 fps, dan input keyboard/mouse tervalidasi terkirim. _(27,5 fps @2560×1440 via relay WAN)_
- [x] Host tetap bisa diakses saat layar terkunci. _(2026-12-16: diuji pemilik dari HP, layar password menerima input dan desktop kembali; `docs/tasks/ui.md`)_
- [ ] Relay menyala bila P2P gagal (diuji dengan simulasi NAT simetris). _(sebagian: relay terbukti; NAT simetris sungguhan belum)_
- [x] Koneksi ditolak bila password salah, dan percobaan berulang kena rate limit.
- [x] Tidak ada plaintext payload di log server. _(diperiksa di VPS 2026-12-17: 2.598 baris journal 3 hari — 0 pola payload/rahasia, hanya metadata; `docs/test-evidence/server-log-audit-2026-12-17.txt`)_
- [x] Sesi bisa dihentikan dari sisi host < 1 detik.

**Fase 2 selesai bila:** aplikasi Android bisa connect ke host Windows dengan fungsionalitas setara viewer Windows (V-2..V-7).

---

## 11. Rencana rilis

| Fase | Isi | Hasil yang bisa diuji |
|---|---|---|
| **Fase 0 — Fondasi** | repo scaffold, `make test` hijau, AGENTS.md, kontrak protokol, CI | build kosong berhasil, ada test lulus |
| **Fase 1 — Windows↔Windows** | host (capture DXGI, input SendInput, server UDP/TCP, auth unattended) + viewer Windows | Definition of Success di atas |
| **Fase 2 — Android viewer** | Flutter Android, decode MediaCodec, sentuhan → input, UI mobile | Android mengontrol Windows |
| **Fase 3 — Android host** | MediaProjection capture, AccessibilityService input, foreground service | Windows mengontrol Android |
| **Fase 4 — Lanjutan** | file transfer, clipboard, audio, private mode (multi-monitor ditarik maju 2026-12-16, ADR-0007) | sesuai kebutuhan |

---

## 12. Risiko & mitigasi

| Risiko | Dampak | Mitigasi |
|---|---|---|
| Latensi/video buruk di Android | Sesi terasa "tak terpakai" | Pakai `Texture` widget + hardware decoder; target fps adaptif dari awal |
| Firewall/antivirus Windows memblokir host | Tidak bisa connect | Installer mendaftarkan rule firewall; dokumentasi untuk whitelist manual |
| NAT sulit (CGNAT) bikin P2P gagal terus | Bergantung relay | Relay sejak Fase 1 (bukan nanti), uji dengan NAT simulasi |
| Input injection diblokir di lock screen (Windows modern) | Fitur unattended gagal di kasus lock | Uji awal di Fase 1; fallback: service helper dengan hak akses lebih tinggi |
| Bagian sulit Android (capture) menunda proyek | Fase 2 molor | Fase 1 bisa dipakai & dites tanpa Android |
| Perubahan API Tauri/Flutter | churn | Flutter dipilih (stabil kuartalan); pin versi di lockfile |
| Scope creep ke fitur "nanti" | MVP tidak selesai | Non-tujuan di §4 adalah batas keras |

---

## 13. Pertanyaan terbuka (perlu keputusan sebelum Fase 1)

| # | Pertanyaan | Default kalau tidak dijawab |
|---|---|---|
| 1 | Server ditaruh di VPS yang sudah ada (43.129.52.52) atau hosting lain? | ✅ **Dijawab:** `deskmate.wekanz.id` di VPS `43.129.52.52`, satu proses `deskmate-server` (rendezvous + relay). Lihat `docs/adr/0001-server-architecture.md` |
| 2 | Apakah MVP wajib jalan lintas internet sejak awal, atau cukup LAN dulu? | LAN + P2P internet; relay menyusul di akhir Fase 1 |
| 3 | Password unattended: tetap (satu per host), atau dibuat otomatis saat install? | Password di-set manual oleh pemilik, wajib diisi saat setup pertama |
| 4 | Apakah butuh file transfer di Fase 2 (karena "ambil file" disebut di persona)? | Boleh ditunda ke Fase 4, MVP fokus kontrol layar |
| 5 | Nama paket final: `id.wekanz.deskmate`? | Pakai ini |

---

## 14. Glosarium

| Istilah | Arti |
|---|---|
| **Host** | Mesin yang dikendalikan (Windows) |
| **Viewer / Controller** | Mesin yang mengendalikan (Android / Windows kedua) |
| **Unattended** | Akses tanpa perlu persetujuan manusia di sisi host |
| **Rendezvous server** | Server yang mempertemukan ID dengan alamatnya |
| **Relay** | Server penerus paket saat P2P gagal |
| **Hole punching** | Teknik membuka jalur UDP lewat NAT tanpa relay |
| **P2P** | Koneksi langsung antar dua perangkat |

---

## Lampiran A — Prinsip kerja dengan coding agent

1. **Tidak ada tugas tanpa acceptance criteria yang bisa dijalankan.** Kalau tidak ada, tanyakan dulu.
2. **Satu tugas = satu perubahan kecil yang bisa diuji.** Commit harus membuat `make test` tetap hijau.
3. **Jangan menyentuh file di luar scope tugas** tanpa izin.
4. **Keputusan teknis yang sudah dipatok di §6 tidak diubah** tanpa ADR baru.
5. **Non-tujuan §4 adalah batas keras.**
6. Kalau menemui ambiguitas yang memengaruhi arsitektur, **berhenti dan tanya** — jangan memilih diam-diam lalu menulis 500 baris.
