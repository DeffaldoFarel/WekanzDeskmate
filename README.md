# Wekanz Deskmate

Remote desktop internal: kendalikan PC Windows dari HP Android (dan antar-Windows untuk pengujian), dengan akses unattended lewat ID 9 digit + password tetap. Semua trafik terenkripsi end-to-end; server rendezvous/relay milik sendiri (default build: `deskmate.wekanz.id`, bisa diganti lewat config).

## Komponen

| Komponen | Jalan di | Fungsi |
|---|---|---|
| `deskmate-server` | VPS Linux | rendezvous UDP 21116 + relay TCP 21117 (buta isi, hanya meneruskan ciphertext) |
| `deskmate-host` (`.exe`) | PC Windows | menampilkan layar, menerima input, jendela + tray |
| `deskmate-viewer` | CLI Windows | viewer untuk pengujian Windows↔Windows |
| aplikasi Android (Flutter) | HP | viewer utama: video, sentuhan, keyboard |

## Yang dibutuhkan

| | Kebutuhan |
|---|---|
| PC host | Windows 10/11 (diuji di Windows 11), koneksi internet. Untuk mengendalikan PC saat layar terkunci (Win+L), jalankan host sebagai Administrator. |
| HP viewer | Android 8.0+ (minSdk 26). APK dipasang sideload — izinkan "Install unknown apps" saat memasang. |
| Server | bawaan build: `deskmate.wekanz.id` (bisa diganti ke server self-host, lihat di bawah). |
| Jaringan | tidak perlu port forwarding / buka port di PC — host menghubungi server keluar (outbound). |

## Cara pakai

### 1. Di PC Windows (host)

1. Jalankan `deskmate-host.exe` tanpa argumen → jendela host + ikon tray muncul. Untuk kendali saat layar terkunci, jalankan lewat klik kanan → **Run as administrator**.
2. Catat **ID 9 digit** di jendela — permanen untuk instalasi ini. Bagikan ID itu ke orang yang berhak.
3. Isi password di kartu **Password** → **Save** (disarankan ≥ 8 karakter). Tanpa password, semua koneksi ditolak.
4. Opsional:
   - **Start with Windows** — autostart saat login, jalan di tray tanpa jendela.
   - **Allowed devices** — batasi hanya ID viewer tertentu yang boleh connect. Daftar kosong = semua ID dengan password benar.
5. Tombol ✕ menyembunyikan jendela ke tray (host tetap jalan). Keluar lewat tray → **Quit**.

Default-nya **unattended**: ID + password benar langsung masuk, tanpa dialog di PC — termasuk saat layar terkunci. Kalau mau **mode approval**, jalankan host dengan `--consent`: dialog 30 detik Terima/Tolak muncul di PC setelah password benar.

Hanya **satu sesi aktif** pada satu waktu — koneksi kedua ditolak dengan pesan "busy".

Sesi aktif ditandai lencana merah "Remote control active" di layar + ikon tray berubah merah. **Stop session** (jendela atau menu tray) memutus sesi < 1 detik.

### 2. Di HP Android (viewer)

1. Pasang `WekanzDeskmate-1.0.0-release.apk` dari `dist/` (atau build sendiri — lihat bagian Build).
2. Buka app: masukkan **Host ID** (9 digit) dan **Password** → **Connect**. ID terakhir tersimpan di riwayat (maks 5) — ketuk untuk mengisi, X untuk menghapus. Kartu **This device** menampilkan ID HP ini (tombol salin) — masukkan ke "Allowed devices" host bila memakai allowlist.
3. Layar host tampil. Pilih mode sentuh lewat ikon mouse/touch di toolbar:
   - **Mode sentuh langsung** — tap = klik kiri di titik itu; seret satu jari = tekan–geser–lepas (drag); pinch dua jari = zoom tampilan di HP (1×–4×, host tidak ikut ter-zoom).
   - **Mode trackpad** — seret satu jari = gerak kursor relatif; tap = klik kiri di posisi kursor; seret dua jari = scroll.
4. Toolbar saat terhubung: mode sentuh/trackpad, **view-only** (host menolak semua input), tombol keyboard (bar modifier Ctrl/Alt/Shift/Win + Esc/Tab/Del/Enter/⌫; ketikan di kolom teks dikirim ke host), statistik kualitas (fps/bitrate/latensi), menu layar (Display 1, Display 2, **All displays** bila host multi-monitor), resolusi stream (Native / 1920×1080 / 1280×720 / 854×480), **Disconnect**.
5. Kalau koneksi putus, app mencoba reconnect otomatis; **Disconnect** menutup sesi sampai ke host.

### 3. Viewer Windows (CLI, untuk uji / tanpa HP)

```bash
cargo run -p deskmate-viewer -- --connect 104678989 --password <pw> \
  --display all --duration 10 --out frame.jpg
```

| Opsi | Fungsi |
|---|---|
| `--connect <id>` | ID host 9 digit (wajib) |
| `--password <pw>` | password host (atau env `DESKMATE_PASSWORD`) |
| `--display <n\|all>` | layar yang ditampilkan: 1 = utama, atau `all` |
| `--frames <n>` / `--duration <sec>` | berhenti setelah n frame / n detik |
| `--out <path>` | file frame terbaru (default `frame.jpg`) |
| `--type <text>` / `--enter` | ketik teks di host (opsional Enter) |
| `--click <x> <y>` | klik kiri di piksel (x, y) layar terpilih |
| `--rendezvous <ip:port>` / `--relay <ip:port>` | server untuk sesi ini saja |
| `--punch` | coba hole punching dulu (default: relay) |
| `--identity <path>` | file identity viewer |

## Jika koneksi gagal

| Pesan di app | Kemungkinan penyebab dan solusinya |
|---|---|
| `The host is offline…` | PC host mati, atau `deskmate-host.exe` belum dijalankan. Di server self-host: port **UDP 21116** belum dibuka di firewall. |
| `The host refused the connection…` | Password salah, atau ID HP tidak terdaftar di **Allowed devices** host. Pesan app sengaja tidak membedakan keduanya. |
| `The host is in another session…` | Host sedang dipakai sesi lain — hanya 1 sesi aktif. Tunggu sebentar. |
| `The server did not respond (timeout)…` | Internet HP/server bermasalah, atau alamat server di `config.toml` salah. |
| `Could not connect: …` | Lihat teks setelah titik dua; cek `host.log` dan `sessions.log` di PC (`%APPDATA%\Wekanz\Deskmate\`). |
| `server_key_mismatch` (host/viewer CLI) | `server_pubkey` di config tidak cocok dengan kunci server — perbaiki `config.toml`/env. |

Percobaan password salah dibatasi per ID: maksimal **5 kegagalan dalam 60 detik**; percobaan berikutnya ditolak dengan `rate_limited` dan harus menunggu **60 detik**.

## Self-host server sendiri

Kamu bisa menjalankan server rendezvous + relay sendiri di VPS Linux dan mengarahkan host/viewer/APK ke sana. Server tidak bisa membaca isi sesi (hanya ciphertext), dan **server pubkey kamu dipin** di klien: kalau kuncinya beda, klien menolak dengan `server_key_mismatch`.

### Alat yang perlu diinstal di VPS

`deskmate-server` cuma satu binary Rust: **tanpa database, tanpa Docker, tanpa Nginx/Caddy, tanpa runtime tambahan** (state host disimpan di memori, hilang saat restart — host otomatis heartbeat ulang tiap 30 detik). Di VPS Ubuntu/Debian yang baru, cukup:

| Alat | Paket apt | Dipakai untuk |
|---|---|---|
| systemd | bawaan OS | menjalankan server sebagai service (`systemctl`, `journalctl`) |
| git | `git` | mengambil repo |
| Compiler C / linker | `build-essential` | `cargo build` butuh `cc` untuk menautkan binary |
| curl + CA | `curl ca-certificates` | memasang Rust lewat rustup |
| Rust 1.98+ | rustup (`stable`) | meng-compile `deskmate-server` |
| OpenSSL | `openssl` | membuat seed acak dan menurunkan `server_pubkey` (perlu Ed25519: OpenSSL 1.1.1+) |
| xxd | `xxd` (Ubuntu 24.04+; di Ubuntu lama: `vim-common`) | konversi hex ↔ biner saat menurunkan pubkey |
| netcat (opsional) | `netcat-openbsd` | cek port relay dari luar (`nc -vz <ip> 21117`) |
| ufw (opsional) | `ufw` | buka port di firewall lokal VPS |

Pemasangan di VPS yang masih bersih:

```bash
sudo apt update
sudo apt install -y git build-essential curl ca-certificates openssl xxd
# Rust 1.98+ (rustup; ikuti prompt untuk source ~/.cargo/env)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
source "$HOME/.cargo/env"
rustc --version   # harus ≥ 1.98
```

Kalau tidak mau memasang Rust di VPS, boleh build ELF di mesin Linux lain (`cargo build --release -p deskmate-server`) lalu salin `target/release/deskmate-server` ke `/usr/local/bin/` — **jangan** salin `.exe` Windows ke VPS (akan gagal `Exec format error`).

### Yang perlu disiapkan

- VPS Linux dengan sudo (mis. Ubuntu 22.04+) + systemd.
- Port di firewall VPS / panel provider dibuka:

| Port | Protokol | Untuk |
|---|---|---|
| 21116 | UDP | rendezvous (heartbeat host, lookup ID) |
| 21117 | TCP | relay (fallback saat P2P gagal) |

### Langkah

**1. Build dan pasang biner**

```bash
cargo build --release -p deskmate-server
sudo install -m 0755 target/release/deskmate-server /usr/local/bin/deskmate-server
deskmate-server --version
```

**2. User, folder, dan seed identitas server** (rahasia — jangan di-commit/dilog)

```bash
sudo useradd --system --home /var/lib/deskmate --shell /usr/sbin/nologin deskmate
sudo mkdir -p /etc/deskmate /var/lib/deskmate
sudo chown deskmate:deskmate /var/lib/deskmate
sudo sh -c 'openssl rand -hex 32 > /etc/deskmate/server-seed'
sudo chown deskmate:deskmate /etc/deskmate/server-seed
sudo chmod 600 /etc/deskmate/server-seed
```

**3. Turunkan pubkey server** (64 hex — inilah yang nanti di-pin di klien)

```bash
printf %s 302e020100300506032b657004220420 > /tmp/k.hex
sudo cat /etc/deskmate/server-seed >> /tmp/k.hex
xxd -r -p /tmp/k.hex > /tmp/k.der
openssl pkey -inform DER -in /tmp/k.der -pubout -outform DER 2>/dev/null \
  | tail -c 32 | od -An -tx1 | tr -d ' \n'; echo
rm -f /tmp/k.hex /tmp/k.der
```

**4. Env server** — `/etc/deskmate/server.env`

```bash
sudo tee /etc/deskmate/server.env >/dev/null <<'EOF'
DESKMATE_LOG=info
DESKMATE_SERVER_PUBKEY=<64 hex pubkey dari langkah 3>
EOF
sudo chown deskmate:deskmate /etc/deskmate/server.env
sudo chmod 600 /etc/deskmate/server.env
```

**5. Unit systemd**

```bash
sudo cp deploy/deskmate-server.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now deskmate-server
```

**6. Buka port di firewall** — panel provider VPS (kalau `ufw` aktif: `sudo ufw allow 21116/udp && sudo ufw allow 21117/tcp`). Port ini yang paling sering lupa dibuka: gejalanya host selalu `peer_offline`.

**7. Verifikasi**

```bash
systemctl status deskmate-server
journalctl -u deskmate-server -f     # host online → "registered id=… addr=…"
nc -vz <ip-vps> 21117                # TCP relay terbuka
```

Detail tambahan ada di `docs/deploy-server.md`.

### Arahkan klien ke server kamu

Tangga prioritas (tertinggi menang), per field:

| Prioritas | Sumber | Contoh |
|---|---|---|
| 1 | env | `DESKMATE_SERVER=host:port`, `DESKMATE_SERVER_PUBKEY=<64 hex>`, `DESKMATE_RELAY_PORT=21117` |
| 2 | `config.toml` | `%APPDATA%\Wekanz\Deskmate\config.toml` → `[server] host / rendezvous_port / relay_port / server_pubkey` |
| 3 | default build | `DESKMATE_DEFAULT_SERVER`, `DESKMATE_DEFAULT_SERVER_PUBKEY`, `DESKMATE_DEFAULT_RELAY_PORT` saat compile |
| 4 | fallback | `deskmate.wekanz.id`, 21116, 21117 |

`server_pubkey` **wajib** (64 hex) — tanpa itu klien menolak jalan. Untuk host/viewer CLI sekali jalan: flag `--rendezvous` / `--relay` (pubkey tetap dari config/env). Log server: `DESKMATE_LOG=error|warn|info|debug|trace` (default `info`); host/viewer CLI memakai konvensi `RUST_LOG`.

Contoh `config.toml` (self-host di VPS sendiri):

```toml
[server]
host = "pc.rumahku.id"
rendezvous_port = 21116
relay_port = 21117
server_pubkey = "0123…cdef"   # 64 karakter hex, kunci publik server kamu
```

Untuk APK Android, alamat + pubkey di-bake saat compile lewat `DESKMATE_DEFAULT_SERVER` / `DESKMATE_DEFAULT_SERVER_PUBKEY` / `DESKMATE_DEFAULT_RELAY_PORT` (lihat bagian Build). Kalau server kamu pakai IP (bukan domain), isi `DESKMATE_DEFAULT_SERVER=<ip>`.

## Referensi host Windows

| Perintah / opsi | Fungsi |
|---|---|
| `deskmate-host` | jendela host + tray (ID, Password, Stop, Autostart, Quit) |
| `deskmate-host --headless` | mesin yang sama tanpa jendela (log ke konsol) |
| `deskmate-host --id` | cetak ID 9 digit lalu keluar |
| `deskmate-host --set-password <pw>` / `--clear-password` | set / hapus password unattended (DPAPI) |
| `--consent` | mode approval: dialog 30 detik setelah password benar |
| `--fps <n>` / `--quality <n>` | stream rate (default 30) / JPEG quality 25..85 (default 70) |
| `--rendezvous <ip:port>` / `--relay <ip:port>` | override server untuk sesi ini |
| `--local-port <n>` | port lokal yang dilaporkan ke server (default 21116) |
| `--log-file <path>` | lokasi logbook sesi (default di sebelah identity) |
| `--version` / `-h`, `--help` | versi / bantuan |

File di `%APPDATA%\Wekanz\Deskmate\`:

| File | Isi |
|---|---|
| `identity.key` | seed Ed25519 perangkat (rahasia; ID diturunkan dari sini) |
| `password.bin` | password unattended terenkripsi DPAPI (bukan plaintext/hash) |
| `config.toml` | alamat server + `server_pubkey` |
| `allowed_ids.txt` | allowlist ID viewer (kosong/tidak ada = terbuka; rusak = tolak semua) |
| `sessions.log` | logbook sesi masuk (waktu, ID, hasil, durasi) |
| `host.log` | log host (dipotong tiap start; tidak berisi password/gambar) |

## Build dari source

### Prasyarat

| Alat | Untuk |
|---|---|
| Rust 1.98+ | semua crate (`cargo`) |
| Git | clone repo |
| Flutter 3.50.3 + Android SDK/NDK | hanya APK Android (`cargo ndk`, `flutter build apk`) |

### Host Windows

```bash
export DESKMATE_DEFAULT_SERVER=43.129.52.52 \
       DESKMATE_DEFAULT_SERVER_PUBKEY=<64 hex pubkey server> \
       DESKMATE_DEFAULT_RELAY_PORT=21117
cargo build --release -p deskmate-host
# hasil: target/release/deskmate-host.exe
```

Kalau build-time default berubah, `cargo clean -p deskmate-core -p deskmate-host` dulu supaya `option_env!` di `config.rs` ikut terkompilasi ulang.

### Installer Windows

Installer Inno Setup ada di `deploy/windows/deskmate.iss` (per-user install ke
`%LOCALAPPDATA%\Programs\Wekanz Deskmate`, tanpa UAC; installer menawarkan
shortcut Desktop dan autostart). Biner host dibaca dari
`target\release\deskmate-host.exe`, jadi build host dulu (di atas), lalu:

```bash
ISCC="/c/Program Files (x86)/Inno Setup 6/ISCC.exe"   # atau lokasi ISCC.exe kamu
"$ISCC" deploy/windows/deskmate.iss
# hasil: dist/WekanzDeskmate-1.0.0-Setup.exe
```

Uji senyap: `WekanzDeskmate-1.0.0-Setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART`.

### APK release (Android)

APK release harus ditandatangani **kunci rilis kamu sendiri** — build rilis menolak
jalan (error Gradle jelas) kalau `app/android/key.properties` belum ada.

Sekali saja, buat keystore (simpan + backup baik-baik; kalau hilang, APK baru
tidak bisa meng-update APK lama):

```bash
keytool -genkeypair -v -keystore app/android/keystore/deskmate-release.jks \
  -storetype PKCS12 -alias deskmate -keyalg RSA -keysize 4096 -validity 10000 \
  -dname "CN=Wekanz Deskmate, O=Wekanz, C=ID" -storepass '<password>' -keypass '<password>'
```

Lalu tulis `app/android/key.properties` (keduanya di-gitignore):

```properties
storePassword=<password>
keyPassword=<password>
keyAlias=deskmate
storeFile=keystore/deskmate-release.jks
```

Build:

```bash
export DESKMATE_DEFAULT_SERVER=43.129.52.52 \
       DESKMATE_DEFAULT_SERVER_PUBKEY=<64 hex pubkey server> \
       DESKMATE_DEFAULT_RELAY_PORT=21117
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o app/android/app/src/main/jniLibs build --release -p deskmate-mobile
cd app && flutter build apk --release
# hasil: app/build/app/outputs/flutter-apk/app-release.apk (universal, ~50 MB)
```

Server default di-bake saat compile Rust (tangga prioritas #3). Kalau build-time
default berubah, `cargo clean -p deskmate-core -p deskmate-mobile` dulu supaya
`option_env!` di `config.rs` ikut terkompilasi ulang.

Verifikasi penandatangan (harus cert kamu, bukan `Android Debug`):

```bash
apksigner verify --print-certs app/build/app/outputs/flutter-apk/app-release.apk
```

Kunci identitas perangkat di Android disimpan terenkripsi oleh kunci AES-256-GCM
di Android Keystore (`identity.key.enc`); tidak ada seed plaintext di storage app.

## Keamanan (ringkas)

- **Identitas**: tiap instalasi punya keypair Ed25519; ID 9 digit diturunkan dari publik key. Di Android seed-nya dibungkus kunci AES-256-GCM Android Keystore (bukan file plaintext).
- **Handshake**: Noise XX (X25519/ChaCha20-Poly1305/BLAKE2s) + SPAKE2 untuk membuktikan password tanpa pernah mengirimnya ke wire/server.
- **Password unattended**: tersimpan terenkripsi DPAPI; tidak pernah plaintext di disk/log.
- **Server**: `server_pubkey` dipin; relay hanya meneruskan ciphertext dan tidak menyimpan isi sesi.
- **Akses**: rate limit percobaan password per ID, allowlist opsional, logbook sesi lokal.
