# U-1 — Jendela host memakai Wekanz Design System

**Status: selesai (2026-12-16).** ADR: `docs/adr/0006-host-ui-design-system.md`.

- [x] Token `tokens.css` (terang + gelap) dipetakan ke sRGB/GDI; tema mengikuti
      Windows (`AppsUseLightTheme`) + override uji `DESKMATE_THEME`.
- [x] Jendela custom-chrome: Titlebar 36px (mark, "Wekanz Deskmate", "Host",
      `v0.1.0`), tombol jendela 36px-nya 40×40 (minimize/maximize/close, close
      merah saat hover), sudut kotak (DWMWCP_DONOTROUND), drag via HTCAPTION.
- [x] Komponen: Stat (ID 9 digit 40px + Salin), Card Password (Input + Simpan +
      badge Tersimpan/Belum diatur + hint error), Card Sesi (badge
      Aktif/Siaga + Stop Sesi), Card Host (Checkbox "Mulai dengan Windows" +
      Keluar), StatusBar (dot tone + pesan + "Sesi 0/1").
- [x] Font Inter + Geist Mono di-bundle (OFL) dan didaftarkan per-proses;
      berat 500/600 memakai nama keluarga GDI "Inter Medium"/"Inter SemiBold".
- [x] DPI per-monitor V2 + `WM_DPICHANGED` (skala, font, posisi EDIT).
- [x] Perilaku: ✕ sembunyi ke tray; Keluar menghentikan host; peluncuran kedua
      exe memunculkan jendela yang sama (WM_APP+2); tray dobel-klik tetap.
- [x] Tanpa jendela konsol di mode GUI (`windows_subsystem`), CLI tetap bisa
      mencetak (AttachConsole).
- [x] `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`,
      `cargo test --workspace` hijau; bukti di
      `docs/test-evidence/u-1-host-ui.txt`.
- [ ] U-2 (berikutnya): dialog consent + (opsional) menu tray kanan.

Catatan bukti: pengujian interaksi memakai `PostMessage` WM_LBUTTONDOWN/UP ke
HWND (klik window-relatif) — alat capture desktop sempat memindahkan/menimkan
jendela saat mengambil gambar sehingga klik tidak dipakai untuk uji.
