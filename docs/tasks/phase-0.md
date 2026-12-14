# Task Breakdown — Fase 0 (Fondasi)

Tujuan fase: repo bisa di-build, dites, dan aturannya terdokumentasi — **sebelum** satu baris fitur remote desktop ditulis. Selesai fase ini = `cargo test --workspace` hijau pada repo yang (hampir) kosong, dan semua keputusan punya rumah.

Aturan: satu task = satu commit. Kerjakan berurutan.

---

## F0-1 — Workspace scaffold ✅ (sudah dikerjakan)

- **Tujuan:** cargo workspace dengan dua crate + `AGENTS.md` + `.gitignore` + `README.md`.
- **File tersentuh:** `Cargo.toml`, `crates/deskmate-core/**`, `crates/deskmate-server/**`, `.gitignore`, `AGENTS.md`, `README.md`, `docs/tasks/phase-0.md`.
- **Acceptance criteria:**
  - `cargo test --workspace` hijau.
  - `cargo run -p deskmate-server -- --version` mencetak versi.
  - `deskmate-core/src/config.rs` adalah satu-satunya file kode yang memuat string `deskmate.wekanz.id`.

## F0-2 — Kontrak protokol (dokumen) ✅ (sudah dikerjakan)

- **Hasil:** `docs/protocol.md` v1 — envelope 24 byte, 26 tipe pesan, handshake 4 langkah + consent, transport binding, ErrorCode, timer. Keputusan serialisasi & kripto di `docs/adr/0002-serialization-crypto.md` (postcard 1.2, Noise XX via snow 0.10, password via SPAKE2 → PRD H-2 diubah ke DPAPI).

- **Tujuan:** `docs/protocol.md` — envelope pesan, daftar tipe pesan, field, arah, versi.
- **File tersentuh:** `docs/protocol.md`, `PRD.md` (hanya menambah tautan bila perlu).
- **Isi minimal (semua dirancang, belum diimplementasi):**
  - Header envelope: `magic`, `version: u8`, `msg_type: u16`, `session_id`, `payload_len`; payload = bincode/JSON berversi (pilih salah satu dan catat di ADR).
  - Daftar tipe pesan: `hello`, `auth_challenge`, `auth_response`, `auth_ok`, `auth_failed`, `consent_request`, `consent_response` (H-4), `video_frame` (UDP), `input_event` (tap/move/key/modifier), `ping`/`pong`, `bye`.
  - Handshake 4 langkah (X-1): `hello` → `auth_challenge` → `auth_response` → `auth_ok`.
  - Kode alasan penolakan memakai enum `ErrorCode` (X-4).
- **Acceptance criteria:** setiap pesan punya field + satuan + arah; ada bagian "versi & kompatibilitas" (cara klien menolak versi tak cocok → `version_mismatch`); tidak ada field yang "TBD".

## F0-3 — Modul `config` + test resolusi (X-6, X-7) ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/config.rs` — `resolve(&Sources)` murni, `resolve_from_process()`, `default_config_path()`, `ServerConfig` + `ConfigError`. 24 test (env→file→build→fallback, port default, pubkey hex 64, host lowercased, IPv6 bracket, toml ketat).
- **Catatan urutan:** F0-4 (ErrorCode) dikerjakan **lebih dulu** dari F0-3 karena acceptance F0-3 mensyaratkan error memakai `ErrorCode`; `ConfigInvalid` ditambah sebagai nilai 11.
- **Dependensi baru (disetujui):** `serde 1.0.230` (derive) + `toml 1.2.3` — hanya untuk parse `config.toml`.

- **Tujuan (asli):** implementasi tangga prioritas alamat server: env `DESKMATE_SERVER` → `config.toml` → `option_env!("DESKMATE_DEFAULT_SERVER")` → fallback.
- **File tersentuh:** `crates/deskmate-core/src/config.rs`, `crates/deskmate-core/src/lib.rs`, `crates/deskmate-core/Cargo.toml` (boleh tambah `serde` + `toml` + `serde_json` di sini — **satu-satunya** tempat dependensi baru diizinkan untuk F0).
- **Implementasi:** struct `ServerConfig { host, rendezvous_port, relay_port, server_pubkey }`; fungsi `resolve(env, file_content, build_default) -> Result<ServerConfig, Error>` yang **murni** (sumber input dioper sebagai parameter → gampang dites tanpa memodifikasi env proses). Test: env menang atas file; file menang atas build default; build default menang atas fallback; port default 21116/21117; pubkey invalid → error; host kosong → error.
- **Acceptance criteria:** semua test di atas lulus; `grep -rn "deskmate.wekanz.id" crates/` hanya kena `config.rs`; error pakai `ErrorCode`; tidak ada `std::env` dipanggil di dalam fungsi murni.

## F0-4 — Enum `ErrorCode` (X-4) ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/error.rs` — 12 varian (0..10 wire + `ConfigInvalid` = 11, lokal), `as_u8`/`from_u8`/`as_str`/`parse`, `Display`, test round-trip + angka wire dikunci.

- **Tujuan:** satu enum yang dipakai seluruh crate untuk kode alasan.
- **File tersentuh:** `crates/deskmate-core/src/error.rs`, `crates/deskmate-core/src/lib.rs` (export).
- **Implementasi:** minimal 10 varian dari AGENTS.md; `Display` dalam Inggris; `as_str()` snake_case stabil; test round-trip string ↔ varian.
- **Acceptance criteria:** 10+ varian, `as_str()` cocok dengan string test, `to_string()` tidak terduplikasi.

## F0-5 — Penurunan ID perangkat (H-1) ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/device_id.rs` — `device_id_from_pubkey(&[u8]) -> String` = `SHA-256(pubkey)` 8 byte pertama (BE) mod 10^9, zero-pad 9 digit; `is_valid_device_id(&str)` (hanya 9 digit ASCII). Test vector dipatok: pubkey `[0xaa;32]` → `079373600`, `[0xbb;32]` → `638031716`, `[0x00;32]` → `061709175` (uji padding nol).
- **Dependensi:** `sha2 0.11.3` (hash yang sama dipakai `host_fingerprint` di `docs/protocol.md` §4).

- **Tujuan (asli):** fungsi deterministik `device_id_from_pubkey` (9 digit).
- **File tersentuh:** `crates/deskmate-core/src/device_id.rs`, `crates/deskmate-core/src/lib.rs`.
- **Implementasi:** ambil byte dari hash pubkey (SHA-256 atau BLAKE3 — pilih satu), modulo 10^9, zero-pad 9 digit. Test: input sama → ID sama; beda pubkey → beda ID (uji beberapa); selalu 9 digit; semua digit numerik.
- **Acceptance criteria:** test-tesnya lulus; tidak ada pemotongan bit/byte yang ditulis `unsafe`.

## F0-6 — Setup log + perintah skrip ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-server/src/main.rs` — arg parser (`--version`, `--help`, `--check-config`), `DESKMATE_LOG` (`error|warn|info|debug|trace|off`, default `info`, nilai tak dikenal → `info`), `log` + `env_logger 0.11.13`; `--check-config` mencetak host/port/pubkey **ter-mask** dan exit 0, error config → exit 1. Diverifikasi end-to-end termasuk membaca `%APPDATA%\Wekanz\Deskmate\config.toml` asli.

- **Tujuan (asli):** logging `log` + `env_logger` di binary server; `DESKMATE_LOG` mengatur level tanpa rebuild (X-3).
- **File tersentuh:** `crates/deskmate-server/src/main.rs`, `crates/deskmate-server/Cargo.toml`, `README.md`.
- **Acceptance criteria:** `DESKMATE_LOG=debug cargo run -p deskmate-server -- --check-config` mencetak log level debug; tanpa env hanya `info`; `--check-config` mencetak konfigurasi server yang ter-resolve (host + port; **pubkey dicetak ter-mask**) lalu exit 0; tidak ada secret di log.

---

## Urutan & estimasi kasar

| Task | Urutan | Perkiraan |
|---|---|---|
| F0-1 | ✅ selesai | — |
| F0-2 | ✅ selesai | — (diskusi desain) |
| F0-4 | ✅ selesai | — (dikerjakan sebelum F0-3) |
| F0-3 | ✅ selesai | — |
| F0-5 | ✅ selesai | — |
| F0-6 | ✅ selesai | — |

**Fase 0 selesai** (14 Des 2026): 44 test hijau (`cargo test --workspace`), clippy `-D warnings` bersih, fmt bersih. Lanjut ke Fase 1: host Windows (DXGI capture, SendInput, transport UDP/TCP) + viewer Windows, dites dua instance.
