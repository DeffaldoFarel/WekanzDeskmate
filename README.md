# Wekanz Deskmate

Remote desktop internal: kendalikan PC Windows dari Android (dan antar-Windows untuk pengujian), dengan akses unattended lewat ID + password. Server sendiri di `deskmate.wekanz.id` (default build; bisa diganti lewat config).

## Status

**Fase 0 — Fondasi selesai.** Belum ada fitur remote desktop (listener UDP/TCP masuk Fase 1). Lihat `docs/tasks/phase-0.md`.

## Dokumen

| File | Isi |
|---|---|
| `PRD.md` | kebutuhan, non-goals, Definition of Success |
| `AGENTS.md` | aturan kerja untuk coding agent |
| `docs/adr/0001-server-architecture.md` | server rendezvous+relay, konfigurasi tidak hardcoded |
| `docs/adr/0002-serialization-crypto.md` | postcard, Noise XX, SPAKE2, DPAPI |
| `docs/protocol.md` | kontrak pesan v1 (26 tipe pesan, envelope 24 byte) |
| `docs/tasks/phase-0.md` | task breakdown fase fondasi (selesai) |
| `docs/tasks/phase-1.md` | task breakdown fase 1 — Windows↔Windows end-to-end (15 task) |

## Perintah

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check

cargo run -p deskmate-server -- --version
cargo run -p deskmate-server -- --check-config   # butuh DESKMATE_SERVER_PUBKEY
```

## Konfigurasi server

Tangga prioritas (tertinggi menang), per field — detail di `docs/adr/0001-server-architecture.md`:

| Prioritas | Sumber | Contoh |
|---|---|---|
| 1 | env | `DESKMATE_SERVER=host:port`, `DESKMATE_SERVER_PUBKEY=<64 hex>`, `DESKMATE_RELAY_PORT=21117` |
| 2 | `config.toml` | `%APPDATA%\Wekanz\Deskmate\config.toml` → `[server] host / rendezvous_port / relay_port / server_pubkey` |
| 3 | default build | `DESKMATE_DEFAULT_SERVER`, `DESKMATE_DEFAULT_SERVER_PUBKEY`, `DESKMATE_DEFAULT_RELAY_PORT` saat compile |
| 4 | fallback | `deskmate.wekanz.id`, 21116, 21117 |

`server_pubkey` **wajib** (64 hex, X-7) — tanpa itu klien menolak jalan. Log: `DESKMATE_LOG=error|warn|info|debug|trace` (default `info`).

Contoh `config.toml` (self-host di VPS sendiri):

```toml
[server]
host = "pc.rumahku.id"
rendezvous_port = 21116
relay_port = 21117
server_pubkey = "0123…cdef"   # 64 karakter hex, kunci publik server kamu
```

## Prasyarat dev

| Alat | Status di mesin ini |
|---|---|
| Rust 1.98+ | ✅ terpasang |
| Git | ✅ |
| Flutter SDK | ✅ 3.50.3 (`C:\flutter`) |
| Python / make | ❌ tidak dipakai (jangan tambah `Makefile`) |

## Build APK release (Android)

Server default di-bake saat compile Rust (tangga prioritas #3):

```bash
export DESKMATE_DEFAULT_SERVER=43.129.52.52 \
       DESKMATE_DEFAULT_SERVER_PUBKEY=<64 hex pubkey server> \
       DESKMATE_DEFAULT_RELAY_PORT=21117
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o app/android/app/src/main/jniLibs build --release -p deskmate-mobile
cd app && flutter build apk --release
# hasil: app/build/app/outputs/flutter-apk/app-release.apk (universal, ~50 MB)
```

APK release ditandatangani debug key (`signingConfigs.debug` di
`app/android/app/build.gradle.kts`) — cukup untuk sideload. Kalau build-time
default berubah, `cargo clean -p deskmate-core -p deskmate-mobile` dulu supaya
`option_env!` di `config.rs` ikut terkompilasi ulang.

## Struktur

```
crates/deskmate-core/    library: config, device_id, error (protokol/crypto/transport menyusul)
crates/deskmate-server/  binary: rendezvous + relay (Fase 1)
app/                     Flutter (Fase 2)
```
