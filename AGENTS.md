# AGENTS.md — Wekanz Deskmate

Panduan kerja untuk coding agent yang mengerjakan repo ini. **Baca ini dulu, lalu `PRD.md` dan `docs/adr/`.**

## Baca sebelum menulis kode

| Dokumen | Isi |
|---|---|
| `PRD.md` | kebutuhan ber-ID (H-/V-/S-/X-), non-goals, Definition of Success |
| `docs/adr/*.md` | keputusan yang sudah dipatok — jangan dibuka ulang tanpa ADR baru |
| `docs/protocol.md` | kontrak pesan (dibuat di F0-2) |
| `docs/tasks/phase-*.md` | task breakdown: satu task = satu commit |

## Stack (sudah dipatok)

- **Core & server:** Rust (edition 2024), workspace di `crates/`
- **UI:** Flutter, satu codebase di `app/` untuk Windows & Android (masuk Fase 2)
- **Jembatan:** `flutter_rust_bridge` v2 (Fase 2)
- **Kotlin slice:** hanya untuk decoder video `MediaCodec` → `Texture` Flutter (ADR-0009) dan `MediaProjection` / `AccessibilityService` (Fase 3)

## Perintah

| Fungsi | Perintah |
|---|---|
| Build semua | `cargo build --workspace` |
| Test | `cargo test --workspace` |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| Format cek | `cargo fmt --all -- --check` |
| Format perbaiki | `cargo fmt --all` |
| Server (Fase 1) | `cargo run -p deskmate-server` / `DESKMATE_SERVER=127.0.0.1:21116` untuk dev |

`make` **tidak terpasang** di mesin pengembangan (Windows). Jangan tambah `Makefile`; pakai `cargo` atau `.cmd` script.

## Struktur repo

```
PRD.md
AGENTS.md
README.md
docs/
  adr/            keputusan satu per file, NNNN-slug.md
  tasks/          task breakdown per fase
  protocol.md     kontrak pesan (F0-2)
crates/
  deskmate-core/  library: config, protokol, crypto, transport (tanpa UI)
  deskmate-server/ binary: rendezvous + relay
app/              Flutter (Fase 2)
```

## Aturan keras

1. **Scope:** kerjakan hanya task yang diminta. Jangan sentuh file di luar daftar "File tersentuh" milik task. Kalau butuh mengubah file lain, tanya dulu.
2. **Non-goals PRD §4 adalah batas keras.** Kalau sebuah task tampak butuh item di luar scope, berhenti dan tanya.
3. **Acceptance criteria harus bisa dijalankan.** Tanpa itu, tanya. "Tombol X berfungsi" bukan kriteria.
4. **Keputusan di `docs/adr/` tidak diubah** tanpa ADR baru. ADR yang sudah ada di-patch, bukan digandakan.
5. **Alamat server hanya di modul `config`** (`crates/deskmate-core/src/config.rs`). Tidak boleh ada string `deskmate.wekanz.id` di file lain mana pun, selain `docs/` dan `README.md`.
6. **`server_pubkey` wajib dipin.** Jangan pernah menulis jalur kode yang menyambung tanpa verifikasi kunci server (X-7).
7. **Tidak ada dependensi baru** tanpa alasan tertulis + persetujuan. Untuk Fase 0–1 cukup `std`; tambahan pertama yang diizinkan hanya yang tercantum di task.
8. **Tidak ada `unsafe`** di `deskmate-core` tanpa komentar `// SAFETY:` dan alasan. Kode Windows-only dibungkus `#[cfg(windows)]`, jangan taruh di jalur lintas-platform.
9. **Tidak ada rahasia di repo** — keypair, password, token, `.env` masuk `.gitignore`.
10. **Satu task = satu commit** dengan pesan `F0-3: <ringkasan>`. Jangan gabung beberapa task dalam satu commit.
11. **Jangan menghapus/menulis ulang dokumen di `docs/`** kecuali task-nya memang tentang itu.
12. **Berhenti dan tanya** kalau: arsitektur berubah, need dependensi baru, acceptance criteria ambigu, atau menemukan bug di luar scope.

## Konvensi kode

- Pesan error/`Display`: Inggris. Bahasa UI: **Inggris profesional saja** (keputusan pemilik, 2026-12-16; PRD X-5 diubah sesuai). Tidak ada file terjemahan; baru dibuat bila bahasa lain diminta kelak.
- Semua error pakai kode dari enum `ErrorCode` (X-4): `auth_failed`, `peer_offline`, `nat_failed`, `timeout`, `busy`, `rejected`, `version_mismatch`, `server_key_mismatch`, `rate_limited`, `internal`.
- Log via `log` crate, level `debug/info/warn/error`; jangan log payload/secret.
- Nama modul singkat: `config`, `protocol`, `crypto`, `transport`, `capture`, `input`.
- ID perangkat: 9 digit — lihat penurunan ID di ADR/protocol, jangan ubah format.

## Definisi selesai (per task)

- [ ] `cargo test --workspace` hijau
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` bersih
- [ ] `cargo fmt --all -- --check` bersih
- [ ] Acceptance criteria task terpenuhi, dibuktikan output nyata (bukan klaim)
- [ ] Tidak ada file di luar "File tersentuh"
- [ ] Test baru menutup perilaku yang ditambahkan (bukan sekadar kompilasi)
