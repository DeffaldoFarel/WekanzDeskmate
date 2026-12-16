# ADR-0006 — Jendela host memakai Wekanz Design System

- **Status:** diterima (U-1, 2026-12-16)
- **Konteks:** jendela host sebelumnya jendela Win32 klasik dengan kontrol
  STATIC/EDIT/BUTTON bawaan (444×321, font sistem, tampilan "mode dev"). Kak
  meminta UI dirapikan dengan **Wekanz Design System**
  (`E:\MyApps\0_Design\Wekanz Design System\...`): shadcn `base-lyra`,
  netral/greyscale, sudut kotak, garis 1px, tanpa bayangan, Inter + Geist Mono.

## Keputusan

1. **Token dari `tokens.css`** dipakai langsung di Win32 GDI (nilai OKLCH
   dikonversi ke sRGB):
   - terang: bg `#ffffff`, fg `#0a0a0a`, card `#ffffff`, primary `#171717`,
     primary-fg `#fafafa`, muted/secondary `#f5f5f5`, muted-fg `#737373`,
     destructive `#e7000b`, border/input `#e5e5e5`, ring `#a1a1a1`
   - gelap: bg `#0a0a0a`, card `#171717`, fg `#fafafa`, primary `#e5e5e5`,
     primary-fg `#171717`, muted `#262626`, muted-fg `#a1a1a1`,
     destructive `#ff6467`, border = fg@10%, input = fg@15%, ring `#737373`
   - komposisi transparan (border kartu = fg@10% di atas card, tint destructive
     10/20%, hover primary 80%) dihitung dengan `blend()`.
2. **Tema mengikuti Windows** (`AppsUseLightTheme`) dan berubah saat
   `WM_SETTINGCHANGE`. Untuk uji, env `DESKMATE_THEME=light|dark` menimpa
   pilihan sistem.
3. **Jendela digambar sendiri** (`WS_POPUP | WS_THICKFRAME`, `WM_NCCALCSIZE`
   mengosongkan non-client area; `WM_NCHITTEST` memberi tepi resize 6px,
   `HTCAPTION` untuk area drag Titlebar, dan tombol jendela 40×36 di kanan).
   Bingkai Windows 11 dibuat tetap kotak (`DWMWA_WINDOW_CORNER_PREFERENCE =
   DWMWCP_DONOTROUND`). Satu-satunya kontrol native adalah **EDIT** tersembunyi
   di dalam bingkai Input (kata sandi, `EM_SETCUEBANNER`).
4. **Komponen yang dipakai:** Titlebar (mark 10×10, nama, seksi "Host", versi
   mono), Stat (label "ID perangkat" + angka 40px medium + tombol Salin
   outline sm), Card (Password, Sesi, Host; `size=sm` spacing 12px, ring
   fg@10%), Button (default = Simpan, outline = Salin/Keluar, destructive =
   Stop Sesi), Input (32px, border 1px, fokus = ring + ring 50%), Checkbox 16px
   (Mulai dengan Windows), Badge (Tersimpan/Siaga = secondary, Aktif = default,
   Belum diatur = destructive), StatusBar 28px (tone idle/active + "Sesi 0/1").
5. **Font**: Inter Regular/Medium/SemiBold + Geist Mono Regular (OFL, dari
   `assets/fonts` Wekanz lain) di-`include_bytes!` ke exe, ditulis ke
   `%APPDATA%\Wekanz\Deskmate\fonts` saat pertama jalan, lalu didaftarkan
   `AddFontResourceExW(..., FR_PRIVATE)`. **Penting:** berat 500/600 memakai
   nama keluarga GDI legacy-nya (`"Inter Medium"`, `"Inter SemiBold"`) dengan
   `FW_NORMAL` — meminta `"Inter"` + `FW_MEDIUM`/`FW_SEMIBOLD` membuat GDI
   memilih glyph yang salah (huruf/angka tampil rusak).
6. **DPI:** `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`; semua ukuran
   logis diskalakan `dpi/96`; `WM_DPICHANGED` membuat ulang font dan mengikuti
   rect yang disarankan Windows.
7. **Perilaku jendela:** tombol ✕ = **sembunyi ke tray** (host remote harus
   tetap melayani); **Keluar** = hentikan host dan keluar. Tray didaftar
   seperti sebelumnya; klik ganda tray atau menjalankan exe lagi
   (`signal_existing_window` → `WM_APP+2`) memunculkan jendela yang sama.
8. **Console:** binari dibangun sebagai `windows_subsystem = "windows"` (kecuali
   build test) sehingga mode GUI tidak memunculkan jendela hitam; mode CLI
   (`--headless`, `--id`, ...) meminjam terminal induk lewat `AttachConsole`.

## Konsekuensi

- Semua state UI (`Ui`) tinggal di `thread_local`; `WM_PAINT` memakai double
  buffer GDI agar tidak berkedip.
- Dialog consent (30 detik) ditata di U-2 (lihat di bawah); sebelumnya masih
  kontrol klasik.
- Screenshot bukti: lihat `docs/test-evidence/u-1-host-ui.txt`.

## Tambahan U-2 (2026-12-16)

- **Dialog consent** memakai token/komponen yang sama (`paint_button` dipakai
  bersama jendela utama): popup tanpa bingkai `WS_EX_TOPMOST`, header 36px
  (bisa diseret), ID peminta 40px berkelompok `123 456 789`, penjelasan,
  progress bar + hitung mundur ("Ditolak otomatis dalam N dtk"), tombol
  Tolak (outline) dan Terima (default). Tema mengikuti Windows.
- **Keselamatan:** tidak ada pintasan keyboard untuk *Terima* (dialog merebut
  foreground; Enter yang ditujukan ke jendela lain tidak boleh menyerahkan
  kendali). Esc, tombol tutup, dan habis waktu = tolak (H-4).
- **Menu klik kanan tray:** status (ID + Siaga/Sedang dikendalikan), Buka
  jendela, Stop sesi (aktif hanya saat ada sesi), Keluar. Memakai menu popup
  native Windows (bukan digambar sendiri), model teks/aturannya ada di
  `prompts.rs` dan diuji unit.
