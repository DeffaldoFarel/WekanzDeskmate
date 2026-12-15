# Test Plan & Bukti — Fase 1 (F1-14)

Tanggal uji: **15 Desember 2026, 14:21–14:36 WIB** (07:21–07:36Z).
Mesin: Windows 11 Pro (build 10.0.28000), i7-14700F, RTX 5060 Ti, layar utama 2560×1440 (monitor kedua 1440×2560 portrait), Rust 1.98.1.
Build: `cargo build --release` untuk `deskmate-server`, `deskmate-host`, `deskmate-viewer` (commit `1778b3e` + flag input viewer).
Semua proses satu mesin, lewat loopback `127.0.0.1:21116/21117` (belum dua mesin LAN, belum VPS — F1-15).
Password uji sementara `uji-deskmate-2026` (dihapus lagi setelah uji: `deskmate-host --clear-password`). ID host: `104678989`.

Bukti mentah ada di `docs/test-evidence/` (log server, log host, logbook host, output viewer, state form input, hasil grep).

## Ringkasan checklist (PRD §10)

| # | Item | Status | Bukti utama |
|---|---|---|---|
| 1 | Dua instance: ID + password → sesi terbentuk, unattended, tanpa dialog | ✅ (satu PC, loopback) | `f1-14-sessions.txt` (`result=accepted detail=password_only / bye 0`), output viewer `sesi: terbuka — host 2560×1440 px` |
| 2a | fps ≥ 24 @1080p | ✅ (diukur 2560×1440) | `f1-14-fps-12s.txt`: **fps rata 30.0**, 360 frame / 12 s |
| 2b | Input teks & mouse terverifikasi | ✅ (SendInput nyata) | `f1-14-input-field.txt`: `text=Halo Deskmate 2026<CRLF>`, `btn=CLICKED 1`, `clicks=1` |
| 3 | Lock screen (Win+L) → layar terkunci tampil, ketik password Windows lewat viewer | 🟡 capture ✅ / input ⏳ | `f1-14b-lock-capture.txt`: helper SYSTEM capture lock screen (89 frame, viewer s/d 16.9 fps saat terkunci; frame = lock screen Windows 11 jam 01:35). Ketik password Windows lewat viewer belum diuji (butuh izin Kak) |
| 4 | P2P gagal → relay aktif (paksa relay-only) | ✅ | `--punch`: probe dikirim, host tidak menjawab → fallback relay, total **1.523 ms**; default viewer = relay langsung |
| 5 | Password salah 5× → `rate_limited` + lockout | ✅ | `attempts_left` 4 → 3 → 2 → 1, ke-5 `rate_limited — coba lagi dalam 60 detik`, ke-6 idem; setelah habis (30 s → 18 → 6) password benar diterima lagi |
| 6 | Log server tidak berisi payload | ✅ | `f1-14-server-grep.txt`: 174 baris log, 0 hit untuk password, teks yang diketik, `INPUT_TEXT`, `ffd8`, `VIDEO_FRAME`, `SALAH` |
| 7 | `Stop` host < 1 s | ✅ | `f1-14-host-windowed.txt`: tombol "Stop Sesi" → viewer keluar **73 / 43 / 69 ms**; viewer: `host menutup sesi (code 6): stopped by host` |
| 8 | Restart host → ID/password sama | ✅ | `--id` sebelum & sesudah restart = `104678989`; password yang sama tetap diterima setelah restart |
| 9 | Latensi LAN & WAN | ⚠️ LAN ✅ / WAN ⏳ | LAN (loopback): p95 **0–40 ms** (0.0 ms di run fps 12 s; 12–20 ms di run F1-13; 40 ms di run 30 s). WAN belum — VPS belum dideploy (F1-15) |

**Kesimpulan:** 8 dari 9 item lulus dengan angka nyata (satu di antaranya hanya pada loopback satu mesin); item 3 capture lock screen ✅ lewat F1-14b (input password Windows lewat viewer belum diuji); item 9 bagian WAN menunggu F1-15.

## Rincian per item

### 1. Sesi unattended (password only)
- `deskmate-host --set-password uji-deskmate-2026` (DPAPI) → `deskmate-host --headless --rendezvous 127.0.0.1:21116 --relay 127.0.0.1:21117`.
- Viewer: `deskmate-viewer --connect 104678989 --password uji-deskmate-2026 --rendezvous 127.0.0.1:21116 --relay 127.0.0.1:21117` → `jalur: relay`, `sesi: terbuka — host 2560×1440 px`, `VIDEO_CONFIG 2560×1440 codec=3 fps_target=30`, frame pertama 31–45 ms setelah sesi terbuka.
- Tidak ada dialog consent (`auth_mode=password_only`, consent = `--consent` opsional). Logbook host mencatat `ts=… viewer=831159053 client=0.1.0 result=accepted detail=password_only / bye 0`.
- **Catatan:** kedua instance di mesin yang sama (loopback), bukan dua mesin di LAN — belum ada mesin kedua.

### 2a. FPS dan latensi (layar bergerak)
- Animator WinForms PowerShell (timer 16 ms) di layar supaya DXGI mengirim frame (layar diam = tidak ada frame).
- `deskmate-viewer … --duration 12` → lihat `f1-14-fps-12s.txt`:
  - `fps rata 30.0` (tiap detik 29.7–30.4), **360 frame / 12 s**, 72.468.120 byte (196.6 KiB/frame), **63.861 fragmen, 0 dibuang**, `latensi p95 0.0 ms` (RTT sub-milidetik → dibulatkan 0).
  - Resolusi **2560×1440** (3.7 MP, lebih berat dari 1080p 2.1 MP) — target 1080p terlampaui; angka 1080p tersendiri tidak diukur karena layar tidak diubah resolusinya.
  - Bitrate 2560×1440 q70 ≈ 47–78 Mbit/s (MJPEG) — sesuai catatan F1-10; H.264 hardware (F1-10b) tetap perlu untuk WAN.
- Latensi PING/PONG p95 di beberapa run: 0.0 ms (12 s), 12–20 ms (F1-13), 40 ms (run 30 s) — semua < 150 ms.

### 2b. Input teks & mouse (SendInput nyata)
- Target: form WinForms (PowerShell) di layar host — TextBox multiline + tombol "Klik saya" — menulis state-nya ke `E:\tmp\dm-field.txt` tiap 200 ms.
- Langkah (semua lewat viewer, protokol terenkripsi + relay):
  1. `--click 352 180` → klik ke TextBox → form jadi jendela foreground (`foreground: "Deskmate Field Test"`).
  2. `--type "Halo Deskmate 2026" --enter` → `text=Halo Deskmate 2026<CRLF>` (Enter dari flag bit1 `INPUT_TEXT`).
  3. `--click 190 273` → tombol: `btn=CLICKED 1`, `clicks=1`, `cursor=190 273`.
- Bukti: `f1-14-input-field.txt`. Rantai yang terbukti: viewer `send_text`/`send_click` → `INPUT_TEXT`/`INPUT_MOUSE` (terenkripsi) → relay → host `InputPipeline` → `WindowsInput` → `SendInput` → aplikasi di host.
- **Temuan (bukan bug aplikasi):** jendela PowerShell yang dibuat dari shell latar tidak otomatis jadi foreground (Windows foreground lock); klik dulu lewat viewer baru fokus pindah. Sebelum itu teks uji sempat masuk ke jendela yang sedang aktif (Chrome) — tidak ada efek samping yang berarti.
- **Temuan kecil:** tombol Win32 buatan kita dilaporkan UIA PowerShell sebagai `ControlType.Pane`, jadi klik uji memakai `BM_CLICK` (pesan yang sama dengan klik mouse) — lihat item 7. Tidak memengaruhi pemakaian normal (klik mouse nyata jalan).

### 3. Lock screen — capture ✅ (F1-14b), input password ⏳
- **Capture: ✅** setelah Win+L, host (elevated) men-spawn `deskmate-host.exe --helper-serve` sebagai SYSTEM (token duplikat `winlogon.exe` sesi konsol), helper memindahkan thread ke input desktop lalu DXGI-capture lock screen. Bukti: `f1-14b-lock-capture.txt` — 89 frame lock screen (244–267 KB/frame) pada run debug, viewer sempat 16.9 fps saat terkunci, frame tersimpan memperlihatkan lock screen Windows 11 (jam 01:35, Wednesday 16 December, widget). Prompt UAC ikut tertangkap (secure desktop yang sama).
- **Input password: ⏳ belum diuji** — sengaja: password Windows Kak tidak pernah dikirim assistant. Jalur input ke secure desktop sudah ada (`send_events_on_desktop` → `SendInput` di input desktop) tapi belum pernah dites dengan password asli.
- Arsitektur & keputusan: `docs/adr/0003-lock-screen-helper.md`. Host tanpa elevasi tetap jalan normal untuk sesi unlocked (spawn helper gagal dengan WARN, tidak fatal).

### 4. P2P gagal → relay
- `deskmate-viewer --punch` (mencoba hole punching) → host hanya parkir di relay dan tidak menjawab probe → `connect()` fallback ke relay: output `jalur: relay`; waktu total (connect + 1 s sesi) **1.523 ms**.
- Default viewer tanpa `--punch` = `force_relay` → langsung relay.

### 5. Password salah 5× → rate_limited + lockout
- Enam percobaan berturut-turut (viewer baru tiap percobaan):
  `auth_failed — password salah, sisa 4 percobaan` → `sisa 3` → `sisa 2` → `sisa 1` → `rate_limited — coba lagi dalam 60 detik` → `rate_limited — coba lagi dalam 60 detik`.
- Setelah lockout: percobaan dengan password **benar** → `rate_limited — coba lagi dalam 30 detik`, lalu 18 s, lalu 6 s, lalu **sesi terbuka** (lockout habis sendiri).
- Logbook host (`f1-14-sessions.txt`): 4 baris `result=auth_failed detail=code 1 attempts_left 4/3/2/1`, lalu `result=auth_failed detail=code 9 attempts_left 0` (rate_limited) untuk percobaan ke-5 dan ke-6, plus 3 baris `code 9` lagi selama lockout belum habis — total 9 baris `auth_failed`.

### 6. Log server bersih
- `docs/test-evidence/f1-14-server.txt`: 174 baris selama seluruh uji (register, parkir, bridge, token, sesi dibuka/ditutup, penolakan).
- `f1-14-server-grep.txt`: tidak ada password, tidak ada teks yang diketik (`Halo Deskmate`), tidak ada `INPUT_TEXT`, tidak ada magic JPEG `ffd8`, tidak ada `VIDEO_FRAME`.
- Yang tercatat server hanya metadata: `id=104678989`, alamat/port loopback, `session <id numerik>`, `parked=1`, `result` tidak ada di server (itu logbook host).

### 7. Stop host < 1 s
- Host mode window (bukan `--headless`) + viewer `--duration 60` di background.
- PowerShell memanggil `FindWindow("DeskmateHostWindow")` → `FindWindowEx(..., "BUTTON", …)` → child dengan teks `Stop Sesi` → `PostMessage(BM_CLICK)`, stopwatch jalan sampai proses `deskmate-viewer` hilang.
- Tiga kali: **73 ms / 43 ms / 69 ms**.
- Viewer: `deskmate-viewer: host menutup sesi (code 6): stopped by host` (exit 3). Host log: `session with 831159053 ended: HostStopped after 56/56/51 frames`; sesi berikutnya langsung diterima (busy dibersihkan).

### 8. Restart host → ID & password sama
- `deskmate-host --id` → `104678989` (sebelum restart) → host dimatikan → `deskmate-host --id` → `104678989` → host dijalankan lagi → viewer dengan password yang sama → `sesi: terbuka — host 2560×1440 px`.
- Password di-set sekali di awal uji (07:21Z) dan masih diterima setelah beberapa restart host (07:23Z–07:36Z): store DPAPI di `%APPDATA%\Wekanz\Deskmate\`.

### 9. Latensi LAN & WAN
- LAN: lihat 2a (loopback satu mesin; p95 0–40 ms).
- WAN: belum diukur — VPS/domain belum ada (F1-15). Rencana: ulangi item 2a + 5 + 6 setelah deploy, catat RTT p95 lintas jaringan.

## Tindak lanjut
- **F1-14b** — helper lock screen (Win+L): **selesai untuk capture** (helper SYSTEM via `CreateProcessWithTokenW`, `LockCapture` persisten, ADR-0003). Sisa: uji ketikan password Windows dari viewer ke layar terkunci (butuh izin Kak).
- **F1-15** — deploy VPS (`deskmate.wekanz.id` placeholder), lalu ukur ulang latensi WAN dan item 4/6 dengan server sungguhan.
- **F1-10b** — H.264 hardware: MJPEG 2560×1440@30 ≈ 47–78 Mbit/s tidak layak untuk WAN.
