# ADR-0001 — Arsitektur server: satu proses `deskmate-server` di `deskmate.wekanz.id`

- **Status:** Diterima
- **Tanggal:** 14 Desember 2026
- **Konteks PRD:** §6, §7.3, §13 (pertanyaan terbuka #1)

## Konteks

PC Windows target berada di balik NAT router ISP: alamatnya privat dan bisa berubah. Viewer Android perlu menemukannya hanya dari **ID 9 digit**, tanpa port forwarding dan tanpa IP statis.

Pembanding: RustDesk memecah peran ini jadi dua komponen — `hbbs` (rendezvous + hole punching) dan `hbbr` (relay). Keduanya open source dan wajib ada agar pengalaman "cukup ID + password" bekerja di jaringan nyata. Tanpa keduanya, RustDesk hanya bisa lewat IP publik langsung.

## Keputusan

Satu proses Rust bernama **`deskmate-server`**, di-host di VPS yang sudah ada (`43.129.52.52`), diakses lewat **`deskmate.wekanz.id`**.

Proses ini menjalankan dua peran sekaligus:

| Peran | Fungsi | Port |
|---|---|---|
| **Rendezvous** | registrasi `ID → alamat terakhir` via heartbeat host; bantu hole punching (STUN-like) | UDP 21116, TCP 21116 |
| **Relay** | teruskan paket terenkripsi saat hole punching gagal | TCP 21117 |

Prinsip yang mengikat:

1. **Relay buta isi** — server hanya meneruskan ciphertext, tidak pernah memegang kunci sesi.
2. **Server tidak menyimpan rahasia** — password dan identitas tidak pernah dikirim ke server.
3. **Metadata minimal** — log hanya ID, waktu, durasi, jumlah byte. Tidak ada payload.
4. **P2P diutamakan** — relay hanya aktif setelah hole punching gagal; sesi yang berhasil P2P tidak melewati server sama sekali.
5. **Satu binary, dua peran** — tidak ada dua service terpisah untuk dirawat.

## Konsekuensi

**Positif**
- Satu subdomain, satu proses, satu systemd unit — tidak menambah beban operasional VPS.
- Bandwidth VPS hanya terpakai saat relay benar-benar aktif (perkiraan ~1 GB/jam untuk sesi 1080p).
- Kontrol penuh: tidak bergantung pada server publik pihak ketiga.

**Negatif / biaya**
- Server jadi single point of failure: kalau VPS mati, koneksi baru tidak bisa dibuat (sesi P2P yang sudah berjalan tidak terputus).
- Perlu port UDP + TCP terbuka di firewall VPS dan di Caddy tidak relevan (ini bukan HTTP; Caddy tidak dipakai untuk meneruskan, hanya DNS yang menunjuk ke IP yang sama).
- Perlu TLS/otentikasi minimum di sisi relay agar tidak jadi open relay.

**Mitigasi**
- Heartbeat host tiap 30 detik; sesi P2P yang sudah terbentuk tetap hidup walau server restart.
- Relay menolak koneksi dari ID yang tidak terdaftar.
- Monitoring sederhana: systemd `Restart=always` + log ke journald.

## Konfigurasi server tidak di-hardcode

`deskmate.wekanz.id` adalah **default build**, bukan satu-satunya alamat. Tujuannya agar orang lain bisa mendeploy `deskmate-server` di VPS masing-masing dan mendistribusikan klien yang sudah menunjuk ke sana — pola yang sama dengan *custom client build* di RustDesk.

Urutan prioritas resolusi alamat server (atas menang):

1. **Env / CLI saat runtime** — `DESKMATE_SERVER` (format `host:port`), untuk dev dan testing.
2. **File config pengguna** — `%APPDATA%\Wekanz\Deskmate\config.toml` (Windows) / `files/config.toml` (Android), bisa juga diubah dari UI Settings → Server.
3. **Default hasil build** — `option_env!("DESKMATE_DEFAULT_SERVER")`, di-bake saat compile. Build resmi menanam `deskmate.wekanz.id`; build lain menanam domain VPS pembuatnya.
4. **Fallback di kode** — `deskmate.wekanz.id` bila build tidak menyetel env tersebut.

Aturan implementasi:

- Alamat server **hanya boleh didefinisikan di satu modul** (`config`), tidak tersebar di kode lain. Tidak ada string `deskmate.wekanz.id` di luar modul itu dan file build.
- Konfigurasi server selalu **berpasangan**: `host`, `rendezvous_port` (default 21116), `relay_port` (default 21117), `server_pubkey`.
- **`server_pubkey` wajib di-pin dan diverifikasi saat handshake.** Tanpa pinning, DNS hijack = MITM. Klien menolak handshake bila kunci server tidak cocok, dan menampilkan peringatan eksplisit.
- Remotely-configurable dari server tidak diizinkan (tidak ada "server bilang pindah ke X") — alamat hanya dari sumber lokal, agar server yang disusupi tidak bisa mengalihkan klien.
- Untuk build custom, sediakan satu perintah: `cargo build --release --features custom-server` dengan `DESKMATE_DEFAULT_SERVER` / `DESKMATE_DEFAULT_SERVER_PUBKEY` diset.

| Pengguna | Pengalaman |
|---|---|
| Kak (build resmi) | default sudah `deskmate.wekanz.id`, nol setup |
| Self-hoster | build dengan env → installer menunjuk VPS mereka; pengguna akhirnya tinggal pakai |
| Siapa pun | timpa lewat config / UI Settings → Server |

## Alternatif yang ditolak

| Alternatif | Alasan ditolak |
|---|---|
| Tanpa server (IP publik langsung + port forward) | Rapuh: butuh port forwarding manual, IP ISP bisa berubah, tidak bisa dipakai dari luar rumah secara andal |
| LAN discovery saja (mDNS) | Hanya jalan di jaringan yang sama; tidak memenuhi G1 |
| Server publik pihak ketiga | Ketergantungan eksternal, tidak ada kendali, dan semua metadata lewat pihak lain |
| Dua service terpisah (rendezvous + relay) seperti hbbs/hbbr | Tidak perlu untuk skala pribadi; menambah beban perawatan |

## Tindak lanjut

- [ ] Daftarkan A record `deskmate.wekanz.id` → `43.129.52.52`
- [ ] Buka UDP 21116, TCP 21116, TCP 21117 di firewall VPS
- [ ] Tulis `deskmate-server` sebagai crate di workspace yang sama, mulai Fase 1
- [ ] Unit systemd `deskmate-server.service` + `Restart=always`
- [ ] Modul `config` di core: resolusi env → config.toml → default build (`DESKMATE_DEFAULT_SERVER`) → fallback; `server_pubkey` di-pin
