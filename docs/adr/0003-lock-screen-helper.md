# ADR-0003 — Helper lock screen (SYSTEM) tanpa service SCM

- **Status:** Diterima
- **Tanggal:** 16 Desember 2026
- **Konteks:** F1-14b, PRD H-11, `docs/tasks/phase-1.md`
- **Menggantikan rencana awal:** crate terpisah `deskmate-helper` + Windows service (baris F1-14b versi rencana)

## Konteks

Saat Windows terkunci (Win+L), desktop aktif pindah ke **Winlogon (secure desktop)**. Proses host yang berjalan sebagai user biasa (integritas medium) tidak bisa DXGI-capture desktop itu dan `SendInput`-nya tidak sampai ke sana. Uji nyata 2026-12-16 di Windows 11: capture lokal mengembalikan `AccessLost` begitu layar terkunci.

Tujuan F1-14b: viewer tetap melihat layar kunci dan bisa mengirim input (ketikan password Windows) ke secure desktop — tanpa mengorbankan aturan repo (server buta isi, password tidak masuk log, `unsafe` ber-`// SAFETY:`).

## Keputusan

### 1. Tidak ada service SCM terpisah; helper = binary host yang sama, dijalankan ulang sebagai SYSTEM

- Host ter-elevasi men-spawn dirinya sendiri (`--helper-serve <port> <token-hex>`) sebagai **LocalSystem**.
- **Token SYSTEM diambil dari `winlogon.exe` sesi konsol aktif**, bukan `lsass.exe`:
  - `lsass.exe` adalah protected process di Windows 11 modern; `OpenProcess(lsass)` ditolak `Access is denied` bahkan untuk admin ter-elevasi.
  - `winlogon.exe` berjalan sebagai SYSTEM di tiap sesi interaktif dan pemilik desktop Winlogon.
  - Kandidat winlogon disaring lewat session id token-nya (`GetTokenInformation(TokenSessionId)`), karena `PROCESSENTRY32W` di crate `windows 0.101` tidak punya field session.
  - Token sumber dibuka dengan akses **minimal** `TOKEN_DUPLICATE | TOKEN_QUERY`; akses tulis (`TOKEN_ADJUST_SESSIONID`, …) ke token winlogon ditolak `0x80070005`. Hak yang dibutuhkan baru diminta pada salinan (`DuplicateTokenEx` + `TOKEN_ALL_ACCESS`).
  - **`SetTokenInformation(TokenSessionId)` tidak dipakai**: butuh `SeTcbPrivilege` yang tidak dipegang admin ter-elevasi (`0x80070522`). Karena winlogon di sesi konsol memang sudah bawa session id yang benar, duplikatnya tinggal diverifikasi.
  - Duplikat diverifikasi milik `NT AUTHORITY\SYSTEM` (`TokenUser` + `LookupAccountSidW`) sebelum dipakai — fail closed.
- Proses dibuat dengan **`CreateProcessWithTokenW`** (`LOGON_WITH_PROFILE`), bukan `CreateProcessAsUserW`:
  - `CreateProcessAsUserW` butuh `SeAssignPrimaryTokenPrivilege`, yang secara default hanya dipegang akun service — admin ter-elevasi tidak punya; gagal `privilege is not held`.
  - `CreateProcessWithTokenW` butuh `SeImpersonatePrivilege` (dipegang admin) — di-enable lewat `AdjustTokenPrivileges`.
  - `DETACHED_PROCESS` ditolak sebagai `ERROR_INVALID_PARAMETER (0x80070057)`; jendela helper disembunyikan lewat `STARTF_USESHOWWINDOW` + `wShowWindow = SW_HIDE` dengan `CREATE_NO_WINDOW`.
- Setelah proses dibuat, helper diverifikasi ulang: pemilik token harus SYSTEM dan `QueryFullProcessImageNameW` harus sama dengan exe host.

### 2. Kanal lokal: TCP loopback + token per spawn

- Listener **hanya `127.0.0.1`** port ephemeral; tidak pernah di-bind ke non-loopback.
- Token: 16 byte acak per spawn, diteruskan di command line helper (`--helper-serve <port> <hex>`), hanya terlihat admin lokal; **tidak pernah di-log**.
- Wire format (baris LF): `AUTH <32 hex>` → `OK` / `ERR <msg>`; lalu perintah JSON per baris: `{"type":"frame"}` → `FRAME <seq> <hex jpeg>` | `TIMEOUT` | `ERR`, `{"type":"input","events":[…]}` → `OK|ERR`, `{"type":"quit"}`.
- **Satu klien per proses helper**: setelah koneksi host putus, helper langsung keluar (`serve` return) — mencegah proses SYSTEM yatim menumpuk tiap siklus lock/unlock.

### 3. Capture secure desktop: `OpenInputDesktop` + `SetThreadDesktop` + DXGI yang persisten

- Helper memindahkan thread-nya ke input desktop (`OpenInputDesktop` + `SetThreadDesktop`) lalu membuka `DxgiCapture` biasa (dibungkus `LockCapture`).
- **Satu `LockCapture` dipertahankan per koneksi** (`LockFrameSource`), dibuka ulang hanya bila error. Duplikasi DXGI yang baru dibuat hanya melaporkan *perubahan* setelah dibuat; membuat capture baru tiap frame request (versi pertama) hanya sempat memberi 2 frame saat animasi lock lalu `Timeout` selamanya di layar statis.
- Input ke secure desktop memakai `SendInput` di desktop input (`send_events_on_desktop`), lewat event yang sudah diterjemahkan host (`InjectedEvent`).

### 4. Pemilihan capture/input di host

- `HybridCapture` / `HybridInput` di `deskmate-host/src/capture.rs`: pakai capture lokal (DXGI) saat layar terbuka; ketika capture lokal gagal (`AccessLost` dll.), panggil bridge helper (spawn-on-demand + backoff `failed_until`). Bila helper gagal/error, kembali ke capture lokal.
- Host yang tidak elevated tetap berjalan normal untuk sesi unlocked; spawn helper gagal dengan log `lock-screen helper spawn failed: …` (WARN), tidak fatal.

## Konsekuensi

- **Host harus elevated** agar helper bisa di-spawn; tanpa itu sesi unlocked tetap jalan, lock screen tidak.
- Tidak ada artefak instalasi tambahan: helper adalah mode internal `deskmate-host.exe`, bukan aplikasi keempat.
- Log helper (debug) tidak tersedia di produksi: helper tidak punya console dan `CreateProcessWithTokenW` + `LOGON_WITH_PROFILE` tidak mewarisi environment pemanggil. Kegagalan helper terlihat dari log host (`lock-screen helper spawn failed: …`) atau log debug host saat helper frame gagal.
- Uji Win+L nyata (2026-12-16): setelah `LockWorkStation`, helper SYSTEM berhasil di-spawn, `LockCapture` persisten mengalirkan frame lock screen (89 `frame ok` pada run debug, 244–267 KB/frame), viewer menerima hingga 16.9 fps saat terkunci, dan frame tersimpan memperlihatkan lock screen Windows 11 (jam 01:35, Wednesday 16 December, widget). Prompt UAC juga ikut tertangkap (berada di secure desktop yang sama).
- Uji input ke layar kunci (2026-12-16): dilakukan pemilik dari HP dan dilaporkan berhasil; host.log: 1358 lalu 523 event mouse, 0 gagal. Sebelumnya input ke Winlogon selalu ditolak (error 5) karena desktop dibuka tanpa `DESKTOP_JOURNALPLAYBACK`. Password Windows tidak pernah diberikan ke assistant.
