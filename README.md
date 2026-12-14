# Wekanz Deskmate

Remote desktop internal: kendalikan PC Windows dari Android (dan antar-Windows untuk pengujian), dengan akses unattended lewat ID + password. Server sendiri di `deskmate.wekanz.id` (default build; bisa diganti lewat config).

## Status

**Fase 0 — Fondasi.** Belum ada fitur remote desktop. Lihat `docs/tasks/phase-0.md`.

## Dokumen

| File | Isi |
|---|---|
| `PRD.md` | kebutuhan, non-goals, Definition of Success |
| `AGENTS.md` | aturan kerja untuk coding agent |
| `docs/adr/0001-server-architecture.md` | server rendezvous+relay, konfigurasi tidak hardcoded |
| `docs/tasks/phase-0.md` | task breakdown fase fondasi |

## Perintah

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo run -p deskmate-server -- --version
```

## Prasyarat dev

| Alat | Status di mesin ini |
|---|---|
| Rust 1.98+ | ✅ terpasang |
| Git | ✅ |
| Flutter SDK | ❌ belum — dibutuhkan mulai Fase 2 (`app/`) |

## Struktur

```
crates/deskmate-core/    library: config, protokol, crypto, transport
crates/deskmate-server/  binary: rendezvous + relay
app/                     Flutter (Fase 2)
```
