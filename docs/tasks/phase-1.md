# Task Breakdown — Fase 1 (Windows ↔ Windows, end-to-end)

Tujuan fase: **satu sesi remote desktop Windows ke Windows benar-benar jalan** — connect lewat ID + password, unattended, layar tampil, input masuk, lewat server sendiri. Tanpa Android (Android = Fase 2).

Definition of Done fase ini = seluruh checklist "Ukuran keberhasilan" PRD §10 untuk jendela Windows↔Windows terpenuhi, dibuktikan dengan eksekusi dua instance.

Aturan tetap berlaku: satu task = satu commit (`F1-N: …`), `cargo test --workspace` + clippy `-D` + fmt hijau tiap task, acceptance criteria harus bisa dijalankan.

---

## Ringkasan 15 task

| # | Task | Butuh | Perkiraan |
|---|---|---|---|
| F1-1 | Wire codec: envelope + 26 pesan (postcard) | — | 3–4 jam |
| F1-2 | Identitas perangkat: Ed25519 keypair + penyimpanan | — | 2 jam |
| F1-3 | Handshake Noise XX + sesi terenkripsi | F1-1, F1-2 | 4–6 jam |
| F1-4 | Password SPAKE2 + DPAPI + rate limit | F1-3 | 3–4 jam |
| F1-5 | Transport: TCP framing + UDP datagram + batas | F1-1 | 3 jam |
| F1-6 | Server: rendezvous (REGISTER/LOOKUP/PEER_ADDR) | F1-1 | 3–4 jam |
| F1-7 | Server: relay (RELAY_ALLOC/RELAY_OK, token, passthrough) | F1-6 | 3 jam |
| F1-8 | Hole punching + fallback relay | F1-5, F1-6, F1-7 | 4 jam |
| F1-9 | Capture Windows: DXGI → frame MJPEG | F1-5 | 4–6 jam |
| F1-10 | Pipeline video: VIDEO_CONFIG/FRAME/FRAGMEN/FEEDBACK | F1-9 | 4 jam |
| F1-11 | Input: HID map + SendInput | F1-5 | 3–4 jam |
| F1-12 | Host Windows: tray, ID, password, 1 sesi, stop, autostart | F1-3..F1-11 | 6–8 jam |
| F1-13 | Viewer Windows (tanpa Flutter): CLI + dump frame | F1-3..F1-10 | 3–4 jam |
| F1-14 | Uji end-to-end + Definition of Success (termasuk lock screen) | semua | 4–6 jam |
| F1-15 | Deploy server ke VPS + firewall + unit systemd | F1-6, F1-7 | 2 jam |

Jalur kritis: F1-1 → F1-2 → F1-3 → F1-4 → F1-5 → F1-6/7/8 → F1-9/10/11 → F1-12 → F1-13 → F1-14.

---

## F1-1 — Wire codec: envelope + payload postcard ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/protocol/{mod.rs,envelope.rs,msg.rs}` — envelope 24 byte BE (`Envelope::parse_header/encode`, `encode`/`decode` stream, `decode_datagram` ketat), 26 struct payload + enum `Message` (`msg_type()`, `encode_payload()`, `decode_payload()`), `encode_message`/`decode_message`, `VideoFrame` 22-byte header tetap, `may_be_plaintext()`, `CodecError` (BadMagic → senyap, VersionMismatch → `version_mismatch`, lain → `protocol_error`). Konstanta: `MAX_DATAGRAM 1200`, `MAX_VIDEO_CHUNK 1138`, `MAX_PAYLOAD_LEN 1 MiB`.
- **Dependensi:** `postcard 1.2.0` (`default-features=false`, `use-std`).
- **Ukuran nyata (test `payload_size_report`):** HELLO 50 B · INPUT_MOUSE 8 B · INPUT_KEY 4 B · PING 20 B · VIDEO_CONFIG 9 B · header VIDEO_FRAME 22 B.
- **Doc sinkron:** `docs/protocol.md` §2/§3 diperbaiki ("tiga pesan handshake" bukan empat) + §5.11 consent ditambah, §5.12 server. 26 nomor + nama dicek cocok doc↔kode.
- **Temuan untuk F1-3:** payload `VIDEO_FRAME` header dikodekan BE tetap (bukan varint postcard) sesuai §5.2.

- **Tujuan (asli):** semua 26 pesan `docs/protocol.md` v1 bisa di-encode/decode.
- **File tersentuh:** `crates/deskmate-core/src/protocol/{mod.rs,envelope.rs,msg.rs}`, `crates/deskmate-core/Cargo.toml` (tambah `postcard 1.2`), `crates/deskmate-core/src/lib.rs`.
- **Implementasi:**
  - `Envelope { magic, version, msg_type, flags, session_id, seq, payload_len }` — encode/decode 24 byte big-endian; `encode() -> Vec<u8>`, `decode(&[u8]) -> Result<(Envelope, &[u8])>`.
  - Enum `Message` dengan 26 varian + `#[repr(u16)]` = nomor dari §3 (konstanta `msg_type` sebagai `u16`).
  - Helper payload → postcard: `encode_payload<T: Serialize>`, `decode_payload<T: DeserializeOwned>`.
  - Validasi: magic salah → error tanpa balasan; `payload_len` > 1 MiB → `protocol_error`; panjang sisa kurang → error.
- **Acceptance criteria:**
  - Round-trip setiap 26 varian lulus (test table-driven).
  - Envelope tetap 24 byte; `INPUT_MOUSE` ≤ 16 byte payload; `VIDEO_FRAME` header 22 byte.
  - Magic salah / versi 99 / payload_len 2 MiB → error dengan `ErrorCode` yang benar (`protocol_error` / `version_mismatch`).
  - Tidak ada nomor `msg_type` duplikat (test membandingkan dengan tabel §3).
  - `postcard` + `serde` derive sudah dipakai; tidak ada `serde_json`.

## F1-2 — Identitas perangkat: Ed25519 keypair + penyimpanan ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/identity.rs` — `DeviceIdentity` (`generate`, `from_seed`, `public_key`, `device_id`, `host_fingerprint`, `sign`, `verifying_key`), `load_or_create(path)` (buat kalau belum ada, **error** kalau file korup — tidak pernah menimpa), `save(path)` + `to_file_text`/`from_file_text` (format `deskmate-identity-v1\n<64 hex>`), `verify_signature`, `fingerprint`, `default_identity_path()` (`%APPDATA%\Wekanz\Deskmate\identity.key`), `IdentityError` (Corrupt → `ConfigInvalid`, lain → `Internal`). `Debug` tidak membocorkan seed (test).
- **Penyimpanan aman:** Windows `icacls <file> /inheritance:r /grant:r <USER>:F` → terverifikasi nyata: `DESKTOP-K2HQAT4\USER:(F)` saja; Unix 0600 (test `#[cfg(unix)]`).
- **Dependensi:** `ed25519-dalek 3.0.0`, `getrandom 0.4.4`.
- **Test vector dipatok:** seed `[0xaa;32]` → `device_id=928709851`; `[0xbb;32]` → `536011031`. (ID = `device_id_from_pubkey(pubkey)`, **bukan** hash seed — dua penanda awal salah dan sudah dibetulkan.)
- **Catatan:** test `load_or_create_prints_the_real_id` dan `saved_file_acl_is_current_user_only` mencetak bukti dengan `--nocapture`.

- **Tujuan (asli):** tiap instalasi punya keypair permanen; ID 9 digit = turunan pubkey (F0-5).
- **File tersentuh:** `crates/deskmate-core/src/identity.rs`, `crates/deskmate-core/src/lib.rs`, `crates/deskmate-core/Cargo.toml` (tambah `ed25519-dalek 3.0`).
- **Implementasi:** `DeviceIdentity { private: Ed25519PrivateKey, public: Ed25519PublicKey }`; `load_or_create(path) -> Result<DeviceIdentity>`; tulis kunci ke `%APPDATA%\Wekanz\Deskmate\identity.key` dengan permission user-only (Windows: ACL user; `std::fs` + `icacls` atau `windows` crate); `device_id()` → `device_id_from_pubkey(public)`. `host_fingerprint()` = `SHA-256(pubkey)[0..16]` (§4).
- **Acceptance criteria:**
  - Load dua kali → kunci sama, ID sama.
  - `identity.key` tidak pernah ditulis ke repo (ada di `.gitignore`) dan bukan di `docs/`/`logs/`.
  - Directory lain di Windows tidak bisa baca file (uji ACL; minimal cek permission user-only).
  - Test: keypair baru → ID valid 9 digit; `host_fingerprint` 16 byte konsisten.

## F1-3 — Handshake Noise XX + sesi terenkripsi ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/crypto/{mod.rs,noise.rs,confirm.rs}` — `Handshake::{initiator,responder,write,read,remote_static,handshake_hash,is_finished,is_turn,finish}` → `Transport::{encrypt,decrypt,remote_static}`; `NoiseError` (`Decrypt` → `protocol_error`, `Handshake` → `auth_failed`, sisanya `internal`); `Transcript::{new,push,bytes,hash}`, `key_confirm(key, &transcript)`, `key_confirm_hash`, `tags_match` (constant-time).
- **Keputusan desain (ditulis ke `docs/protocol.md` §4):** envelope payload `HELLO`/`AUTH_CHALLENGE`/`AUTH_RESPONSE` = pesan Noise 1/2/3, field protokolnya ada *di dalam* payload Noise. `flags.bit0` tetap 0 untuk ketiganya; `AUTH_OK` ke atas = Noise transport + bit0=1.
- **Kunci statis Noise** = X25519 turunan identitas Ed25519: `DeviceIdentity::{x25519_secret,x25519_public}` + `identity::x25519_public_from_ed25519()` untuk mencocokkan `remote_static()` dengan pubkey yang diiklankan.
- **Circularity ditemukan & diselesaikan:** `key_confirm_viewer` dikirim di dalam `AUTH_RESPONSE` → transcript viewer = `HELLO‖AUTH_CHALLENGE`, transcript host = `HELLO‖AUTH_CHALLENGE‖AUTH_RESPONSE`. Dicatat di §4.1.
- **Ukuran nyata:** frame HELLO (envelope+Noise msg1) = **106 byte** (payload 82 = 32 ephemeral + 50 postcard(Hello)). `chunk 1138 + tag 16 + 24 + 22 = 1200` terverifikasi di test.
- **Vektor terkunci:** key_confirm(transcript `hello-frame|challenge-frame|response-frame`, key `0xaa`*32) = `ed7bd6dddd864439ebd7533b251467ab0b9146d3d10bcd110819510f8037ac1a`, dicek silang `hashlib.blake2s` Python.
- **Dependensi:** `snow 0.10.3`, `blake2 0.11.0`.

- **Tujuan (asli):** kanal terenkripsi Noise XX (ADR-0002) antara dua peer, plus key confirmation transcript.
- **File tersentuh:** `crates/deskmate-core/src/crypto/{noise.rs,confirm.rs}`, `crates/deskmate-core/src/crypto/mod.rs`, `crates/deskmate-core/Cargo.toml` (tambah `snow 0.10.3`).
- **Implementasi:** `NoiseSession::new_initiator/responder(identity)`; tiga pesan handshake (→ e, ← e ee se, → s se) memetakan ke `HELLO`/`AUTH_CHALLENGE`/`AUTH_RESPONSE`; setelah itu `encrypt(plaintext) -> Vec<u8>` / `decrypt(ciphertext) -> Result<Vec<u8>>`. Key confirmation = keyed-BLAKE2s(kunci sesi, transcript) sesuai §4.1.
- **Acceptance criteria:**
  - Test loopback (dua `NoiseSession` di memori) → handshake selesai, pesan dua arah roundtrip.
  - Ciphertext 1 byte diubah → decrypt gagal (`protocol_error`), bukan plaintext sampah.
  - Transcript diubah (HELLO beda) → key confirmation gagal.
  - `snow` config string persis `Noise_XX_25519_ChaChaPoly_BLAKE2s`.

## F1-4 — Password SPAKE2 + DPAPI + rate limit ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/auth/{mod.rs,spake2.rs,password_store.rs,rate_limit.rs}` —
  - `HostAuth::start(password, host_id, viewer_id) → (HostAuth, msg_host)` / `.finish(msg_viewer) → [u8;32]`; `ViewerAuth` sama dengan `start_a`. Peran: viewer=A, host=B, identitas = 9 digit ID masing-masing. `session_key = BLAKE2s-256("deskmate-session-key-v1" ‖ spake2_key)`. `AuthError` (`WrongPassword`→`auth_failed`, `EmptyPassword`→`config_invalid`, `Spake2`→`protocol_error`).
  - `PasswordStore` (`new`, `default_path`, `set`, `get`, `has`, `clear`) — Windows: DPAPI via `CryptProtectData`/`CryptUnprotectData` (windows-sys raw FFI), file `DSMT-PW-DPAPI-1\n<blob>` di `%APPDATA%\Wekanz\Deskmate\password.bin`, ACL user-only; non-Windows debug: `DSMT-PW-DEV-1\n<plaintext>` 0600 (dev saja); non-Windows release: `Unsupported`. Password kosong = `clear()`.
  - `RateLimiter` (jam disuntik `now_secs`): 5 gagal / 60 s / ID → lockout 60 s (`Verdict::Allowed{attempts_left}` / `Locked{lockout_s}`), `record_failure`, `record_success`, `reset`.
  - `auth_mode_for(password_set, require_consent)` → 0/1/2 sesuai §4.
- **Bukti nyata (Windows):** file DPAPI 262 byte, header `DSMT-PW-DPAPI-1\n`, blob mulai `01 00 00 00 d0 8c 9d df` (version + provider GUID DPAPI). Plaintext password tidak ada di file (test `the_file_never_contains_the_plaintext`). `spake2_msg_host`/`spake2_msg_viewer` = 33 byte.
- **Dependensi:** `spake2 0.4.0`, `windows-sys 0.101.0` (features Win32_Foundation + Win32_Security_Cryptography, hanya `cfg(windows)`).
- **Integrasi:** test `auth::tests::*` merangkai SPAKE2 → `key_confirm` → tag cocok/tidak cocok; `limiter_blocks_the_sixth_attempt_end_to_end`; password dari `PasswordStore` dipakai SPAKE2.

- **Tujuan (asli):** membuktikan password unattended tanpa membocorkannya, dan menyimpannya aman.
- **File tersentuh:** `crates/deskmate-core/src/auth/{spake2.rs,password_store.rs,rate_limit.rs}`, `crates/deskmate-core/src/auth/mod.rs`, `crates/deskmate-core/Cargo.toml` (tambah `spake2 0.4`, `windows` crate hanya di `#[cfg(windows)]`).
- **Implementasi:**
  - `PasswordStore::set/get/has` — simpan via DPAPI (`CryptProtectData`/`CryptUnprotectData`) ke `%APPDATA%\Wekanz\Deskmate\password.bin`; tanpa DPAPI (Linux dev/test) → fallback file permission 600 **hanya** di `cfg(test)`/dev, bukan build Windows.
  - `Spake2::start_host(password)` / `Spake2::start_client(password)` → pesan `spake2_msg_*`; key derivasi ke sesi.
  - `RateLimiter`: 5 percobaan/menit per ID, lockout 60 s; `attempts_left` + `lockout_s` di `AUTH_CHALLENGE`.
- **Acceptance criteria:**
  - Handshake SPAKE2 test vector lulus (pakai test vector crate).
  - Password salah di sisi klien → `AUTH_FAILED{auth_failed}` pada percobaan tercatat (bukan crash, bukan timeout).
  - `password.bin` tidak berisi plaintext (grep 8-byte sampel password → tidak ada).
  - 5 percobaan salah → ke-6 `rate_limited` + `lockout_s=60`; setelah 60 s (dites dengan jam disuntik, bukan `sleep`) bisa lagi.
  - Password kosong → `CONSENT_ONLY` mode (`auth_mode=2`), bukan error.

## F1-5 — Transport: TCP framing + UDP datagram + batas ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-core/src/transport/{mod.rs,tcp.rs,udp.rs}` —
  - `tcp::write_frame` / `tcp::read_frame` (EOF bersih → `Ok(None)`; EOF/putus di tengah frame → `Codec(Truncated)`), `FramedStream<S>` (`send` mengisi `seq` dari counter mulai 1, `recv` menolak `seq` duplikat), `SeqWindow` (jendela 64, `seq=0` tidak dicek), `SEQ_WINDOW=64`.
  - `udp::encode_datagram` / `decode_datagram` (batas 1200 byte; lewat batas → `DatagramTooLarge` + `log::debug`, tidak dikirim), `MAX_VIDEO_FRAGMENT = 1138`.
  - `TransportError::{Io{kind,detail}, Codec(CodecError), DatagramTooLarge{len}, DatagramEmpty, DuplicateSeq{seq}}`; `code()` → I/O = `peer_offline`, sisanya `protocol_error` (Versi → `version_mismatch`), `is_silent()` meneruskan `BadMagic`.
- **Keputusan:** payload 1 MiB dicek lewat `Envelope::parse_header` **sebelum** alokasi payload (header 2 MiB ditolak tanpa buffer 2 MiB — test membuktikan tak hang/menunggu); `seq` diisi oleh `FramedStream`, bukan pemanggil.
- **Bukti nyata:** 1000 frame loopback TCP urut & utuh dalam **4,04 ms**; datagram 1138-byte chunk = `24 + 22 + 1138 = 1184` tanpa tag, `1200` dengan tag Noise; 1200 lolos, 1201 ditolak; frame terpotong → `protocol_error` bukan panic.
- **Dependensi:** `log 0.4.35` ditambahkan ke `deskmate-core` (untuk log debug datagram yang dibuang).

- **Tujuan (asli):** jalur reliable (TCP) dan datagram (UDP) dengan aturan envelope.
- **File tersentuh:** `crates/deskmate-core/src/transport/{tcp.rs,udp.rs,mod.rs}`.
- **Implementasi:** TCP: baca 24 byte header → `payload_len` → tepat N byte; tolak `payload_len` > 1 MiB; `seq` per channel; jendela duplikat 64. UDP: satu datagram = satu envelope; maksimum 1200 byte; paket > batas dibuang tanpa balasan.
- **Acceptance criteria:**
  - Test loopback TCP: 1000 pesan bolak-balik, urut, utuh.
  - Kirim `payload_len` 2 MiB → penerima menutup koneksi dengan `protocol_error`, bukan OOM.
  - UDP: paket 1138 byte lolos; 1201 byte ditolak (dicatat debug, tidak dikirim).
  - Koneksi putus di tengah payload → error terklasifikasi (`peer_offline` / `protocol_error`), bukan panic.

## F1-6 — Server: rendezvous ✅ (sudah dikerjakan)

- **Hasil:** crate `deskmate-server` sekarang punya lib (`src/lib.rs`) + `store.rs` + `rendezvous.rs`.
  - `store::Registry` — peta `id → PeerEntry{addr, local_port, pubkey, last_seen_secs}`; `register(&Register, from, now)` verifikasi tanda tangan → prune → cek tabrakan ID (key beda = `IdTaken`/`busy`), alamat **selalu** dari `from` (sumber datagram); `lookup(&id, now)`; `prune` (kedaluwarsa 90 s = 3× heartbeat 30 s); `HEARTBEAT_SECS=30`, `PEER_EXPIRE_SECS=90`.
  - `rendezvous::Rendezvous::handle(datagram, from, now_s, now) -> Reply` (murni: `Send`/`Ignore`/`Drop{code,reason}`) — `REGISTER`→`REGISTER_OK`, `LOOKUP`→`LOOKUP_OK`/`PEER_OFFLINE`, magic salah → `Ignore` senyap, pesan klien (PING dll) → `Drop{protocol_error}`. `serve_udp` loop socket dengan timeout 500 ms. `RateGate` anti-amplification: 60 balasan/IP/10 s (`rate_limited`).
  - `main.rs`: `--bind ADDR` (default `0.0.0.0:21116`), `Action::Run` benar-benar melayani UDP.
- **Perubahan kontrak:** `REGISTER` dapat field `signature: [u8;64]` (Ed25519 atas `"deskmate-register-v1" ‖ id ‖ pubkey ‖ local_port(BE) ‖ ttl_s(BE)`), plus `Register::signed` / `Register::verify` di core. Didokumentasikan di `docs/protocol.md` §5.12.
- **Bukti nyata:** test integrasi `crates/deskmate-server/tests/e2e_rendezvous.rs` men-spawn **binary asli**, menunggu banner "mendengarkan", lalu lewat UDP sungguhan: `REGISTER`→`REGISTER_OK` (heartbeat 30), `LOOKUP`→`LOOKUP_OK` (port = port klien, pubkey cocok), ID tak dikenal→`PEER_OFFLINE`, magic salah→**tidak ada balasan** (timeout 300 ms). **Lulus.**
- **Catatan:** `tokio` **belum** dipakai — rendezvous cukup satu loop UDP `std::net`; tokio ditunda ke F1-7 saat relay butuh TCP konkuren.

- **Tujuan (asli):** `deskmate-server` melayani `REGISTER`/`REGISTER_OK`/`LOOKUP`/`LOOKUP_OK`/`PEER_ADDR`/`PEER_OFFLINE` di UDP 21116.
- **File tersentuh:** `crates/deskmate-server/src/{lib.rs,store.rs,rendezvous.rs}`, `crates/deskmate-server/src/main.rs`, `crates/deskmate-server/Cargo.toml` (tambah `tokio` — lihat catatan dependensi).
- **Implementasi:** tabel `id → {addr, pubkey, last_seen}` di memori (RwLock); heartbeat 30 s; kedaluwarsa 90 s → `PEER_OFFLINE`; ID bertabrakan → tolak `REGISTER`; signature Ed25519 pada payload `REGISTER` diverifikasi.
- **Acceptance criteria:**
  - Test: register → lookup dari "viewer" mendapat addr+pubkey sama; setelah 90 s tanpa heartbeat → lookup dapat `PEER_OFFLINE`.
  - ID sama dua host berbeda → `REGISTER` kedua ditolak.
  - `REGISTER` dengan tanda tangan salah ditolak.
  - Server tidak pernah menyimpan/log password/payload (hanya metadata: id, addr, waktu).

## F1-7 — Server: relay ✅ (sudah dikerjakan)

- **Hasil:** `crates/deskmate-server/src/relay.rs` —
  - `RelayCore` (murni, jam disuntik): `park`/`unpark(generation)`/`parked`, `allocate→(token, sender)`, `attach(&token, now)` sekali pakai + TTL 60 s, `prune_allocations`, `active_sessions` (maks `MAX_SESSIONS=8`).
  - `Relay` (socket): `serve(listener)` accept loop + thread per koneksi; frame pertama menentukan peran — `REGISTER` (diverifikasi tanda tangannya) → diparkir + `REGISTER_OK`; `RELAY_ALLOC` → token, `RELAY_OK` ke viewer, `RELAY_ATTACH` ke host, lalu `bridge()` menyalin byte dua arah dengan `io` biasa (relay buta isi). `host_gone()` mendeteksi host yang hilang saat parkir.
  - `request_bridge(relay_addr, session_id, host_id) -> io::Result<TcpStream>` — setengah sisi viewer, dipakai F1-8/F1-12.
  - `main.rs`: `--relay-bind` (default `0.0.0.0:21117`), relay di-bind **sebelum** rendezvous supaya kegagalan TCP menghentikan startup.
- **Perubahan kontrak:** pesan baru `RELAY_ATTACH` (0x0509, server→host) membawa `session_id` + token. `ALL_MSG_TYPES` jadi 27. Didokumentasikan di `docs/protocol.md` §3, §5.12, dan bagian baru **§6.1** (desain "host parkir").
- **Bukti nyata:** `a_session_carries_bytes_both_ways_unchanged` (relay in-process: host parkir → viewer bridge → 16 byte bolak-balik utuh) · `binary_bridges_a_relay_session_between_two_real_sockets` (binary asli di-spawn, host & viewer socket nyata) · `a_viewer_asking_for_an_unparked_id_gets_peer_offline` · `a_host_with_a_bad_signature_is_turned_away` · token sekali pakai/kedaluwarsa/penuh.
- **Tanpa `tokio`:** relay pakai thread per koneksi. Untuk alat pribadi (maks 8 sesi) ini cukup, dan membuat test tidak butuh runtime async. `tokio` tetap belum menjadi dependensi.
- **Bug yang ketangkap test:** thread host lama memanggil `unpark(&id)` dan menghapus slot **baru** setelah host reconnect → diperbaiki dengan `generation` per slot (ada test regresi `an_older_connection_cannot_unpark_the_newer_slot`).

- **Tujuan (asli):** relay buta isi sebagai fallback.
- **File tersentuh:** `crates/deskmate-server/src/relay.rs`.
- **Implementasi:** TCP 21117; `RELAY_ALLOC{session_id, host_id}` → `RELAY_OK{relay_addr, relay_token}`; token 16 byte, TTL 60 s, sekali pakai, terikat session_id + kedua ID; setelah match → teruskan byte dua arah tanpa parsing.
- **Acceptance criteria:**
  - Token kedaluwarsa (60 s, jam disuntik) → ditolak.
  - Token dipakai dua kali → ditolak.
  - Data yang lewat relay identik byte-per-byte dengan yang dikirim (relay tidak mengubah apa pun).
  - Relay menolak ID yang tidak terdaftar di store (bukan open relay).

## F1-8 — Hole punching + fallback relay ✅ (sudah dikerjakan)

- **Hasil:**
  - `crates/deskmate-core/src/transport/punch.rs` — `punch(socket, peer, cfg)` simetris (3 probe × 2 s = **6 s** anggaran, `PUNCH_TOTAL`), `answer_probes(socket, timeout, stop)` untuk host (kembali segera setelah menjawab probe pertama), `classify()` → `Probe::{Ping,Pong,NotOurs}`, `ping_datagram`/`pong_datagram`, `PunchConfig::{default,fast,total}`, `PunchError::Timeout{attempts}` → `nat_failed`.
  - `crates/deskmate-core/src/transport/connect.rs` — `connect(host_id, session_id, &ConnectConfig) -> Link::{Direct{socket,peer,rtt,host_pubkey}, Relay{stream,relay,host_pubkey}}`: `LOOKUP` (2 percobaan, timeout 3 s) → punch → fallback `request_bridge`. `force_relay` melewati punch (hook "NAT sulit" + toggle UI nanti). **Satu socket UDP untuk LOOKUP, probe, dan sesi** — mapping NAT harus sama, ada test khusus.
  - `crates/deskmate-core/src/transport/relay.rs` — `request_bridge` **dipindah dari server crate** ke core (itu kode klien; viewer tidak boleh bergantung pada crate server). Server me-`pub use` ulang.
  - `crates/deskmate-server/src/rendezvous.rs` — `Reply::SendMany` + `datagram()`; LOOKUP pada host hidup sekarang mengirim **3 datagram**: `LOOKUP_OK` + `PEER_ADDR(role=1)` ke viewer, dan `PEER_ADDR(role=0)` ke host (poke) — supaya kedua NAT terbuka bersamaan.
- **Dokumentasi:** `docs/protocol.md` **§6.2** baru (probe PING/PONG: isi, tidak terenkripsi, kriteria berhasil, anggaran 6 s, aturan satu socket).
- **Bukti nyata:**
  - core: `two_peers_punching_simultaneously_both_succeed`, `punch_times_out_when_nobody_answers` (3 probe, ~300 ms dengan config fast), `punch_ignores_traffic_from_other_addresses`, `punch_restores_the_socket_timeout`, `punch_reports_attempts_used`.
  - e2e binary: `binary_supports_a_direct_udp_path_without_touching_the_relay` (relay dialihkan ke port mati; Direct tercapai, probe dan datagram sesi datang dari **port sumber yang sama**) · `binary_relays_a_forced_session_end_to_end` (force_relay → `Link::Relay`, byte bolak-balik lewat relay) · `binary_serves_...` sekarang juga memverifikasi ketiga datagram LOOKUP/PEER_ADDR.
- **Perilaku Windows yang harus ditangani:** ICMP port-unreachable muncul sebagai `WSAECONNRESET` (10054) pada `recv` UDP berikutnya — diperlakukan sebagai "belum ada jawaban", bukan error (kalau tidak, punch ke port mati langsung gagal alih-alih timeout).
- **Tanpa `tokio`:** semua I/O sinkron dengan timeout; tidak ada dependensi baru.

- **Tujuan (asli):** urutan koneksi §6: LOOKUP → PEER_ADDR → probe UDP → kalau gagal → relay.
- **File tersentuh:** `crates/deskmate-core/src/transport/{punch.rs,mod.rs}`.
- **Implementasi:** viewer menghubungi server, `PEER_ADDR` memberi alamat host; kirim probe UDP; host menghubungi alamat viewer; tingkap waktu 3 percobaan × 2 s; gagal → `RELAY_ALLOC`. `nat_type` diisi minimal: `open` / `cone` / `symmetric`.
- **Acceptance criteria:**
  - LAN / loopback: P2P langsung, relay **tidak** tersentuh (uji dengan relay dimatikan → sesi tetap jalan).
  - Simulasi NAT sulit (dua peer dipaksa relay-only oleh test flag) → sesi tetap jalan via relay.
  - Waktu keputusan fallback ≤ 6 s.

## F1-9 — Capture Windows: DXGI → frame ✅ (sudah dikerjakan)

- **Hasil:**
  - `crates/deskmate-core/src/capture/mod.rs` — `Frame { data, width, height, ts_us, codec, keyframe, frame_seq }` (Debug tidak membuang byte), `CaptureError::{Timeout, AccessLost, Unavailable, Internal}` (`Timeout` = bukan error, cuma "layar tidak berubah"), trait `ScreenCapture { next_frame, size }`, konstanta `DEFAULT_JPEG_QUALITY = 70`, `TARGET_FPS = 30`, `FRAME_WAIT_MS = 33`.
  - `crates/deskmate-core/src/capture/mjpeg.rs` — `pack_bgra(src, pitch, w, h, Rotation, &mut out)` (pack baris + rotasi 0/90/180/270, buffer dipakai ulang), `encode_bgra(data, w, h, quality)` → JPEG baseline (pakai `ColorType::Bgra`, tanpa buffer konversi warna), `looks_like_jpeg`, `jpeg_dimensions` (parse SOF).
  - `crates/deskmate-core/src/capture/windows.rs` (`#[cfg(windows)]`) — `DxgiCapture`: `D3D11CreateDevice` (BGRA) → `IDXGIDevice::GetAdapter` → `EnumOutputs` → `IDXGIOutput1::DuplicateOutput` → `AcquireNextFrame` → `ID3D11Texture2D` → `CopyResource` ke staging (CPU read) → `Map` → `pack_bgra` → `encode_bgra`. API: `new/new_default(output, quality)`, `next_frame`, `reinit`, `size`, `surface_size`, `rotation`, `quality/set_quality`, `packed_bgra`, `set_wait_ms`, `output_count()`.
  - `crates/deskmate-core/examples/capture_bench.rs` — bench acceptance (capture 5 s, encode konten nyata + sintetis, latensi reinit). Punya override `DESKMATE_BENCH_Q`.
  - `Cargo.toml`: `jpeg-encoder 0.7.1` (fitur `simd`), dan di `[target.'cfg(windows)'.dependencies]` `windows 0.101.0` (fitur `Win32_Foundation`, `Win32_Graphics_Direct3D`, `Win32_Graphics_Direct3D11`, `Win32_Graphics_Dxgi`, `Win32_Graphics_Dxgi_Common`).
- **Perilaku:** hanya update pointer (`LastPresentTime == 0 && AccumulatedFrames == 0`) → `Timeout`; `DXGI_ERROR_ACCESS_LOST` / `DXGI_ERROR_DEVICE_REMOVED` → **satu** `reinit()` otomatis lalu retry di `next_frame` yang sama; `DuplicateOutput` ditolak (`E_ACCESSDENIED`, mis. secure desktop) → `AccessLost`. Rotasi display: ukuran keluaran ditukar untuk 90/270 dan piksel dirotasi di `pack_bgra`.
- **Dua jebakan Windows nyata yang ketemu:**
  - **DXGI hanya mengizinkan SATU `IDXGIOutputDuplication` per output.** `reinit()` yang membuat duplikasi baru sebelum melepas yang lama gagal `E_INVALIDARG (0x80070057)`. Sekarang `session: Option<Session>` di-`take()`-kan (dilepas) dulu baru `open()` lagi.
  - `DuplicateOutput` pada desktop yang tidak kompatibel gagal dengan `E_ACCESSDENIED`, bukan error DXGI biasa — dipetakan ke `AccessLost`, bukan `Unavailable`.
  - Semua `unsafe` diberi komentar `// SAFETY:` (AGENTS.md aturan 8), seluruh modul `#[cfg(windows)]`.
- **Angka nyata** (i7-14700F, RTX 5060 Ti, 2560×1440 @179 Hz, Windows 11, build `--release`; layar digerakkan window animasi C# 900×700 timer 8 ms):
  - **Capture:** 148–226 frame per 5 s → **29.6–45.2 fps pada 2560×1440** (jauh di atas 1080p; 0 JPEG rusak; tidak panic). `next_frame()` busy 22.1–22.6 ms/frame (acquire+copy+pack+encode) → plafon ≈ 45 fps pada 1440p. Laju fps mengikuti laju perubahan layar; tanpa animasi hasilnya `Timeout` semua.
  - **Encode 2560×1440 konten desktop nyata, q70:** 15.3–15.8 ms/frame, 188–319 KiB → 4.1–4.3 ms/MP.
  - **Encode 1080p (konten nyata di-downscale):** **8.7–9.1 ms/frame → 26–27% satu core pada 30 fps** (target < 30% ✓). Tanpa fitur `simd`: 9.9 ms (30%) — simd cuma ~8%.
  - **Worst case sintetis 1080p (pola penuh detail):** 13.1–13.6 ms (39–41% satu core) — plafon atas, bukan konten normal.
  - **`ACCESS_LOST` → frame pertama:** `reinit()` 121–124 ms + frame pertama 21–25 ms = **142–153 ms** (budget ≤ 1 s ✓).
- **Rotasi/ubah resolusi:** belum diuji dengan monitor fisik yang diputar (tidak ada di mesin ini); yang ada: `reinit()` diuji ulang di test `reinit_keeps_the_capture_usable`, dan rotasi diuji sebagai fungsi murni `rotations_move_pixels_the_right_way`. **Risiko terbuka:** arah rotasi 90/270 belum diverifikasi di perangkat nyata.
- **Test:** 17 test capture (10 mjpeg/umum + 7 DXGI yang auto-skip kalau desktop tidak tersedia) → total workspace 226 core + 41 + 10 + 4 = **281 lulus**; clippy `-D warnings` + fmt bersih.

- **Tujuan (asli):** capture layar Windows 30 fps + encode MJPEG dulu (codec 3, sudah ada di protokol).
- **File tersentuh:** `crates/deskmate-core/src/capture/{mod.rs,windows.rs}` (windows-only `#[cfg(windows)]`), `crates/deskmate-core/Cargo.toml` (tambah `windows 0.6x` dengan fitur `Win32_Graphics_Dxgi*`, `Win32_Graphics_Imaging`; dan `image`/`jpeg-encoder` untuk MJPEG — lihat catatan).
- **Implementasi:** `DesktopDuplication` (DXGI) → `ID3D11Texture2D` → staging texture CPU → BGRA → `jpeg-encoder` (quality 70). `ScreenCapture::next_frame() -> Result<Frame { data, width, height, ts_us, codec }>`. Handle: monitor mati / desktop switch (`DXGI_ERROR_ACCESS_LOST`) → re-init.
- **Acceptance criteria:**
  - Jalankan 100 frame 1080p → tidak panic; fps terukur ≥ 24 (catat angka nyata).
  - Putar monitor / ubah resolusi → capture tetap hidup setelah re-init.
  - Frame pertama setelah `ACCESS_LOST` ≤ 1 s.
  - CPU encode MJPEG 1080p 30 fps < 30% (catat angka nyata).
- **Catatan keputusan (perlu OK Kak):** Fase 1 pakai **MJPEG** dulu untuk membuktikan pipeline; H.264/HEVC via hardware (Media Foundation/NVENC) jadi task terpisah F1-10b setelah pipeline terbukti. Alasan: MJPEG tidak butuh FFmpeg, deterministik untuk test, dan `codec=3` sudah di kontrak.

## F1-10 — Pipeline video: config, fragmen, feedback ✅ (sudah dikerjakan)

- **Hasil:**
  - `crates/deskmate-core/src/video/frag.rs` — `FrameMeta { frame_seq, ts_us, codec, keyframe, width, height }`, `fragment(meta, data) -> Vec<VideoFrame>` (chunk ≤ `MAX_VIDEO_CHUNK` 1138, `frag_count_for(len) -> Option<u16>`, payload kosong tetap 1 fragmen), `Reassembler` (window 16, timeout 100 ms; `push(&VideoFrame, now) -> Option<AssembledFrame>`, `expire(now) -> Vec<u32>`, `len/is_empty/clear/stats`), `ReassemblyStats { fragments_received, duplicate_fragments, frames_assembled, frames_dropped_timeout, frames_evicted }`, `REASSEMBLY_WINDOW = 16`, `REASSEMBLY_TIMEOUT = 100 ms`.
  - `crates/deskmate-core/src/video/feedback.rs` — `QualityController` (host): `on_feedback(&VideoFeedback, now) -> QualityChange::{Unchanged, Lowered{quality,bitrate_kbps}, Raised{..}}`; `FeedbackTracker` (viewer): `on_fragment(seq, now)`, `on_assembled(seq)`, `report(now, rtt_ms) -> Option<VideoFeedback>` (loss dari gap `frame_seq`, fps per jendela, `last_frame_seq`); `estimate_bitrate_kbps(width, height, fps, quality)`.
  - `crates/deskmate-core/src/video/mod.rs` — `VideoError::FrameTooLarge`, `config_for(w, h, fps, quality) -> VideoConfig` (codec JPEG, `gop_frames = 1`), `FrameMeta::from_capture(&capture::Frame)`, `fragment_frame(&Frame)`, `KeyframeGate` (host: `on_request`, `take`), `KeyframePolicy` (viewer: minta keyframe setelah `KEYFRAME_LOSS_STREAK = 3` frame hilang berturut-turut), `keyframe_reason::{CONNECT, LOSS, MANUAL}`.
- **Aturan kontrol (persis §5.3):** `loss_pct > 5` **atau** `rtt_ms > 200` → turunkan **seketika** (quality −10, bitrate −20 %); naik hanya setelah **5 detik berturut-turut** rendah (quality +5, bitrate +10 %), dan jamnya mulai ulang tiap kenaikan. Lantai/plafon: quality 25..85, bitrate initial/10 .. 2× initial. Satu sampel buruk me-reset hitungan 5 detik.
- **Angka nyata / bukti:**
  - **Fragmentasi 150 KiB → 135 fragmen**, semua `chunk` ≤ 1138 B dan `encode_body()` ≤ 1160 B (1200 − 24 envelope − 16 tag); reassembly menghasilkan byte identik (`a_150k_frame_fragments_to_at_most_1138_bytes_and_reassembles_byte_identical`), urutan acak tetap tersusun, duplikat diabaikan.
  - **Drop 10 %** fragmen → frame tidak pernah dirakit; pada +99 ms masih menunggu, pada +100 ms dibuang (`frames_dropped_timeout = 1`, antrean kosong).
  - **Antrean tidak menumpuk:** 200 frame tak lengkap → `len() == 16` sepanjang jalan, `frames_evicted == 184`, 16 slot tersisa adalah frame terbaru (seq 184..200).
  - **Feedback "loss 20 %"** → `QualityChange::Lowered { quality: 60, bitrate_kbps: 28800 }` pada pesan pertama (tanpa timer; jauh di bawah ≤ 2 s).
  - **Latensi loopback (UDP nyata, 127.0.0.1):** 150 KiB / 135 fragmen → **0.96–0.98 ms** dari kirim pertama sampai frame terrakit (test `loopback_udp_latency_of_a_150k_frame_is_under_50ms`, dijalankan 3×). *Catatan: belum termasuk enkripsi Noise; angka ini batas bawah.*
  - Tracker: 30 frame → loss 0 %, fps 30; gap (4 & 7 hilang, 10 tak lengkap) → loss 30 %, fps 7; fps di-clamp ke 255.
  - Estimasi bitrate: 1080p30 q70 ≈ 30 Mbps (rentang uji 20–50 Mbps); q40 < q70 < q90.
- **Test:** 32 test video baru → total workspace **255 core + 41 + 10 + 4 = 310 lulus**; clippy `-D warnings` + fmt bersih.

- **Tujuan (asli):** `VIDEO_CONFIG`, `VIDEO_FRAME` (fragmen ≤ 1138 byte), `VIDEO_FEEDBACK`, `KEYFRAME_REQUEST` jalan.
- **File tersentuh:** `crates/deskmate-core/src/video/{mod.rs,frag.rs,feedback.rs}`.
- **Implementasi:** fragmentasi frame → `frag_count`, reassembly 16 frame / 100 ms (buang yang tak lengkap); `VIDEO_FEEDBACK` → host atur bitrate/quality jpeg (loss > 5% atau rtt > 200 ms → turunkan; 5 s rendah → naikkan); `KEYFRAME_REQUEST` → host kirim frame penuh baru (MJPEG semua frame keyframe → cukup kirim frame baru).
- **Acceptance criteria:**
  - Frame 1080p (≈150 KB JPEG) dipecah jadi ≤ 1138 byte/chunk, diterima utuh di sisi lain, direassembly → byte sama.
  - Drop 10% chunk acak → frame yang tak lengkap dibuang dalam 100 ms, tidak menumpuk (test ukuran antrean ≤ 16 frame).
  - Feedback "loss 20%" → kualitas JPEG turun dalam ≤ 2 s (test fungsi murni).
  - Latensi host→viewer di loopback < 50 ms (catat angka nyata).

## F1-11 — Input: HID map + SendInput ✅ (sudah dikerjakan)

- **Hasil:**
  - `crates/deskmate-core/src/input/hid_map.rs` — `KeyMap { hid, scancode, extended, vk }`, tabel `KEYMAP` **107 entri** (A–Z, 0–9, Enter/Esc/Backspace/Tab/Space, tanda baca, CapsLock, F1–F12, PrintScreen/ScrollLock/Pause, Insert/Home/PgUp/Delete/End/PgDn, 4 panah, NumLock + seluruh keypad, 8 modifier 0xE0–0xE7), terurut → `lookup()` binary search; `scancode()`, `is_modifier()`, `usage::{A, Z, ENTER, UP, LEFT_CTRL, ...}`.
  - `crates/deskmate-core/src/input/mod.rs` — `InjectedEvent::{MouseMoveAbs, MouseMoveRel, MouseButton, MouseWheel, Key, Text}`, `InputTranslator` (state: `held_mods`, `held_buttons`, `held_keys`, `snapshot_mods`), `InputPipeline<S: InputSink>` (`on_mouse/on_key/on_text/on_bye`), `InputSink`, `RecordingSink` (test hook); konstanta `button_bit`, `modifier_bit`, `key_state`, `key_flag`, `text_flag`, `MODIFIER_KEYS`, `MAX_INPUT_TEXT_BYTES = 4096`.
  - `crates/deskmate-core/src/input/windows.rs` — `WindowsInput` (impl `InputSink` → `SendInput`), builder murni `key_input(scan, extended, down)`, `mouse_inputs(&event)`, `text_inputs(&str)`; `screen_size()`. Scancode (`KEYEVENTF_SCANCODE`) + `KEYEVENTF_EXTENDEDKEY` untuk E0, `KEYEVENTF_UNICODE` per code unit UTF-16 (surrogate pair untuk non-BMP), mouse `ABSOLUTE|MOVE` / `LEFTDOWN..` / `WHEEL`/`HWHEEL` / `XDOWN`+`XBUTTON1|2`.
- **Semantik yang diputuskan (didokumentasikan di kode):**
  - `INPUT_KEY.modifiers` = **state yang diinginkan**; translator mengirim *selisihnya* saja. Urutan: press → modifier dulu baru key (Ctrl sebelum C); release → key dulu baru modifier (C lepas sebelum Ctrl), seperti keyboard fisik.
  - Key yang *adalah* modifier (`0xE0..0xE7`) meng-update state langsung dan tidak digemakan dua kali oleh mask.
  - `flags bit0` (snapshot): modifier ditekan untuk key itu saja lalu dilepas bersama key (`Shift+F5`).
  - `INPUT_MOUSE kind=2`: `buttons` adalah keadaan setelah event → hanya transisi yang dikirim (mask sama dua kali = nol event).
  - `INPUT_TEXT`: di atas 4096 byte ditolak (`InputError::TextTooLong`), `flags bit1` menambah Enter down+up.
  - `BYE` → `release_all()`: semua key tertahan, snapshot modifier, modifier, lalu tombol mouse di-release; panggilan kedua mengeluarkan nol event.
- **Bukti:**
  - Tabel referensi independen 107 entri dibandingkan baris-per-baris dengan tabel shipped + cek terurut/uniq + spot-check nilai Windows (Enter 0x1C/0x0D, Up 0x48 extended/0x26, LeftAlt 0x38/0xA4, RAlt 0x38 extended/0xA5, KP Enter 0x1C extended, F12 0x58/0x7B).
  - **Loopback teks:** `INPUT_TEXT{"Hello, Deskmate!", TYPE|ENTER}` → `RecordingSink` menerima `[Text("Hello, Deskmate!"), Key{0x1C,down}, Key{0x1C,up}]`; versi per-key: scancode `h e l l o _ d e s k m a t e` = `23 12 26 26 18 39 20 12 1F 25 32 1E 14 12`.
  - **Ctrl+C** → `[Ctrl↓, C↓]` lalu `[C↑, Ctrl↑]`; **Alt+Tab** → `[Alt↓, Tab↓]`, lepas Tab (Alt tetap), lepas Alt → `[Alt↑]`; ganti Shift→Alt melepas Shift dulu.
  - **BYE** dengan Ctrl+Shift+C+tombol kiri+kanan tertahan → enam event release, state jadi kosong; BYE kedua = nol event.
  - Builder Windows (headless): flag `KEYEVENTF_*`/`MOUSEEVENTF_*`, `mouseData` wheel 120/−240 dan XBUTTON1/2, surrogate pair U+1F600 → D83D/DE00 (4 `INPUT`).
- **Test:** 36 test input (25 hid_map + 11 windows builder) → total workspace **290 core + 41 + 10 + 4 = 345 lulus**; clippy `-D warnings` + fmt bersih.
- **Belum diverifikasi:** injeksi `SendInput` sungguhan ke desktop (tidak dilakukan di test supaya tidak mengetik ke jendela Kak) → verifikasi nyata di F1-14 sesuai catatan task.

- **Tujuan (asli):** input viewer sampai ke Windows host.
- **File tersentuh:** `crates/deskmate-core/src/input/{mod.rs,hid_map.rs,windows.rs}`.
- **Implementasi:** `hid_map.rs` — Tabel HID usage page `0x07` → Windows scan code/VK untuk minimal: A–Z, 0–9, Enter, Esc, Tab, Backspace, Space, Shift/Ctrl/Alt, panah, F1–F12, Delete, Home/End/PgUp/PgDn. `windows.rs` — `SendInput`: `INPUT_MOUSE` (move_abs 0..65535 → layar, button, wheel), `INPUT_KEY` (scancode + modifier), `INPUT_TEXT` (unicode). `Video_frame` input state → tidak ada state liar (semua key di-release saat `BYE`).
- **Acceptance criteria:**
  - Test unit: 40+ pemetaan HID → scancode/VK dicek dengan tabel referensi.
  - Loopback: viewer kirim teks "Hello, Deskmate!" + Enter → host menerima event yang sama (direkam lewat test hook, bukan dengan mata).
  - `Ctrl+C` / `Alt+Tab` terkirim sebagai kombinasi (modifier + key).
  - Saat `BYE`, semua modifier yang tertahan di-release (test).
- **Catatan:** membutuhkan sesi desktop interaktif; test headless cukup untuk map dan event construction; verifikasi nyata di F1-14.

## F1-12a — Host Windows: mesin sesi (headless) ✅ (sudah dikerjakan)

- **Hasil (crate baru `deskmate-host`, lib + bin `deskmate-host`):**
  - `src/session.rs` — `run_session(stream, deps, stop)` / `run_session_with(stream, rx, reader, deps, stop)`: Noise XX responder → SPAKE2 host → key confirmation (§4.1) → [consent] → `AUTH_OK` → `VIDEO_CONFIG` + `VIDEO_FRAME` ⇄ `INPUT_*`, `VIDEO_FEEDBACK` (→ `QualityController` → `capture.set_quality`), `KEYFRAME_REQUEST` (`KeyframeGate`), `PING/PONG` → `BYE`. Konstanta §10 dipakai apa adanya (`HANDSHAKE_STEP_TIMEOUT` 10 s, `CONSENT_TIMEOUT` 30 s, `IDLE_TIMEOUT` 30 s, `PING_INTERVAL` 5 s). `SessionOutcome::{Accepted, AuthFailed, Busy, Rejected, VersionMismatch, Closed}` + `EndedBy::{ViewerBye, HostStopped, IdleTimeout, Closed}`. `FrameSource` + `ConsentPrompt` (`AlwaysAccept`/`AlwaysDeny`) + `SessionDeps`.
  - `src/host.rs` — `Host` + `HostConfig`: `serve()` = register → heartbeat thread → loop `park_once()` (TCP ke relay, `REGISTER` bertanda tangan, tunggu `REGISTER_OK` + `RELAY_ATTACH`) → `spawn_session` → **langsung parkir lagi** supaya viewer kedua sampai ke host dan dapat `busy` (bukan `PEER_OFFLINE`). `stop_handle()`/`quit_handle()`, `is_busy()`, `has_password()`. Satu sesi aktif (H-6) via `AtomicBool` + `was_busy`.
  - `src/rendezvous.rs` — `RendezvousClient::register` (UDP, `REGISTER` bertanda tangan, retry, `ERROR` → `Rejected`), `Heartbeat::spawn/stop` (re-register tiap `heartbeat_s`, berhenti < 2 s).
  - `src/logbook.rs` — `SessionLog` + `SessionEntry` (baris `ts=… viewer=… client=… result=… detail=…`, newline di-sanitize, detail di-clip 200 B; API tidak pernah menerima password) (H-5).
  - `src/capture.rs` — `DxgiSource` (bungkus `DxgiCapture` F1-9 ke `FrameSource`, `#[cfg(windows)]`), `FailedSource`.
  - `src/main.rs` — CLI: `--id`, `--set-password <pw>`, `--clear-password`, `--rendezvous`, `--relay`, `--fps`, `--quality`, `--consent`, `--local-port`, `--log-file`, `--version`, `-h`. Dipakai: `--id` → `104678989` di mesin ini.
- **Keputusan yang diambil (dan alasannya):**
  - **Penolakan sebelum SPAKE2** (`busy`, `rate_limited`, tanpa password) dikirim sebagai **frame `AUTH_FAILED` polos** (msg_type 0x0105, flags 0) lalu tutup — bukan payload m2, karena m2 hanya boleh `postcard(AuthChallenge)` (postcard positional: `AuthFailed` 4 byte tidak bisa dibedakan dari `AuthChallenge`). Tidak ada rahasia di frame itu (code, attempts_left, lockout_s). Ditulis di `docs/protocol.md` §4.2a.
  - **Rate limiter di-key oleh HOST id**, bukan viewer id: lockout melindungi host dari penebakan password walau penyerang ganti-ganti identitas viewer (5 percobaan gagal → `Locked{60}`).
  - **Tanpa password set → host menolak** (`AUTH_FAILED{auth_failed, attempts_left 0}`); `consent_only` belum punya definisi kunci sesi di protokol (v1) → ditunda, UI menyuruh set password.
  - `AUTH_OK`, `CONSENT_*` dan `AUTH_FAILED` setelah `AUTH_RESPONSE` dikirim terenkripsi transport (flags bit0=1); `docs/protocol.md` §4 diberi catatan.
  - Modul host (session/host/rendezvous/logbook) **tidak** bergantung pada Win32: UI/tray datang di F1-12b, injeksi input lewat trait `InputSink` yang sudah ada.
- **Tiga bug nyata yang ketemu saat test (penting untuk viewer F1-13):**
  - **Noise XX: responder baru tahu static key inisiator di m3.** `remote_static()` masih `None` setelah m1; pengecekan `x25519_public_from_ed25519(HELLO.viewer_pubkey)` harus dilakukan setelah `read(AUTH_RESPONSE)` (bukan setelah HELLO) — kalau tidak, semua viewer ditolak `AUTH_FAILED`.
  - **Mutex RateLimiter dipegang sepanjang sesi** → thread sesi kedua (busy) blocking selamanya dan tidak pernah mengirim `AUTH_FAILED{busy}`. Sekarang limiter di-`Arc<Mutex<…>>` dan dikunci per pemakaian.
  - **Windows: `shutdown()` tidak membangunkan thread lain yang terblokir di `recv` pada handle klon** → `join()` reader menggantung (5 s di test!). Reader sekarang parser inkremental: `read` dengan timeout 100 ms + `Incoming::Idle`, dan kanal (receiver drop) jadi sinyal berhenti. Plus grace 25 ms sebelum menutup socket setelah frame penolakan (RST Windows bisa membuang write terakhir kalau ada byte inbound yang belum dibaca).
- **Bukti (12 test integrasi `tests/session.rs` + 9 unit, viewer uji dari primitif core):**
  - **Sesi penuh loopback:** `AUTH_OK` (host tag terverifikasi, host_id/pubkey/display cocok) → `VIDEO_CONFIG` (codec JPEG, 64×48, fps 10) → frame dirakit utuh 3000 byte → `PING` dijawab `PONG` (nonce & ts kembali) → `INPUT_TEXT "Hello, Deskmate!"` tercatat di sink → `BYE` → outcome `Accepted{auth_mode PASSWORD_ONLY, ended ViewerBye(0)}`.
  - **Password salah:** `AUTH_FAILED{auth_failed, attempts_left 4, lockout_s 0}`. **5× salah + yang ke-6:** percobaan 1–4 `auth_failed`, ke-5 `rate_limited` (lockout 60 s), koneksi ke-6 ditolak di `check()` sebelum SPAKE2.
  - **Busy:** `AUTH_FAILED{busy, attempts_left 0}`.
  - **Stop lokal:** viewer menerima `BYE{rejected}` dalam **4.7 / 8.5 / 12.1 ms** (3 kali jalan; budget 1 s).
  - **Idle:** sesi tanpa pesan → `BYE{timeout}` setelah idle budget.
  - **Consent:** `AlwaysDeny` → `CONSENT_REQUEST` + `CONSENT_RESPONSE{denied}` + `AUTH_FAILED{rejected}` → outcome `Rejected`; `AlwaysAccept` → sesi `PASSWORD_CONSENT` jalan.
  - **Versi beda:** `HELLO{proto 2..3}` → frame `ERROR{version_mismatch}` sebelum auth apa pun → outcome `VersionMismatch`.
  - **Relay nyata (relay + rendezvous in-process dari lib `deskmate-server`):** host parkir → viewer 1 lewat `connect(force_relay)` → `AUTH_OK` + `host.is_busy()` → `host.parked` lagi → viewer 2 → `AUTH_FAILED{busy}` → viewer 1 `BYE` → `is_busy()` kembali false → logbook berisi `result=accepted` + `result=busy`, viewer id viewer 1, dan **tidak** memuat password.
  - **Logbook:** round-trip baris, append lintas handle (restart), newline tidak bisa memecah format, detail di-clip 200 B.
- **Verifikasi:** `cargo test --workspace` → **290 core + 9 host lib + 12 host session + 41 server lib + 10 server bin + 4 e2e = 366 lulus**; clippy `-D warnings` + fmt bersih.
- **Belum (sengaja, F1-12b):** window Win32 native (ID besar, status, tombol Set Password / Stop / Quit), tray icon + menu, dialog consent 30 s (sekarang `AlwaysAccept`/`AlwaysDeny`), `Start with Windows` (registry HKCU Run). Autostart + tray belum diuji; `--id`/`--set-password` sudah jalan lewat CLI.
- **Catatan untuk F1-13 (viewer):** setelah `AUTH_RESPONSE`, viewer langsung `hs.finish()` → `Transport`; `AUTH_OK`, `CONSENT_*`, `AUTH_FAILED` dan semua pesan sesi di-`decrypt` dengan transport. `key_confirm_host` mencakup `HELLO‖AUTH_CHALLENGE‖AUTH_RESPONSE` (payload envelope ketiganya). Frame `AUTH_FAILED` **polos** (flags 0) bisa datang sebelum `AUTH_CHALLENGE` untuk busy/rate-limit/tanpa-password.

- **Tujuan (asli):** host yang bisa dipakai: ID tampil, password di-set, unattended, satu sesi, stop darurat, tray + autostart.

## F1-12b — Host Windows: UI Win32 + tray + autostart ✅ (sudah dikerjakan)

- **Hasil:**
  - `src/ui.rs` (`#[cfg(windows)]`, stub di non-Windows) — `run_window_ui(Arc<Host>)` membuat window Win32 native di thread sendiri (`CreateWindowExW`, kelas `DeskmateHostWindow`) + message loop. Isi window: label `ID: <9 digit>` (dari `Host::id()`), baris status (`○ Siap` / `● Sesi aktif` + `password tersimpan` / `password BELUM di-set`, di-refresh `WM_TIMER` 500 ms), field `EDIT` password (ES_PASSWORD), tombol **Simpan Password** (→ `host.store().set()` DPAPI, field dikosongkan), **Stop Sesi** (→ `stop_handle() = true`), checkbox **Mulai dengan Windows** (state awal dari registry, klik = `autostart::set_enabled`), **Keluar** (→ `quit_handle()` + DestroyWindow). `run_window_ui` menunggu sinyal "window siap" (≤5 s) jadi gagal-buat-window = error di startup, bukan log sepi.
  - Tray: `Shell_NotifyIconW` (`NIF_MESSAGE|NIF_ICON|NIF_TIP`, `WM_APP+1`, tooltip `Wekanz Deskmate — ID …`), double-click → window ke depan, `NIM_DELETE` di `WM_DESTROY`. Timer juga menutup window sendiri kalau `quit_handle()` di-set dari luar (serve() berhenti).
  - `WindowConsent` (impl `ConsentPrompt`): window modal kecil (`DeskmateConsentWindow`) dengan tombol Terima/Tolak + `SetTimer` sebesar budget (30 s, H-4) → habis waktu = **tolak**; tombol = keputusan; loop `GetMessage` sendiri di thread sesi.
  - `src/autostart.rs` — `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, nilai `REG_SZ` `WekanzDeskmate` = path exe **dikutip** (`command_line`); `set_value(name, Option<&str>)`/`get_value(name)` (tulis/hapus/baca, hapus yang tidak ada bukan error), `set_enabled(bool)`, `is_enabled()`. Non-Windows → `Err`/`false`.
  - `src/main.rs` — tanpa argumen = **window**; `--headless` = engine tanpa window (console log); opsi (`--rendezvous --relay --fps --quality --consent --local-port --log-file`) tetap membuka window. Consent window dipakai otomatis di mode window; headless = `AlwaysAccept`.
  - **Perilaku yang diubah:** `Host::serve()` — registrasi pertama yang gagal **bukan fatal** (window tetap terbuka, heartbeat thread retry tiap 30 s; sebelumnya proses langsung keluar saat server tak terjangkau).
- **Bukti (jalan nyata di Windows 11, bukan hanya kompilasi):**
  - `cargo test -p deskmate-host --lib` → **12 lulus**, termasuk 3 test registry nyata: tulis `WekanzDeskmateHostSelfTest` → baca balik → timpa → hapus → hapus lagi (ok) → `None`; nilai hilang → `None`; `command_line` mengutip path.
  - `tests/ui_smoke.rs` (2 lulus): (1) `run_window_ui` → tidur 700 ms → set `quit` → thread UI selesai < 3 s; (2) `WindowConsent.ask(id, 300 ms)` tanpa klik → timer menolak sendiri → `false`, durasi 250 ms..5 s.
  - Verifikasi manual (biner nyata): window tampil, judul `Wekanz Deskmate — ID 104678989`, kontrol lengkap (dibaca lewat UI Automation + screenshot): Edit `○ Siap · password BELUM di-set`, tombol Simpan Password, Stop Sesi, checkbox Mulai dengan Windows, Keluar; klik **Keluar** → proses berhenti, log `host 104678989 stopped`.
  - Bug yang ketemu saat verifikasi manual: opsi CLI pertama (`--rendezvous …`) memanggil `run_host(..., false)` → window tidak pernah dibuat; diperbaiki jadi `true`. `taskkill //PID` di Git Bash tidak jalan → pakai `powershell Stop-Process`; biner yang sedang jalan mengunci exe (cargo gagal relink, build lama yang terpakai) → stop dulu baru build.
- **Belum / catatan:**
  - Autostart hanya diuji di level nilai registry (bukan reboot nyata) — nilai = `"<exe>"` dikutip; saat dijalankan dari Run key, exe menerima `argv[0]` saja → mode window (tanpa argumen). Jalur argo non-default (mis. dari shortcut dengan argumen) belum diuji.
  - Dialog consent baru diuji timeout-nya (tolak). Jalur klik Terima/Tolak lewat UI Automation belum diuji; logika keputusan disuntik ke `ConsentPrompt` dan sudah diuji di F1-12a (`AlwaysDeny`/`AlwaysAccept`).
  - Ikon tray memakai ikon stok Windows (`IDI_APPLICATION`); ikon aplikasi sendiri belum dibuat.
  - `consent_only` (tanpa password) masih ditolak host (belum ada definisi kunci sesi di protokol v1).

## F1-13 — Viewer Windows (tanpa Flutter) ✅ (sudah dikerjakan)

- **Hasil (crate baru `crates/deskmate-viewer`, lib `deskmate_viewer` + bin `deskmate-viewer`):**
  - `src/lib.rs` — `ViewerSession::open(stream, &identity, host_id, password, expected_host_pubkey, client_version)`: Noise XX initiator → `HELLO` → `AUTH_CHALLENGE` (terima juga `AUTH_FAILED` polos: busy/rate_limited/tanpa password; `ERROR{version_mismatch}`) → SPAKE2 viewer → `AUTH_RESPONSE` → transport → tunggu `AUTH_OK` (sampai 40 s untuk consent) sambil mencatat `CONSENT_REQUEST/CONSENT_RESPONSE`. Verifikasi: `key_confirm_host` terhadap transcript`HELLO‖CHALLENGE‖AUTH_RESPONSE`, `host_id`, `fingerprint(SHA-256(pubkey)[..16]) == challenge.host_fingerprint`, dan `host_pubkey == LOOKUP_OK` (kalau diberi). `next_frame(wait)` (loop di dalam sampai frame utuh / deadline), `tick(now)` (PING tiap 1 s, `VIDEO_FEEDBACK` tiap 1 s lewat `FeedbackTracker`), `close(code, reason)` (BYE + `shutdown(Write)`). Statistik `SessionStats{frames, bytes, fragments, dropped}`, `rtt_last_ms()`, `rtt_p95_ms()` (jendela 256 sampel). `ViewerError{Refused{code,attempts_left,lockout_s}, Rejected, VersionMismatch, Closed{code,reason}, Timeout, Io, Protocol, WrongHost}` + `describe()` + `exit_code()` (2 = ditolak, 3 = jaringan/timeout, 1 = lain).
  - `src/main.rs` — CLI: `--connect <id>` (9 digit), `--password <pw>` (atau env `DESKMATE_PASSWORD`), `--rendezvous/--relay`, `--out <path>` (default `frame.jpg`), `--save-every <n>` (default 15, 1 = semua), `--frames <n>`, `--duration <s>`, `--punch` (default: relay dulu — host hanya parkir di relay), `--identity <path>`. Mencetak tiap detik: `t=… fps=… latensi p95=… ms last=… ms bitrate=… kbit/s frame=… bytes=…`, ringkasan di akhir, frame ditulis atomik (tmp + rename) hanya bila isinya berubah. Ctrl-C → `ctrlc` set flag → keluar loop → `session.close(0, "viewer ctrl-c")` → host menerima BYE.
  - **Perbaikan host yang muncul saat uji:** (1) pacing host `next_frame_at = now + interval` di-set sebelum kerja → periode = interval + capture/encode → target 30 fps cuma dapat **21.4 fps**; diubah jadi `next_frame_at += interval` (slot terlewat dilewati) → **30.0 fps**; (2) default `fps` host 10 → **30** (`HostConfig::new` dan CLI).
- **Bukti (jalan nyata di mesin ini: `deskmate-server --bind 127.0.0.1:21116 --relay-bind 127.0.0.1:21117` + host `--headless --fps 30` + viewer, release build):**
  - Sesi: `jalur: relay`, `sesi: terbuka — host 2560×1440 px`, `VIDEO_CONFIG 2560×1440 codec=3 fps_target=30`, frame pertama tiba **71 ms** setelah sesi terbuka.
  - **15 detik, layar bergerak** (animator WinForms PowerShell 16 ms di layar): **451 frame**, 149.164.924 byte (rata **323 KiB/frame**), **fps 29.7–30.4 tiap detik, rata 30.0**, **latensi PING/PONG p95 = 20.0 ms**, 131.296 fragmen diterima, **0 dibuang**, bitrate ≈ 78 Mbit/s (2560×1440, q70 — bukan 1080p; MJPEG memang boros).
  - **frame.jpg**: JPEG valid (FF D8 FF, 2560×1440, 348.648 byte), dibuka di Windows Photos → isinya layar host saat itu (Chrome + YouTube) ✓ (dicek visual; file tidak di-commit).
  - **Password salah:** `deskmate-viewer: auth_failed — password salah, sisa 4 percobaan`, **exit 2**, kembali < 1 s (tidak hang). Logbook host: `result=auth_failed detail=code 1 attempts_left 4`. Empat sesi berikutnya `result=accepted detail=password_only / bye 0`.
  - **7 test integrasi `tests/session.rs`** (viewer ↔ `deskmate_host::run_session` sungguhan di loopback): sesi penuh + frame utuh + BYE → host `Accepted{ViewerBye(0)}`; password salah → `Refused{auth_failed, 4}` < 3 s; busy → `Refused{busy}`; consent ditolak → `Rejected`; consent diterima → `PASSWORD_CONSENT`; Stop host → `Closed{code=rejected, reason "stopped by host"}` < 1 s; PING/PONG → RTT terukur. Plus 4 unit test (deskripsi penolakan, exit code, mapping AuthFailed→Rejected, padding ID).
  - **Catatan fps:** layar statis → DXGI hanya mengirim frame saat ada perubahan (`Timeout`), jadi fps terukur = laju perubahan layar: 12 detik layar diam = host cuma mengirim 150 frame (12.5 fps). Angka ≥24 di atas diambil dengan animator di layar. `next_frame(wait)` viewer sekarang membaca terus di dalam satu budget sampai frame utuh, bukan satu pesan per panggilan.
  - **Belum / jebakan:** Ctrl-C belum diuji dengan keystroke nyata (jalur yang sama dengan `--duration` sudah terbukti: logbook `bye 0`, host tidak `busy`); `--window` (tampilan Win32) belum dibuat; argumen path gaya Git Bash (`/tmp/frame.jpg`) dibaca exe Windows sebagai `<drive>:	mp\frame.jpg` (pakai `E:/tmp/...`); password uji `uji-deskmate-2026` sudah dihapus lagi (`--clear-password`) dan proses host/server dimatikan.
- **Cara pakai (semua lokal):**
  ```
  export DESKMATE_SERVER_PUBKEY=$(printf 'ab%.0s' {1..32})   # pin sementara untuk uji lokal
  deskmate-server --bind 127.0.0.1:21116 --relay-bind 127.0.0.1:21117
  deskmate-host --set-password '<pw>'
  deskmate-host --headless --rendezvous 127.0.0.1:21116 --relay 127.0.0.1:21117
  deskmate-viewer --connect 104678989 --password '<pw>' --rendezvous 127.0.0.1:21116 --relay 127.0.0.1:21117
  ```

## F1-14 — Uji end-to-end + Definition of Success ✅ (sebagian, lihat catatan)

- **Hasil:** `docs/test-plan-fase-1.md` terisi dengan 9 item, angka nyata, dan bukti mentah di `docs/test-evidence/` (7 file: log server, log host headless, log host windowed, logbook, output fps viewer, state form input, hasil grep). Ringkas:
  - (1) sesi unattended password-only terbentuk lewat relay (satu PC loopback; belum dua mesin LAN) ✅
  - (2a) **fps rata 30.0** @2560×1440 (360 frame/12 s, 63.861 fragmen 0 dibuang, p95 0.0 ms) — target ≥24 @1080p terlampaui di resolusi lebih berat ✅
  - (2b) **input nyata terbukti**: `--type "Halo Deskmate 2026" --enter` → textbox host `Halo Deskmate 2026<CRLF>`; `--click 190 273` → tombol `CLICKED 1`, cursor 190,273 (SendInput nyata pertama kali terverifikasi) ✅
  - (3) **lock screen Win+L: BELUM diuji** — butuh izin Kak (layar terkunci + butuh mengetik password Windows lewat viewer); diperkirakan gagal dengan arsitektur sekarang (DXGI/SendInput tidak menembus secure desktop Winlogon) → **F1-14b** ⏳
  - (4) `--punch` → sempat mencoba probe, fallback relay 1.523 ms; default relay-first ✅
  - (5) 4× `auth_failed` (sisa 4/3/2/1) → `rate_limited` 60 s → ke-6 tetap `rate_limited` → setelah habis (30→18→6 s) password benar diterima lagi ✅
  - (6) log server 174 baris: 0 hit untuk password, teks yang diketik, `INPUT_TEXT`, `ffd8`, `VIDEO_FRAME`, `SALAH` ✅
  - (7) tombol `Stop Sesi` (BM_CLICK): viewer keluar **73 / 43 / 69 ms**, `host menutup sesi (code 6): stopped by host`, host log `HostStopped` ✅
  - (8) restart host: `--id` tetap `104678989`, password sama tetap diterima ✅
  - (9) LAN (loopback) p95 0–40 ms; **WAN belum** (VPS belum ada, F1-15) ⚠️
- **Yang ditambah ke kode untuk bisa menguji:** viewer CLI `--type <teks>`, `--enter`, `--click <x> <y>` (pakai `ViewerSession::send_text` / `send_click`; koordinat px layar host dinormalkan ke 0..65535); `crates/deskmate-core/examples/input_probe.rs` (probe SendInput + foreground window); debug log host untuk `input text` / `input mouse`. Bug kecil diperbaiki: parser `--click` mengambil argumen y dari indeks yang salah.
- **Temuan & jebakan:**
  - Jendela PowerShell WinForms yang dijalankan dari shell latar **tidak otomatis foreground** (foreground lock Windows): `form.ContainsFocus` true tapi foreground masih Chrome → ketikan SendInput masuk ke Chrome. Objek UIA juga melaporkan tombol Win32 kita sebagai `ControlType.Pane`, jadi klik terprogram memakai `BM_CLICK` (bukan UIA Invoke).
  - `taskkill /F /IM` di Git Bash perlu `taskkill /F /IM nama.exe` (bukan `//`), dan exe yang masih jalan membuat link gagal (`Access is denied`) → matikan dulu sebelum `cargo build --release`.
  - Jam dinding antar tool-call bisa >30 s (latensi LLM), jadi uji berbatas waktu (`--duration`) harus dijalankan dalam satu rangkaian perintah.
  - `*.log` ada di `.gitignore` → bukti log dinamai `.txt` di `docs/test-evidence/`.
  - Bitrate 2560×1440 q70 = 47–78 Mbit/s (MJPEG) — menegaskan kebutuhan H.264 hardware (F1-10b) untuk WAN.
  - Password uji sudah dihapus setelah pengujian (`--clear-password`); proses host/server dimatikan; file uji di `E:\tmp` (bukan bagian repo).

## F1-14b — Helper lock screen (Win+L) ✅ (capture terverifikasi; input password Windows menyusul)

- **Tujuan:** host bisa menampilkan layar terkunci (secure desktop Winlogon) ke viewer dan menerima ketikan password Windows dari viewer → item 3 test-plan lulus.
- **Alasan (perkiraan, perlu dibuktikan):** proses desktop biasa (integritas medium) tidak bisa DXGI-capture desktop Winlogon; `SendInput` juga tidak bisa menembusnya. Uji Win+L dulu untuk memastikan (catat error nyata), baru bangun helper.
- **File tersentuh (rencana):** crate/modul baru `deskmate-helper` (Windows service / proses SYSTEM via scheduled task atau service), komunikasi lokal (named pipe/ALPC) dengan host; `deskmate-host/src/session.rs` (pilih source/sink berdasarkan sesi aktif); `docs/adr/0003-lock-screen-helper.md`.
- **Implementasi (rencana):** service `LocalSystem` yang `CreateProcessAsUser` / `SetThreadDesktop` ke `Winlogon` desktop → capture (DXGI pada desktop Winlogon) + `SendInput` / `WTSDisconnectSession`; protokol internal (bukan TCP publik): host ↔ helper lewat pipe dengan ACL, hanya proses host yang boleh connect.
- **Acceptance criteria:** setelah Win+L, viewer melihat layar lock (frame terkunci), `--type` password Windows → desktop masuk; log server tetap bersih; host tanpa helper tetap jalan normal untuk sesi unlocked.

### Implementasi (selesai 2026-12-16)

- **Bentuk akhir (lihat `docs/adr/0003-lock-screen-helper.md`):** tanpa crate/service terpisah — helper = `deskmate-host.exe --helper-serve <port> <token-hex>` yang di-spawn host ter-elevasi sebagai SYSTEM via `CreateProcessWithTokenW` (`LOGON_WITH_PROFILE`, `CREATE_NO_WINDOW`), dengan token duplikat dari `winlogon.exe` sesi konsol aktif (akses minimal `TOKEN_DUPLICATE|TOKEN_QUERY`, duplikat diverifikasi milik `NT AUTHORITY\SYSTEM`, image helper diverifikasi `QueryFullProcessImageNameW`).
- **File:** `crates/deskmate-core/src/helper_link.rs` (transport loopback + token, `spawn_helper`, `serve`, `LockFrameSource`), `lock_capture.rs` (`LockCapture`: `OpenInputDesktop` + `SetThreadDesktop` + DXGI), `lock_input.rs` (`send_events_on_desktop`), `lib.rs` + `Cargo.toml` (feature Windows `Win32_System_StationsAndDesktops`, `Win32_System_Diagnostics_ToolHelp`, `Win32_System_RemoteDesktop`, `Win32_Security`); `crates/deskmate-host/src/capture.rs` (`HelperBridge`, `HybridCapture`, `HybridInput`), `main.rs` (dispatch `--helper-serve`).
- **Keputusan penting (dari kegagalan nyata selama uji):** `lsass` protected → `Access is denied`; `CreateProcessAsUserW` butuh `SeAssignPrimaryTokenPrivilege` yang tidak dipegang admin → pindah ke `CreateProcessWithTokenW`; `SetTokenInformation(TokenSessionId)` butuh `SeTcbPrivilege` → tidak dipakai (winlogon sudah di sesi yang benar); `DETACHED_PROCESS` ditolak `CreateProcessWithTokenW` → `STARTF_USESHOWWINDOW` + `SW_HIDE`; `LockCapture` harus **persisten** per koneksi (duplikasi DXGI baru hanya melaporkan perubahan → layar lock statis selalu `Timeout`); helper keluar setelah koneksi host putus (tidak ada proses SYSTEM yatim).
- **Bukti uji Win+L (2026-12-16, lokal loopback 127.0.0.1):** host ID `104678989`, host elevated, viewer `--frames 900 --duration 60`, `LockWorkStation` dipanggil saat sesi jalan (Kak mengonfirmasi layar terkunci tiap kali). Helper SYSTEM ter-spawn, `LockCapture` persisten mengalirkan **89 frame** lock screen (244–267 KB/frame), viewer menerima hingga **16.9 fps** saat terkunci; frame yang tersimpan (saved `viewer-locked16.jpg`, thumbnail diperiksa) memperlihatkan **lock screen Windows 11** (jam 01:35, Wednesday 16 December, widget cuaca/berita). Prompt UAC juga tertangkap (berada di secure desktop).
- **Belum diuji:** ketikan password Windows dari viewer (`--type`) ke layar terkunci sampai desktop terbuka — sengaja tidak dilakukan (password Windows Kak tidak pernah dikirim assistant); diuji terpisah dengan izin Kak.
- **Catatan:** host tanpa elevasi tetap jalan untuk sesi unlocked; spawn helper gagal dengan WARN `lock-screen helper spawn failed: …` (tidak fatal). Gerbang kode: fmt OK, clippy `-D warnings` bersih, `cargo test --workspace` hijau (386 test, 2026-12-16).

## F1-15a — Tanda tangan server + verifikasi pin (X-7) ✅

- **Tujuan:** pin `server_pubkey` benar-benar memverifikasi balasan server, bukan sekadar wajib ada di config.
- **Implementasi:** field `signature` + `signed`/`verify` di `RegisterOk`/`LookupOk`/`PeerAddr`/`RelayOk`/`RelayAttach` (`protocol/msg.rs`); server menandatangani (rendezvous + relay menerima `DeviceIdentity`, bin memuat dari `--identity`/env `DESKMATE_SERVER_SEED` dan menolak start tanpanya); host memverifikasi `REGISTER_OK`/`RELAY_OK`/`RELAY_ATTACH`, viewer memverifikasi `LOOKUP_OK`/`RELAY_OK` (`ConnectConfig.server_pubkey` + `RendezvousClient::pinned` + `HostConfig.server_pubkey`); mismatch → `ServerKeyMismatch` (ErrorCode 8) / `RdvError::ServerKeyMismatch`.
- **Bukti:** 383 test hijau (291 core + 12 host lib + 12 host session + 2 ui_smoke + 41 server lib + 10 server bin + 4 e2e + 4 viewer lib + 7 viewer session), termasuk test baru `lookup_rejects_a_reply_signed_by_the_wrong_key`; fmt + clippy `-D warnings` bersih.

## F1-15b — Deploy server ke VPS ✅ (server live; DNS menyusul)

- **Status nyata:** `deskmate-server` live di VPS `43.129.52.52` (systemd `deskmate-server.service`, `User=deskmate`, seed `/etc/deskmate/server-seed` 0600, pubkey ter-pin klien `c389e374…b13`). Build native di VPS (egress crates OK); unit di `deploy/deskmate-server.service`, runbook `docs/deploy-server.md`.
- **Bukti live:** dari PC Kak (jaringan rumahan) dengan `DESKMATE_SERVER=43.129.52.52:21116` + pin pubkey server: viewer menerima `LOOKUP_OK`/`PEER_OFFLINE` bertanda tangan (verifikasi pin lulus), host REGISTER berhasil (`registered (heartbeat 30 s)`), TCP relay parkir. Commit: F1-15a `d0f943b`, F1-15b `b9826ba`.
- **Risiko terbuka (dicatat, belum dikejar):** flakiness jalan masuk — REGISTER pertama kadang timeout lalu retry heartbeat berhasil; satu kali parkir TCP ke relay:21117 sempat `10060` lalu pulih sendiri. Dugaan: loss/delay sesaat di jalur ISP↔VPS, bukan bug server (di VPS journal tidak ada error; balasan bertanda tangan konsisten). Perlu pengukuran ulang bila muncul lagi.
- **Sisa:** DNS A `deskmate.wekanz.id` → `43.129.52.52` dibuat via panel Rumahweb (di tangan Kak); ufw di VPS masih nonaktif (port terbuka lebar) — pertimbangkan aktifkan ufw allow 21116/udp 21116/tcp 21117/tcp saja.

- **Tujuan:** `deskmate-server` jalan di `43.129.52.52`, DNS `deskmate.wekanz.id`.
- **File tersentuh:** `docs/deploy-server.md`, `deploy/deskmate-server.service`.
- **Langkah:** A record → 43.129.52.52; buka UDP 21116, TCP 21116, TCP 21117 di firewall VPS (dan cek tidak diblokir provider); `cargo build --release`; systemd unit `Restart=always`, `User=deskmate`, log ke journald; `deskmate-server --check-config` di VPS; uji dari luar (LOOKUP dari HP/laptop).
- **Acceptance criteria:** `--check-config` OK di VPS; `REGISTER` host rumahan terlihat dari VPS log; `nc -zu` / test UDP dari luar berhasil; server restart → heartbeat host konek lagi ≤ 30 s.

---

## Dependensi baru yang perlu persetujuan Kak

| Crate | Untuk | Catatan |
|---|---|---|
| `postcard 1.2` | payload wire (F1-1) | ADR-0002 |
| `ed25519-dalek 3.0` | identitas perangkat (F1-2) | ADR-0002 |
| `snow 0.10.3` | Noise XX (F1-3) | ADR-0002 |
| `spake2 0.4` | password PAKE (F1-4) | ADR-0002 |
| `windows 0.6x` | DPAPI, SendInput, DXGI, tray, ACL | hanya `#[cfg(windows)]` — di Linux test tidak dikompilasi |
| `tokio 1.x` | server async + host/transport | **belum pernah disetujui**; alternatif: std thread + non-blocking. Perlu keputusan. |
| `jpeg-encoder` (atau `image`) | MJPEG Fase 1 (F1-9) | Fase 2: ganti H.264 via Media Foundation/FFmpeg |
| `clap 4` | argumen CLI viewer/host | opsional; parser manual sudah ada di server |

## Pertanyaan terbuka Fase 1 (punya default)

| # | Pertanyaan | Default kalau tidak dijawab |
|---|---|---|
| 1 | Viewer Fase 1 cukup CLI + dump `frame.jpg`, atau perlu window Win32 untuk melihat langsung? | CLI + dump frame; window menyusul di Fase 2 (Flutter) — hemat waktu |
| 2 | Async runtime: **tokio** untuk server, atau std thread murni? | `tokio` (server butuh banyak koneksi; lebih sulit salah) — **mohon OK** karena dependensi besar |
| 3 | Codec Fase 1: MJPEG dulu (F1-9), H.264 hardware (F1-10b) setelah pipeline jalan? | MJPEG dulu |
| 4 | Host Fase 1: window Win32 native (bukan Flutter)? | Ya — Flutter baru Fase 2, satu codebase UI tetap untuk Windows final + Android |
| 5 | Batas waktu F1-14 untuk uji lock screen: kalau gagal, lanjut atau hentikan? | Catat sebagai risiko terbuka, lanjut ke F1-15; fallback helper service jadi task F1-16 terpisah |
