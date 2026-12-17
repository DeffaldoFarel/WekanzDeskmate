# ADR-0002 — Serialisasi wire format & suite kriptografi

- **Status:** Diterima
- **Tanggal:** 14 Desember 2026
- **Konteks:** F0-2 (`docs/protocol.md`), PRD §6, §9, X-1, X-7, H-2

## Konteks

`docs/protocol.md` mendefinisikan envelope + ~24 tipe pesan. Untuk itu perlu dipilih: (1) cara encode payload, (2) kerangka kripto untuk kanal, (3) cara memverifikasi password unattended tanpa membocorkannya.

## Keputusan

### 1. Payload: `postcard` 1.2

- Encode biner, varint, deterministik, tanpa skema terpisah (turunan dari struct Rust).
- Dipilih karena: lebih kecil & lebih cepat dari JSON untuk `INPUT_MOUSE`/`VIDEO_FRAME` yang frekuensinya tinggi; tidak butuh allocator; format stabil (dipakai ekosistem embedded).
- **Aturan:** urutan field di struct = urutan di wire. Menambah field hanya di akhir, dan hanya di bawah naiknya `version` envelope. Field yang dihapus tidak boleh dipakai ulang.

### 2. Kanal terenkripsi: Noise Protocol `Noise_XX_25519_ChaChaPoly_BLAKE2s` via `snow` 0.10

- Pola **XX**: autentikasi timbal-balik, kedua pihak tidak perlu tahu kunci statis lawan sebelumnya.
- Alasan bukan IK: kunci publik host memang tersedia dari server, tapi mempercayai server untuk kunci host membuka jalan MITM yang dikendalikan server — bertentangan dengan prinsip "server buta isi" (§9 PRD). XX + verifikasi password memberi autentikasi tanpa mempercayai server.
- Binding kunci: `server_pubkey` (X-7) diverifikasi pada handshake ke server, terpisah dari Noise.
- Payload envelope setelah handshake = ciphertext Noise transport (tidak ada header Noise tambahan di dalam payload).

### 3. Password unattended: SPAKE2 (`spake2` 0.4), bukan challenge-response HMAC

| Opsi | Serangan | Verdict |
|---|---|---|
| Hash password (argon2) + challenge-response HMAC | Penyerang dapat challenge dari host, menyambung-putus ribuan kali, lalu menebak password **offline** tanpa batas terhadap pasangan (challenge, response) | ❌ ditolak |
| **SPAKE2** (PAKE) | Penyerang yang merekam pertukaran tetap harus menebak online; satu tebakan = satu sesi handshake | ✅ dipilih |

**Konsekuensi langsung:** host harus bisa memakai password asli untuk komputasi SPAKE2, jadi **password tidak bisa disimpan sebagai hash satu arah**. Disimpan sebagai ciphertext dengan **Windows DPAPI** (scoped ke user/mesin itu) di `%APPDATA%\Wekanz\Deskmate\`. Ini **mengubah PRD H-2** (lihat patch di PRD).

### 4. Hash password tidak dipakai untuk verifikasi

Argon2 0.6 tetap relevan hanya bila nanti ada mode "verifikasi tanpa SPAKE2" (mis. login admin lokal). Tidak dipakai di wire protocol.

## Konsekuensi

**Positif**
- Tidak ada offline dictionary attack terhadap password unattended.
- Web format kecil: `INPUT_MOUSE` ±13 byte payload, `VIDEO_FRAME` header 22 byte.
- Tidak bergantung pada PKI/sertifikat — cocok untuk self-host.

**Negatif / biaya**
- Password tersimpan reversibel (terenkripsi DPAPI). Kalau user account Windows itu disusupi, password bisa diambil. Mitigasi: DPAPI current-user scope, dokumentasikan, dan sarankan password berbeda dari password Windows.
- SPAKE2 lebih rumit dari HMAC; tambahan 2 dependensi (`spake2`, `argon2` bila perlu).
- Kunci identitas perangkat (Ed25519) harus punya penyimpanan aman di Android (nanti: Android Keystore).

## Alternatif yang ditolak

| Alternatif | Alasan |
|---|---|
| JSON payload | overhead 3–6× untuk pesan frekuensi tinggi; angka desimal untuk koordinat bikin diff porting antar-bahasa rawan |
| Protobuf / prost | butuh `.proto` + codegen; untuk satu repo Rust→Rust tanpa lintas bahasa, postcard lebih sederhana |
| TLS 1.3 dengan self-signed cert + pinning | butuh PKI dan sertifikat per host; Noise lebih pas untuk kunci identitas perangkat |
| Noise IK | autentikasi host bergantung pada kunci yang diberitakan server |
| Enkripsi hanya di layer aplikasi dengan AES-GCM kunci dari password | kunci turunan password lemah & tidak menyelesaikan distribusi kunci |

## Tindak lanjut

- [x] `serde` + `toml` ditambahkan **lebih awal** di F0-3 (hanya untuk parse `config.toml`, bukan untuk wire) — menyimpang dari catatan awal "jangan di F0-3", dicatat di `docs/tasks/phase-0.md`
- [ ] Fase 1: tambah `postcard`, `snow`, `spake2`, `ed25519-dalek` **saat task handshake dimulai**
- [ ] Fase 1: simpan password host via DPAPI (`windows` crate), tulis test yang memastikan tidak pernah plaintext di disk/log
- [x] Fase 2: kunci identitas Android disimpan di Android Keystore _(2026-12-17: seed Ed25519 dibungkus AES-256-GCM key AndroidKeyStore; file `identity.key.enc`, migrasi dari `identity.key` lama; `docs/test-evidence/android-keystore-identity-2026-12-17.txt`)_
