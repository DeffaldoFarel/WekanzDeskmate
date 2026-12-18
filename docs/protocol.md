# Kontrak Protokol — Wekanz Deskmate

| Field | Nilai |
|---|---|
| Versi dokumen | 1.0 (F0-2, 14 Des 2026) |
| Versi protokol (`envelope.version`) | **1** |
| Status | Normatif untuk Fase 1. Implementasi: `crates/deskmate-core/src/protocol.rs` |
| Terkait | PRD §7, §9 · ADR-0001 (server) · ADR-0002 (serialisasi & kripto) |

Dokumen ini adalah **sumber kebenaran** untuk bentuk pesan. Kalau kode dan dokumen berbeda, dokumen ini yang benar sampai diubah lewat ADR.

---

## 1. Prinsip

1. **Satu envelope untuk semua.** Tidak ada format "ad hoc" di luar §2.
2. **Semua integer big-endian (network order)** di header envelope. Payload memakai postcard (varint little-endian) — aturan ini hanya untuk header.
3. **Kontrol = reliable stream** (TCP langsung atau relay TCP). **Video = datagram** (UDP) di jalur P2P; lewat relay, video di-tunnel di stream yang sama (§7.3).
4. **Server buta isi.** Server hanya membaca envelope yang belum terenkripsi pada pesan `0x05xx`; untuk semua pesan sesi, server melihat ciphertext.
5. **Setiap field harus lengkap.** Tidak boleh ada field placeholder tanpa tipe, satuan, dan arah.
6. **Kode alasan memakai `ErrorCode`** (§9), bukan string bebas.

---

## 2. Envelope (24 byte, selalu ada)

```
 offset  size  field          tipe        catatan
 0       4     magic          [u8;4]      "DSMT" (0x44 0x53 0x4D 0x54)
 4       1     version        u8          versi mayor protokol = 1
 5       2     msg_type       u16         §3, big-endian
 7       1     flags          u8          bit0=encrypted, bit1=fragmented, bit2=ack_requested, bit3=has_error
 8       8     session_id     u64         0 = belum ada sesi (handshake awal)
 16      4     seq            u32         urutan per-channel, mulai 1, wrap modulo 2^32
 20      4     payload_len    u32         panjang payload dalam byte (setelah header)
 24      N     payload        [u8]        postcard, terenkripsi bila flags.bit0=1
```

**Aturan envelope**

| Aturan | Detail |
|---|---|
| `magic` salah | Tutup koneksi tanpa balasan (diam-diam) — jangan beri info ke pemindai |
| `version` tidak dikenal | Balas `ERROR{version_mismatch}` bila header masih bisa diparse, lalu tutup |
| `payload_len` > 1 MiB | Tolak: `ERROR{protocol_error}`, tutup. Batas keras anti-DoS |
| `session_id` | Ditetapkan host di `AUTH_CHALLENGE`, dipakai sampai `BYE`. Sebelum itu viewer mengirim 0 |
| `seq` | Per channel (satu per arah per koneksi). Penerima menolak frame dengan `seq` duplikat dalam jendela 64 terakhir untuk channel reliable |
| `flags.bit0` | 0 hanya pada tiga pesan handshake pertama (`HELLO`, `AUTH_CHALLENGE`, `AUTH_RESPONSE`) dan semua pesan `0x05xx` ke server; selain itu wajib 1 |
| Setelah `AUTH_OK` | Semua payload WAJIB terenkripsi Noise transport (ADR-0002). Penerima menolak (`protocol_error`) bila flag 0 |

---

## 3. Tabel pesan

Semua `msg_type` terdaftar di sini. Nomor tidak boleh dipakai ulang.

### 3.1 Handshake & auth — `0x01xx`

| Kode | Nama | Arah | Channel | Enkripsi | Ringkas |
|---|---|---|---|---|---|
| 0x0101 | `HELLO` | viewer → host | reliable | tidak* | versi protokol, identitas viewer, kapabilitas |
| 0x0102 | `AUTH_CHALLENGE` | host → viewer | reliable | tidak* | pesan SPAKE2 host + mode auth + `session_id` |
| 0x0103 | `AUTH_RESPONSE` | viewer → host | reliable | tidak* | pesan SPAKE2 viewer + konfirmasi kunci |
| 0x0104 | `AUTH_OK` | host → viewer | reliable | ya | sesi dibuka; kunci konfirmasi host |
| 0x0105 | `AUTH_FAILED` | host → viewer | reliable | ya | `code: ErrorCode`, sisa percobaan |
| 0x0106 | `CONSENT_REQUEST` | host → viewer | reliable | ya | host sedang menampilkan dialog persetujuan |
| 0x0107 | `CONSENT_RESPONSE` | host → viewer | reliable | ya | keputusan manusia di sisi host |
| 0x0108 | `ERROR` | dua arah | reliable | ya | `code: ErrorCode`, pesan untuk log |

\* Tiga pesan pertama (`HELLO`, `AUTH_CHALLENGE`, `AUTH_RESPONSE`) adalah lapisan handshake Noise XX (ADR-0002) — isinya ciphertext Noise, tapi tidak memakai Noise transport yang sama dengan sesi.

**Catatan arah `CONSENT_*` (H-4):** dialog persetujuan ada di **host** (manusia di sisi PC). Viewer tidak pernah memberi izin — ia hanya diberi tahu. Karena itu `CONSENT_REQUEST` dan `CONSENT_RESPONSE` keduanya berarah host → viewer: yang pertama "dialog tampil, tunggu", yang kedua "diterima/ditolak".

### 3.2 Video — `0x02xx`

| Kode | Nama | Arah | Channel | Ringkas |
|---|---|---|---|---|
| 0x0201 | `VIDEO_CONFIG` | host → viewer | reliable | codec, resolusi, fps target, bitrate target |
| 0x0202 | `VIDEO_FRAME` | host → viewer | **datagram** | header frame + potongan payload |
| 0x0203 | `VIDEO_FEEDBACK` | viewer → host | **datagram** | packet loss, rtt, fps diterima → host menyesuaikan bitrate |
| 0x0204 | `KEYFRAME_REQUEST` | viewer → host | reliable | minta keyframe (setelah loss parah / connect baru) |
| 0x0205 | `VIDEO_OPTIONS` | viewer → host | reliable | `max_edge` u16 + `quality` u8: minta resolusi/quality stream lebih kecil (F2-12) |
| 0x0206 | `DISPLAY_LIST` | host → viewer | reliable | daftar layar host + layar yang sedang dikirim (hanya bila caps bit4) |
| 0x0207 | `DISPLAY_SELECT` | viewer → host | reliable | `index` u8: kirim layar ini |

### 3.3 Input — `0x03xx`

| Kode | Nama | Arah | Channel | Ringkas |
|---|---|---|---|---|
| 0x0301 | `INPUT_MOUSE` | viewer → host | reliable | gerak absolut/relatif, tombol, scroll |
| 0x0302 | `INPUT_KEY` | viewer → host | reliable | tombol fisik via HID usage + modifier |
| 0x0303 | `INPUT_TEXT` | viewer → host | reliable | string Unicode (untuk IME / teks panjang) |

### 3.4 Sesi — `0x04xx`

| Kode | Nama | Arah | Channel | Ringkas |
|---|---|---|---|---|
| 0x0401 | `PING` | dua arah | reliable | nonce + timestamp pengirim |
| 0x0402 | `PONG` | dua arah | reliable | gema nonce + timestamp |
| 0x0403 | `BYE` | dua arah | reliable | penutupan sesi dengan `ErrorCode` |
| 0x0404 | `VIEW_ONLY` | viewer → host | reliable | `enabled` u8: selama ≠ 0 host mengabaikan semua input (V-11) |

### 3.5 Server (rendezvous & relay) — `0x05xx`

Pesan ini **tidak terenkripsi** (server harus membacanya). Isinya hanya metadata — tidak pernah password, tidak pernah payload sesi.

| Kode | Nama | Arah | Channel | Ringkas |
|---|---|---|---|---|
| 0x0501 | `REGISTER` | host → server | UDP | id (9 digit), pubkey perangkat, port lokal, ttl |
| 0x0502 | `REGISTER_OK` | server → host | UDP | id, interval heartbeat |
| 0x0503 | `LOOKUP` | viewer → server | UDP | id yang dicari |
| 0x0504 | `LOOKUP_OK` | server → viewer | UDP | alamat host, pubkey host, nat_type |
| 0x0505 | `PEER_ADDR` | server → viewer + host | UDP | alamat lawan untuk hole punching |
| 0x0506 | `RELAY_ALLOC` | viewer → server | TCP | session_id, id host |
| 0x0507 | `RELAY_OK` | server → viewer | TCP | token relay, alamat relay |
| 0x0508 | `PEER_OFFLINE` | server → viewer | UDP | id tidak terdaftar / heartbeat kedaluwarsa |
| 0x0509 | `RELAY_ATTACH` | server → host | TCP | viewer menunggu; host diminta menempel ke sesi relay |

---

## 4. Urutan handshake (normatif)

**Lapisan Noise dulu, lalu isi pesan.** Tiga pesan pertama adalah pesan handshake Noise XX (ADR-0002); *payload envelope*-nya adalah pesan Noise itu, dan field protokol (`HELLO`, `AUTH_CHALLENGE`, `AUTH_RESPONSE`) bepergian **di dalam** payload Noise:

```text
envelope.payload(HELLO)          = noise_write_1( postcard(Hello) )
envelope.payload(AUTH_CHALLENGE) = noise_write_2( postcard(AuthChallenge) )
envelope.payload(AUTH_RESPONSE)  = noise_write_3( postcard(AuthResponse) )
```

Konsekuensi yang mengikat:

| Aturan | Detail |
|---|---|
| `flags.bit0` pada tiga pesan ini | **0** — payload belum memakai transport cipher sesi (Noise transport baru aktif setelah `AUTH_OK`) |
| `HELLO` di wire | pesan Noise 1 = 32 byte ephemeral key + `postcard(Hello)` **terbaca** (XX belum punya kunci pada pesan 1). Jangan taruh rahasia di `HELLO` |
| `AUTH_CHALLENGE` / `AUTH_RESPONSE` | payload Noise — **terenkripsi** oleh kunci hasil DH (`ee`/`es`/`se`) |
| Kunci statis Noise | kunci X25519 turunan dari identitas Ed25519 (`x25519_public_from_ed25519`). Penerima **wajib** mencocokkan `remote_static()` handshake dengan `viewer_pubkey` (HELLO) / `host_pubkey` (AUTH_OK); beda → tolak (`auth_failed`) |
| Setelah `AUTH_OK` | `envelope.payload = noise_transport_encrypt(postcard(msg))`, `flags.bit0 = 1` |

```
viewer                                              host
  │── HELLO ───────────────────────────────────────▶│  proto_min, proto_max, viewer_id, caps
  │◀───────────────────────── AUTH_CHALLENGE ───────│  spake2_msg_host, auth_mode, session_id, attempts_left
  │── AUTH_RESPONSE ───────────────────────────────▶│  spake2_msg_viewer, key_confirm_viewer
  │                                                 │  [host verifikasi password]
  │             ┌── jika auth_mode = password_only ─┤  langsung lanjut
  │             └── jika auth_mode = password+consent┤  host tampilkan dialog
  │◀───────────────────────── CONSENT_REQUEST ──────│  timeout_s = 30
  │◀───────────────────────── CONSENT_RESPONSE ─────│  decision = accepted | denied
  │◀───────────────────────── AUTH_OK ──────────────│  key_confirm_host
  │── PING ────────────────────────────────────────▶│
  │◀──────────────────────────────────── PONG ──────│
```

**Langkah 1 — `HELLO`** (viewer → host, `0x0101`)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| proto_min | u16 | versi terendah yang didukung viewer (1) |
| proto_max | u16 | versi tertinggi (1) |
| viewer_id | [u8;9] | 9 digit ASCII ID perangkat viewer (H-1) |
| viewer_pubkey | [u8;32] | Ed25519 publik perangkat viewer |
| caps | u32 | bitmask kapabilitas viewer (bit0=input mouse, bit1=input key, bit2=input text, bit3=clipboard — reserved, bit4=multi-monitor, bit5=decode H.264 — ADR-0009) |
| client_version | String | mis. `"0.1.0"` (untuk log, bukan logika) |

**Langkah 2 — `AUTH_CHALLENGE`** (host → viewer, `0x0102`)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| session_id | u64 | bukan nol; dipakai semua pesan setelah ini |
| auth_mode | u8 | 0=password_only, 1=password+consent, 2=consent_only (password kosong) |
| spake2_msg_host | [u8] | 33 byte untuk `Ed25519Group` (spake2 0.4). Panjang lain → `AUTH_FAILED{auth_failed}` |
| attempts_left | u8 | sisa percobaan password sebelum lockout (X-4 `rate_limited`) |
| lockout_s | u16 | 0 = tidak sedang terkunci; >0 = detik sampai boleh coba lagi |
| host_fingerprint | [u8;16] | SHA-256(pubkey host)[0..16] untuk verifikasi tampilan |

**Langkah 3 — `AUTH_RESPONSE`** (viewer → host, `0x0103`)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| spake2_msg_viewer | [u8] | |
| key_confirm_viewer | [u8;32] | HMAC/BLAKE2s keyed atas transcript (§4.1) |

**Langkah 4 — `AUTH_OK`** (host → viewer, `0x0104`)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| key_confirm_host | [u8;32] | kebalikan dari langkah 3 |
| host_id | [u8;9] | 9 digit ID host |
| host_pubkey | [u8;32] | Ed25519 publik host (viewer bisa pin bila mau) |
| display_w | u16 | lebar layar utama host (piksel) |
| display_h | u16 | tinggi layar utama host (piksel) |

**`AUTH_FAILED`** (`0x0105`): `code: u8` (indeks `ErrorCode` §9), `attempts_left: u8`, `lockout_s: u16`.

### 4.1 Transcript untuk key confirmation

Transcript = `HELLO || AUTH_CHALLENGE || AUTH_RESPONSE` — maksudnya **byte payload envelope** ketiga pesan itu apa adanya (yaitu tiga pesan Noise yang dikirim), dalam urutan kemunculan. Di-hash BLAKE2s-256, lalu kunci konfirmasi = keyed-BLAKE2s-256(key = kunci sesi SPAKE2, data = hash transcript). Implementasi: `crates/deskmate-core/src/crypto/confirm.rs` (`Transcript::push/hash`, `key_confirm`).

Vektor uji terkunci (dipakai test): transcript = `b"hello-frame" ‖ b"challenge-frame" ‖ b"response-frame"`, key = 32 byte `0xaa` → tag `ed7bd6dddd864439ebd7533b251467ab0b9146d3d10bcd110819510f8037ac1a` (dicek silang dengan `hashlib.blake2s` Python).

Kedua sisi harus memberi nilai yang sama; jika tidak → `AUTH_FAILED{auth_failed}`.

Alasan: mengikat konfirmasi ke seluruh percakapan, sehingga pesan tidak bisa ditukar/di-replay antar sesi.

Catatan urutan kode (diselesaikan F1-3): `key_confirm_viewer` dikirim **di dalam** `AUTH_RESPONSE`, jadi ia tidak bisa mencakup `AUTH_RESPONSE` itu sendiri. Aturannya:

| Konfirmasi | Transcript yang dicakup |
|---|---|
| `AUTH_RESPONSE.key_confirm_viewer` | `HELLO ‖ AUTH_CHALLENGE` (dua pesan yang sudah dilihat viewer) |
| `AUTH_OK.key_confirm_host` | `HELLO ‖ AUTH_CHALLENGE ‖ AUTH_RESPONSE` (tiga pesan) |

Viewer membuktikan tahu kunci sesi setelah melihat `AUTH_CHALLENGE`; host membuktikannya setelah melihat ketiganya. Keduanya dihitung dengan `key_confirm(kunci_sesi, &transcript)` atas akumulasi pada titik masing-masing.

### 4.2 Aturan waktu & percobaan

| Aturan | Nilai |
|---|---|
| Timeout satu langkah handshake | 10 detik → `AUTH_FAILED{timeout}` |
| Timeout dialog consent | 30 detik → `AUTH_FAILED{rejected}` (atau `timeout`; host pilih yang benar) |
| Password salah | `attempts_left` berkurang; habis → `rate_limited` + lockout 60 detik per ID |
| Koneksi ditolak karena sedang dipakai | `AUTH_FAILED{busy}` (H-6) |
| Versi tidak cocok | `ERROR{version_mismatch}` lalu tutup, sebelum `AUTH_CHALLENGE` |

---

### 4.2a Di mana `AUTH_FAILED` boleh muncul (diselesaikan F1-12)

| Kapan | Bentuk | Alasan |
|---|---|---|
| Sebelum SPAKE2: `busy`, `rate_limited`, host tanpa password | **frame `AUTH_FAILED` polos** (envelope msg_type `0x0105`, `flags = 0`), lalu koneksi ditutup | payload m2 hanya boleh `postcard(AuthChallenge)`; `postcard(AuthFailed)` 4 byte tidak bisa dibedakan dari `AuthChallenge` (postcard positional). Frame ini tidak memuat rahasia (code, attempts_left, lockout_s) |
| Setelah `AUTH_RESPONSE` diverifikasi (password salah) | **terenkripsi** transport Noise, `flags.bit0 = 1` | transport sudah aktif setelah m3 |
| Setelah consent ditolak | **terenkripsi**, didahului `CONSENT_RESPONSE{decision=0}` | sama |

`AUTH_OK` dan `CONSENT_REQUEST` / `CONSENT_RESPONSE` juga dikirim **terenkripsi** dengan transport Noise (`flags.bit0 = 1`) — transport aktif begitu `AUTH_RESPONSE` (m3 Noise) selesai ditulis/dibaca.

Catatan: pada Noise XX, kunci statis inisiator (viewer) baru dikirim di m3. Pengecekan `remote_static() == x25519_public_from_ed25519(HELLO.viewer_pubkey)` karena itu dilakukan host **setelah** membaca `AUTH_RESPONSE`, bukan setelah `HELLO`.

## 5. Payload per pesan

Semua payload = postcard (ADR-0002). Urutan field = urutan wire.

### 5.1 `VIDEO_CONFIG` (0x0201, reliable, host → viewer)

| Field | Tipe | Satuan |
|---|---|---|
| codec | u8 | 0=H.264, 1=HEVC, 2=AV1, 3=JPEG (snapshot/fallback) |
| width | u16 | piksel |
| height | u16 | piksel |
| fps_target | u8 | frame/detik |
| bitrate_kbps | u32 | kilobit/detik |
| gop_frames | u16 | interval keyframe |

### 5.2 `VIDEO_FRAME` (0x0202, datagram, host → viewer)

Header 22 byte di awal payload, lalu potongan data:

| Field | Tipe | Satuan |
|---|---|---|
| frame_seq | u32 | naik per frame |
| ts_us | u64 | mikrodetik, jam monotonic host |
| codec | u8 | sama dengan `VIDEO_CONFIG.codec` |
| flags | u8 | bit0=keyframe |
| width | u16 | piksel |
| height | u16 | piksel |
| frag_index | u16 | 0-based |
| frag_count | u16 | ≥ 1 |
| chunk | [u8] | sisa payload |

**Ukuran & fragmentasi**

- Datagram UDP total (envelope + payload) **≤ 1200 byte** (di bawah MTU umum 1500, menghindari frag IP).
- Maka `chunk` ≤ `1200 − 24 (envelope) − 22 (header) − 16 (tag Noise)` = **1138 byte**.
- Penerima menyusun ulang berdasarkan `frame_seq` + `frag_index`; jendela reassembly 16 frame. Frame tidak lengkap dalam 100 ms dibuang (bukan ditunggu) — video lebih baik lompat daripada macet.
- Viewer boleh meminta keyframe (`0x0204`) setelah `frag_count` hilang melebihi 3 frame berturut-turut.

**Codec H.264 (ADR-0009)**

- Host hanya mengirim `codec = 0` (H.264) kepada viewer yang menyalakan `HELLO.caps` bit5. Tanpa bit itu semua frame `codec = 3` (MJPEG), seperti sebelumnya.
- `codec` berlaku **per frame** dan boleh berganti di tengah sesi (mis. layar kunci = MJPEG, desktop = H.264, atau fallback bila encoder gagal). Setiap pergantian codec atau ukuran didahului `VIDEO_CONFIG` baru; frame H.264 pertama sesudahnya selalu keyframe.
- Bitstream H.264: Annex-B (start code `00 00 01` / `00 00 00 01`), profil Constrained Baseline, tanpa B-frame. Satu `VIDEO_FRAME` = satu access unit. Setiap keyframe (IDR, `flags.bit0 = 1`) diawali SPS dan PPS, sehingga decoder bisa mulai dari keyframe mana pun.
- Keyframe dikirim setiap `gop_frames` frame, saat `KEYFRAME_REQUEST`, dan setiap ukuran frame berubah.
- Frame H.264 bergantung pada frame sebelumnya. Bila viewer melihat celah `frame_seq` (frame dibuang atau tidak lengkap) pada H.264, ia **membuang semua frame H.264 berikutnya sampai keyframe** dan mengirim `KEYFRAME_REQUEST{reason = 1}` segera, paling sering satu per 500 ms. Aturan "3 frame berturut-turut" di atas hanya untuk MJPEG.

### 5.3 `VIDEO_FEEDBACK` (0x0203, datagram, viewer → host)

| Field | Tipe | Satuan |
|---|---|---|
| loss_pct | u8 | persen paket hilang (0–100) dalam 1 detik terakhir |
| rtt_ms | u16 | milidetik |
| fps_recv | u8 | frame/detik yang berhasil dirakit |
| last_frame_seq | u32 | untuk deteksi gap |

Host wajib menurunkan `bitrate_kbps` bertahap bila `loss_pct > 5` atau `rtt_ms > 200`; menaikkan kembali hanya bila keduanya rendah 5 detik berturut-turut.

Angka langkah yang dipakai implementasi (`video::feedback::QualityController`): laporan buruk → `quality` −10 dan `bitrate_kbps` −20 % seketika, reset hitungan "baik"; setiap 5 detik baik berturut-turut → `quality` +5 dan `bitrate_kbps` +10 %, lalu jam mulai ulang. Batas: `quality` 25..85, `bitrate_kbps` initial/10 .. 2× initial.

### 5.4 `KEYFRAME_REQUEST` (0x0204, reliable, viewer → host)

| Field | Tipe |
|---|---|
| reason | u8 (0=connect, 1=loss, 2=manual) |

### 5.4b `VIDEO_OPTIONS` (0x0205, reliable, viewer → host)

| Field | Tipe | Keterangan |
|---|---|---|
| max_edge | u16 | sisi terpanjang frame yang diminta (piksel); 0 = resolusi native |
| quality | u8 | 25..85; 0 = pakai setelan host saat ini |

Untuk stream H.264 (ADR-0009), `quality` dipetakan linear ke bitrate target
encoder: 25 → 500 kbps, 85 → 6000 kbps (`500 + (quality − 25) × 5500 / 60`).
Mengubah bitrate tidak membuat ulang encoder dan tidak memaksa keyframe.

Host men-scale (bilinear) frame ke `max_edge` dengan rasio aspek tetap dan
dimensi genap, lalu mengirim `VIDEO_CONFIG` baru bila ukuran output berubah.
Default setelah `AUTH_OK`: native (sama dengan `max_edge = 0`).

Di luar itu, host mengirim `VIDEO_CONFIG` baru setiap kali ukuran frame berubah
(ganti layar, layar kunci, resolusi PC diubah), sebelum frame pertama dengan
ukuran baru.

### 5.4c `DISPLAY_LIST` (0x0206, reliable, host → viewer)

| Field | Tipe | Keterangan |
|---|---|---|
| displays | [Display] | minimal 1; urutan: layar utama, lalu menurut x, lalu y |
| current | u8 | indeks layar yang dipilih (0-based) |

`Display`: `width` u16, `height` u16 (piksel, setelah rotasi), `x` i32, `y` i32
(posisi di desktop virtual; layar utama di 0,0), `flags` u8 (bit0 = layar utama;
bit1 = entri sintetis "semua layar", ADR-0008).

Bila host punya sekurang-kurangnya dua layar nyata, `displays` diakhiri satu
entri sintetis "semua layar" (bit1 menyala, tidak pernah bit0): `width`/`height`/
`x`/`y` adalah persegi panjang gabungan (union) semua layar nyata. Memilihnya
mengirim satu gambar yang berisi semua monitor pada tempatnya di desktop virtual.

Dikirim setelah `VIDEO_CONFIG` pertama dan setiap kali isinya berubah. **Hanya**
untuk viewer yang menyalakan `HELLO.caps` bit4: viewer lama menutup sesi saat
menerima `msg_type` yang tidak dikenalnya.

### 5.4d `DISPLAY_SELECT` (0x0207, reliable, viewer → host)

| Field | Tipe | Keterangan |
|---|---|---|
| index | u8 | indeks di `DISPLAY_LIST` terakhir; di luar rentang diabaikan |

Jawabannya `DISPLAY_LIST` dengan `current` baru. Selama PC terkunci gambar dan
input tetap di layar utama; pilihan berlaku lagi setelah unlock. Itu termasuk
pilihan entri "semua layar" (bit1): gambar gabungan hanya ada di desktop normal,
dan pilihan itu kembali setelah unlock.

### 5.5 `INPUT_MOUSE` (0x0301, reliable, viewer → host)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| kind | u8 | 0=move_abs, 1=move_rel, 2=button, 3=scroll |
| buttons | u8 | bitmask: bit0=kiri, bit1=kanan, bit2=tengah, bit3=x1, bit4=x2 |
| x | i32 | kind 0: 0..65535 (normalisasi lebar layar yang sedang dikirim); kind 1: delta piksel; kind 2: abaikan; kind 3: delta wheel (kelipatan 120) |
| y | i32 | kind 0: 0..65535 (normalisasi tinggi layar yang sedang dikirim); kind 1: delta piksel; kind 2: abaikan; kind 3: delta horizontal |

Catatan: `kind=2` (button) mengubah tombol yang ditekan/dilepas — `buttons` adalah **keadaan setelah** event (bit 1 = sedang ditekan). Host menyimpulkan transisi dari state sebelumnya.

### 5.6 `INPUT_KEY` (0x0302, reliable, viewer → host)

| Field | Tipe | Satuan / nilai |
|---|---|---|
| hid_usage | u16 | HID Keyboard/Keypad page `0x07` usage ID (mis. 0x04=A, 0x28=Enter, 0x29=Esc) |
| modifiers | u8 | bit0=Ctrl, bit1=Alt, bit2=Shift, bit3=Gui/Meta (kiri); bit4..7 = sisi kanan varian |
| state | u8 | 0=release, 1=press |
| flags | u8 | bit0=snapshot modifier (jangan ubah state modifier host) |

Mapping HID usage → scancode/VK Windows ditulis di Fase 1 (`crates/deskmate-core/src/input/hid_map.rs`), bukan di protokol. Protokol hanya membawa **HID usage** agar netral platform.

### 5.7 `INPUT_TEXT` (0x0303, reliable, viewer → host)

| Field | Tipe | Satuan |
|---|---|---|
| text | String | UTF-8, maksimum 4096 byte per pesan |
| flags | u8 | bit0=kirim sebagai ketikan (bukan tempel); bit1=akhiri dengan Enter |

Untuk teks panjang, viewer memecah per ≤4096 byte di batas karakter.

### 5.8 `PING` / `PONG` (0x0401 / 0x0402, reliable, dua arah)

| Field | Tipe | Satuan |
|---|---|---|
| nonce | u64 | acak per PING; PONG menggemakan nilai yang sama |
| ts_us | i64 | mikrodetik jam pengirim; PONG membawa ts_us milik PING |

`PONG` tidak menghitung `rtt` dengan selisih jam antar-mesin (jam bisa berbeda) — pengirim memakai waktu lokalnya sendiri saat PING dikirim dan saat PONG diterima.

### 5.9 `BYE` (0x0403, reliable, dua arah)

| Field | Tipe |
|---|---|
| code | u8 (`ErrorCode` §9) |
| reason_text | String (maks 200 byte, untuk log/UI; tidak boleh berisi rahasia) |

Penerima `BYE` menghentikan streaming dan menutup koneksi dalam < 1 detik (H-8).

### 5.9b `VIEW_ONLY` (0x0404, reliable, viewer → host)

| Field | Tipe |
|---|---|
| enabled | u8 (0 = input aktif lagi, ≠ 0 = abaikan input) |

Terenkripsi (setelah `AUTH_OK`). Selama `enabled != 0` host **tidak** memanggil
input sink untuk `INPUT_MOUSE`, `INPUT_KEY`, maupun `INPUT_TEXT` — desktop
tetap tampil, tidak ada injeksi. Status tidak dikonfirmasi balik; host
mengabaikan pesan ini sebelum autentikasi. Default setelah `AUTH_OK`: input
aktif (0).

### 5.10 `ERROR` (0x0108, reliable, dua arah)

| Field | Tipe |
|---|---|
| code | u8 (`ErrorCode` §9) |
| detail | String (maks 200 byte) |

### 5.11 Pesan consent (0x0106 / 0x0107)

| Pesan | Field (tipe) |
|---|---|
| `CONSENT_REQUEST` (host → viewer) | timeout_s: u16 (detik, default 30) |
| `CONSENT_RESPONSE` (host → viewer) | decision: u8 (0 = denied, 1 = accepted) |

Keduanya terenkripsi (setelah `AUTH_OK`), reliable.

### 5.12 Pesan server (`0x05xx`)

| Pesan | Field (tipe) |
|---|---|
| `REGISTER` | id: [u8;9], pubkey: [u8;32], local_port: u16, ttl_s: u16, signature: [u8;64] |
| `REGISTER_OK` | id: [u8;9], heartbeat_s: u16 (default 30), signature: [u8;64] |
| `LOOKUP` | id: [u8;9] |
| `LOOKUP_OK` | id: [u8;9], addr: [u8;4] IPv4 + port: u16, pubkey: [u8;32], nat_type: u8 (0=unknown,1=open,2=cone,3=symmetric), signature: [u8;64] |
| `PEER_ADDR` | peer_addr: [u8;4] + port: u16, peer_pubkey: [u8;32], role: u8 (0=responder, 1=initiator), signature: [u8;64] |
| `RELAY_ALLOC` | session_id: u64, host_id: [u8;9] |
| `RELAY_OK` | relay_addr: [u8;4] + port: u16, relay_token: [u8;16], signature: [u8;64] |
| `RELAY_ATTACH` | session_id: u64, token: [u8;16], signature: [u8;64] |
| `PEER_OFFLINE` | id: [u8;9] |

**Tanda tangan server (X-7, F1-15a).** Setiap balasan server di atas membawa `signature` = Ed25519 dengan kunci identity server, atas byte `domain ‖ field relevan` (domain per pesan: `deskmate-server-register-ok-v1`, `…-lookup-ok-v1`, `…-peer-addr-v1`, `…-relay-ok-v1`, `…-relay-attach-v1`). Klien (host & viewer) memverifikasi terhadap `server_pubkey` yang di-pin di config; gagal verifikasi → koneksi **ditolak** (`server_key_mismatch`, ErrorCode 8) — tidak pernah menyambung diam-diam. Server menolak start tanpa identity (`--identity` / env `DESKMATE_SERVER_SEED`) karena tanpa itu ia tidak bisa menandatangani apa pun.

Aturan server: ID bertabrakan → `REGISTER` ditolak (host harus generate ID baru). Heartbeat hilang > 3× interval → `PEER_OFFLINE`. `relay_token` kedaluwarsa 60 detik dan hanya boleh dipakai satu sesi.

**Tanda tangan `REGISTER`.** `signature` = Ed25519 atas byte berikut, dengan kunci privat perangkat pemilik `pubkey`:

```text
"deskmate-register-v1" ‖ id(9) ‖ pubkey(32) ‖ local_port(BE u16) ‖ ttl_s(BE u16)
```

Server **wajib** memverifikasi sebelum menyimpan apa pun; gagal → tolak dengan `auth_failed` dan jangan simpan. Tujuannya bukan kerahasiaan, tapi mencegah orang lain mengklaim ID / mencemari buku telepon. Karena `id` ikut ditandatangani, host B tidak bisa mendaftarkan dirinya dengan ID milik host A. Implementasi: `Register::signed` / `Register::verify` (`crates/deskmate-core/src/protocol/msg.rs`).

**Alamat selalu dari sumber datagram**, bukan dari isi pesan — payload `REGISTER`/`LOOKUP` tidak punya field alamat sama sekali, jadi host tidak bisa mengalihkan lookup ke pihak ketiga.

**Pemisahan peran server:** `LOOKUP` dijawab `LOOKUP_OK` bila ID hidup, `PEER_OFFLINE` bila tidak. Server tidak pernah melihat password maupun payload sesi; registry hanya `id → {addr, local_port, pubkey, last_seen}`.

---

## 6. Urutan koneksi lengkap (viewer)

```
1. LOOKUP{id}                       viewer → server (UDP)
2. LOOKUP_OK / PEER_OFFLINE         server → viewer
3. PEER_ADDR                        server → viewer & host (simultan, untuk hole punch)
4. [UDP hole punch: kirim paket probe ke alamat lawan]
5. Jika punching gagal → relay (lihat §6.1) → semua trafik lewat TCP relay
6. HELLO → AUTH_CHALLENGE → AUTH_RESPONSE → [CONSENT_*] → AUTH_OK
7. VIDEO_CONFIG → VIDEO_FRAME... + INPUT_* ... + PING/PONG
8. BYE
```

### 6.1 Jalur relay: host "parkir" lebih dulu

Host di balik CGNAT tidak bisa menerima koneksi masuk — itu justru alasan relay ada. Karena itu **host yang menjaga koneksi kontrol ke relay**, dan viewer menyusul:

```text
host   ── TCP ke relay:21117 ──▶ REGISTER (bertanda tangan)
                                  ◀── REGISTER_OK        (koneksi diparkir, key = ID host)
viewer ── TCP ke relay:21117 ──▶ RELAY_ALLOC{session_id, host_id}
                                   ├─ tidak ada host parkir → PEER_OFFLINE, tutup
                                   └─ ada →
                                        token = 16 byte acak (TTL 60 s, sekali pakai)
                                        ◀── RELAY_OK{addr, port, token}      (ke viewer)
                                        host ◀── RELAY_ATTACH{session_id, token}
                                        relay menyambung kedua socket byte-per-byte
```

Aturan yang mengikat:

| Aturan | Detail |
|---|---|
| `REGISTER` di port relay | wajib bertanda tangan (sama seperti di rendezvous); gagal → `ERROR{auth_failed}` dan tidak diparkir |
| Satu host, satu slot | `REGISTER` ulang dari ID yang sama menggantikan koneksi lama (koneksi lama ditutup) |
| `RELAY_ATTACH` | dikirim ke host **sebelum** relay menjawab viewer, supaya saat viewer mulai bicara Noise, pipa sudah siap |
| Setelah `RELAY_ATTACH` | relay berhenti mem-parse apa pun: sisa byte adalah sesi Noise viewer↔host, relay buta isi |
| Token | 60 detik, sekali pakai; token kedaluwarsa/dipakai ulang → `PEER_OFFLINE`/`ERROR` |
| Kapasitas | maksimum 8 sesi bersamaan; penuh → `ERROR{busy}` |
| Server buta | relay tidak pernah melihat password, kunci sesi, atau payload — hanya `REGISTER`/`RELAY_ALLOC` yang sudah terlihat di atas |

### 6.2 Hole punching: probe PING/PONG

Setelah `LOOKUP`, kedua peer tahu alamat lawan (viewer dari `LOOKUP_OK`, host dari `PEER_ADDR`). Supaya NAT di kedua sisi terbuka, **kedua sisi saling menembak probe secara bersamaan** — inilah alasan server mengirim `PEER_ADDR` ke dua arah, bukan hanya ke viewer.

```text
viewer ── PING(nonce_v) ──▶ host           viewer ◀── PING(nonce_h) ── host
viewer ◀── PONG(nonce_v) ── host           viewer ── PONG(nonce_h) ──▶ host
```

| Aturan | Detail |
|---|---|
| Isi probe | `PING{nonce, ts_us}` / `PONG{nonce, ts_us}` dalam envelope `session_id=0`, `seq=0`, `flags=0` |
| Terenkripsi? | **Tidak.** Belum ada sesi Noise; probe hanya membawa nonce acak + timestamp, tidak ada rahasia |
| Dianggap berhasil | Begitu menerima probe valid dari alamat peer (PONG untuk nonce kita, atau PING peer itu sendiri) |
| Menjawab probe | Setiap `PING` dari peer dijawab `PONG` yang menggemakan nonce+ts — supaya sisi lawan juga berhasil |
| Jumlah probe | 3, jarak 2 detik; total anggaran **6 detik**, lalu menyerah dan jatuh ke relay (§6.1) |
| Socket | Satu socket UDP dipakai untuk `LOOKUP`, probe, dan sesi. Mengganti socket = mengganti port sumber = mapping NAT baru = punch gagal |
| Trafik asing | Probe dari alamat selain peer diabaikan |

Implementasi: `crates/deskmate-core/src/transport/punch.rs` (`punch`, `answer_probes`, `classify`) dan orkestrasinya `transport::connect` (`LOOKUP` → punch → relay).

---

## 7. Transport binding

### 7.1 Control channel (reliable)

- TCP langsung ke `host.local_port` (hasil hole punch / `PEER_ADDR`) atau TCP ke relay setelah `RELAY_OK`.
- Framing: envelope 24 byte `payload_len` → penerima membaca tepat `payload_len` byte. Tidak ada delimiter.
- Backpressure: pengirim tidak boleh menahan > 64 KiB data belum terkirim; viewer yang lambat → host menahan frame, bukan menumpuk.
- Klasifikasi kegagalan (`crates/deskmate-core/src/transport`): EOF di antara frame = peer pergi (`Ok(None)`), I/O error = `peer_offline`, frame rusak / terpotong / `seq` duplikat dalam 64 frame = `protocol_error`. `payload_len` 1 MiB dicek di header sebelum alokasi payload.

### 7.2 Video channel (datagram, P2P)

- UDP ke alamat host (port yang sama dengan `local_port` hasil lookup / `PEER_ADDR`).
- Satu datagram = satu envelope + satu fragmen `VIDEO_FRAME`.
- Tidak ada retransmisi. Loss ditangani oleh feedback + keyframe.

### 7.3 Video lewat relay

Relay adalah **TCP**. Saat relay aktif, `VIDEO_FRAME` ikut dialirkan sebagai frame reliable dalam stream yang sama dengan kontrol (dipisah berdasarkan `msg_type`).

Konsekuensi yang diterima: tidak ada packet loss, tapi ada **head-of-line blocking** — latensi bisa naik saat jaringan buruk. Kecepatan frame diturunkan otomatis lewat `VIDEO_FEEDBACK`. Relay UDP (port terpisah) dicatat sebagai kandidat Fase 4, bukan bagian kontrak ini.

---

## 8. Versi & kompatibilitas

| Aturan | Detail |
|---|---|
| Sumber versi | `envelope.version` (u8) = versi **mayor**; `HELLO.proto_min/max` = rentang yang didukung |
| Negosiasi | Pakai versi tertinggi yang ada di irisan `[proto_min, proto_max]` kedua sisi |
| Tidak ada irisan | Host mengirim `ERROR{version_mismatch}` lalu tutup. Viewer menampilkan pesan, tidak retry |
| Perubahan non-breaking | Menambah tipe pesan baru, menambah field di **akhir** struct, menambah nilai enum di akhir → tetap versi yang sama |
| Perubahan breaking | Menghapus field, mengubah tipe/arti field, mengubah nomor `msg_type` → naik versi mayor, file ini + ADR baru |
| Field tak dikenal | Penerima v1 **harus menolak** payload yang panjangnya tidak sesuai yang diharapkan (`protocol_error`), bukan mengabaikan ekor — mencegah salah tafsir saat versi berbeda |
| Nomor `msg_type` | Tidak pernah dipakai ulang, bahkan setelah dihapus |

---

## 9. `ErrorCode` (wire: u8)

| Nilai | Nama | Arti | Muncul di |
|---|---|---|---|
| 0 | internal | kesalahan tak terduga | `ERROR`, `BYE`, `AUTH_FAILED` |
| 1 | auth_failed | password salah / konfirmasi kunci gagal | `AUTH_FAILED` |
| 2 | peer_offline | host tidak terdaftar atau heartbeat kedaluwarsa | `PEER_OFFLINE` |
| 3 | nat_failed | hole punching gagal dan relay tidak tersedia | `ERROR`, `AUTH_FAILED` |
| 4 | timeout | langkah handshake / sesi melewati batas waktu | semua |
| 5 | busy | host sedang ada satu sesi aktif (H-6) | `AUTH_FAILED` |
| 6 | rejected | manusia menolak / dialog consent habis waktu | `AUTH_FAILED`, `BYE` |
| 7 | version_mismatch | tidak ada versi protokol yang cocok | `ERROR` |
| 8 | server_key_mismatch | `server_pubkey` tidak cocok dengan pin (X-7) | `ERROR` |
| 9 | rate_limited | terlalu banyak percobaan password | `AUTH_FAILED` |
| 10 | protocol_error | envelope/payload tidak valid | `ERROR`, `BYE` |
| 11 | config_invalid | konfigurasi lokal tidak valid/ tidak lengkap — **lokal saja**, tidak pernah dikirim ke peer | `ConfigError` (bukan wire) |

Nilai 12+ dicadangkan. Menambah nilai = non-breaking (§8) tapi harus dicatat di sini.

---

## 10. Timer & konstanta (default)

| Konstanta | Nilai |
|---|---|
| `HANDSHAKE_STEP_TIMEOUT` | 10 s |
| `CONSENT_TIMEOUT` | 30 s |
| `HEARTBEAT_INTERVAL` | 30 s (host → server) |
| `PEER_EXPIRE` | 90 s (3× heartbeat) |
| `PING_INTERVAL` | 5 s (saat sesi berjalan) |
| `SESSION_IDLE_TIMEOUT` | 30 s tanpa PING → `BYE{timeout}` |
| `MAX_DATAGRAM` | 1200 byte |
| `MAX_ENVELOPE_PAYLOAD` | 1 MiB |
| `REASSEMBLY_WINDOW` | 16 frame |
| `REASSEMBLY_TIMEOUT` | 100 ms |
| `RELAY_TOKEN_TTL` | 60 s |
| `PASSWORD_MAX_ATTEMPTS` | 5 per ID per menit; lockout 60 s |
| `RECONNECT_BACKOFF` | 1 s, 2 s, 4 s (3 percobaan) |

---

## 11. Kriptografi di wire (ringkas; detail di ADR-0002)

| Lapisan | Mekanisme |
|---|---|
| Identitas perangkat | Ed25519; ID 9 digit = turunan hash pubkey (F0-5) |
| Handshake kanal | Noise XX (`Noise_XX_25519_ChaChaPoly_BLAKE2s`): payload `HELLO`/`AUTH_CHALLENGE`/`AUTH_RESPONSE` adalah tiga pesan Noise, dengan field protokol di dalam payload Noise (§4) |
| Verifikasi password | SPAKE2 (`Ed25519Group`, peran: viewer=A, host=B) di dalam `AUTH_CHALLENGE`/`AUTH_RESPONSE`; identitas `id_a`=viewer_id, `id_b`=host_id. `session_key = BLAKE2s-256("deskmate-session-key-v1" ‖ spake2_key)` |
| Enkripsi sesi | Noise transport cipher — payload envelope setelah `AUTH_OK` |
| Verifikasi server | `server_pubkey` di-pin di config (X-7); ketidakcocokan → `ERROR{server_key_mismatch}` |
| Integritas per pesan | Tag ChaCha20-Poly1305 dari Noise transport |

Pesan `0x05xx` (ke server) tidak terenkripsi, tetapi **selalu** ditandatangani dengan kunci perangkat pada field `pubkey` (verifikasi Ed25519 atas isi pesan) agar server tidak bisa memalsukan host.

---

## 12. Hal yang sengaja tidak ada di v1

- Clipboard sync, file transfer, audio (non-goal PRD §4 → Fase 4)
- Beberapa layar dalam satu gambar **kecuali** lewat entri sintetis bit1 (§5.4c,
  ADR-0008); `display_w/h` di `AUTH_OK` tetap ukuran layar utama
- Kompresi tambahan di atas codec video
- Enkripsi per-field (semua enkripsi di level kanal)
- Server-side account / token auth (server hanya mengenal ID perangkat)

---

## 13. Verifikasi dokumen ini (dijalankan saat F0-2 selesai)

| Cek | Hasil yang diharapkan |
|---|---|
| Tidak ada placeholder | `grep -inE "todo|fixme|xxx" docs/protocol.md` kosong |
| Nomor `msg_type` unik | 26 kode dari §3, tanpa duplikat |
| Setiap pesan §3 punya detail field | handshake di §4, video/input/sesi di §5, consent di §5.11, server di §5.12 |
| Field punya satuan | semua field numerik di §5 menyebut satuan atau nilai diskret |
| Ukuran datagram | `24 + 22 + tag Noise + chunk ≤ 1200` |
| Konsisten dengan `ErrorCode` AGENTS.md | 10 nama sama persis |
