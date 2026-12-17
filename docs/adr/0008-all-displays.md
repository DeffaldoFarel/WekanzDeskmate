# ADR-0008 — "Semua layar" dalam satu gambar sebagai entri sintetis di DISPLAY_LIST

- Status: Diterima (2026-12-17)
- Konteks: ADR-0007 memberi viewer pilihan satu layar per waktu. Pemilik meminta
  pilihan tambahan: **semua layar dalam satu gambar**, di samping memilih Display 1
  atau 2. ADR-0007 menolak "semua layar dalam satu gambar" karena terlalu kecil di
  HP dan bandwidth berlipat; pemilik tetap memintanya sebagai opsi, bukan pengganti.
- Keputusan:
  1. **Entri sintetis terakhir di `DISPLAY_LIST`.** Bila host punya ≥ 2 layar nyata,
     daftar yang dikirim `DISPLAY_LIST` ditambah satu entri di urutan terakhir:
     `flags` bit1 menyala (`DisplayEntry::ALL = 2`), `width`/`height`/`x`/`y` =
     persegi panjang gabungan (union) semua layar nyata pada desktop virtual,
     `primary` tidak pernah menyala. Nama perangkatnya di sisi host adalah
     `display::ALL_DISPLAYS` (`"all-displays"`); tidak pernah bentrok dengan nama
     GDI nyata (`\\.\DISPLAY1`). Dengan satu monitor tidak ada entri ini.
  2. **Tanpa pesan atau versi baru.** Pilihan tetap lewat `DISPLAY_SELECT` dengan
     indeks entri sintetis itu. Viewer lama yang tak mengerti bit1 cukup
     mengabaikannya; viewer yang memilihnya adalah viewer baru yang memang
     menampilkan label "All displays".
  3. **Host menggabungkan gambarnya.** Satu `DxgiCapture` per layar nyata pada
     resolusi native, disalin ke buffersebesar union pada offset relatifnya,
     lalu di-scale ke `max_edge` viewer dan di-encode sekali. Ganti ukuran union
     (monitor dicabut/ditambah/digeser) membuka ulang gabungan; monitor dicabut juga
     menghilangkan entri ini dari daftar berikutnya.
  4. **Input memakai area union.** Absolut dipetakan melintasi desktop virtual
     seperti layar non-utama mana pun (ADR-0007 §4/§6); gerak relatif ditahan di
     dalam union. Jadi klik pada gambar gabungan mengenai titik yang sama di
     monitor aslinya.
  5. **Layar kunci tetap layar utama** (ADR-0007 §5) — termasuk bila pilihan viewer
     adalah "semua layar"; setelah unlock pilihan itu kembali otomatis karena
     disimpan sebagai nama `all-displays`.
- Konsekuensi:
  - Positif: satu mekanisme pilihan untuk semua kasus; tak ada `msg_type` baru
    (`ALL_MSG_TYPES` tetap 31); ukuran gabungan mengikuti geometri nyata.
  - Negatif: gambar gabungan lebih besar (cpu encode + bandwidth) dan teks kecil
    pada resolusi phone; itu sebabnya ini opsi, bukan default.
  - Tanpa dependensi baru.
- Alternatif yang ditolak:
  - Mode terpisah dengan pesan baru (`DISPLAY_ALL`) — duplikasi kontrak untuk
    satu indeks tambahan.
  - Menggabung di sisi viewer dari beberapa stream — bandwidth dan sinkronisasi
    frame antar-layar jauh lebih buruk.
