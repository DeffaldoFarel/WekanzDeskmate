import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'src/display_menu.dart';
import 'src/h264_decoder.dart';
import 'src/host_history.dart';
import 'src/key_input.dart';
import 'src/logbox.dart';
import 'src/remote_surface.dart';
import 'src/trackpad_surface.dart';
import 'src/remote_video.dart';
import 'src/rust/api.dart';
import 'src/rust/frb_generated.dart';
import 'src/wk/scale.dart';
import 'src/wk/theme.dart';
import 'src/wk/widgets.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const DeskmateApp());
}

const _storage = MethodChannel('deskmate/storage');

/// App version shown in the bottom status bar (`v1.0.0`). Kept in sync with
/// `pubspec.yaml` `version:` and the Rust workspace version.
const _appVersion = '1.0.0';

/// F2-4: satu state machine kecil supaya status sesi tidak pernah "setengah
/// jalan" (mis. tombol masih "Connect" padahal viewer sudah hidup).
/// F2-8 menambah `reconnecting` untuk auto-reconnect setelah putus jaringan.
enum SessionState { idle, connecting, connected, reconnecting }

class DeskmateApp extends StatelessWidget {
  const DeskmateApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Wekanz Deskmate',
      theme: buildWkTheme(Brightness.light),
      darkTheme: buildWkTheme(Brightness.dark),
      themeMode: ThemeMode.system,
      debugShowCheckedModeBanner: false,
      // Phones get the design system at mobile density (WkScale).
      builder: (context, child) => WkScaled(
        factor: Platform.isAndroid ? WkScale.mobile : 1,
        child: child ?? const SizedBox.shrink(),
      ),
      home: const ConnectPage(),
    );
  }
}

class ConnectPage extends StatefulWidget {
  const ConnectPage({super.key});

  @override
  State<ConnectPage> createState() => _ConnectPageState();
}

class _ConnectPageState extends State<ConnectPage> {
  final _id = TextEditingController();
  final _password = TextEditingController();

  /// V-10: ID host yang pernah dipakai (history.txt).
  HostHistory _history = HostHistory();

  String _dir = '';

  /// The device identity seed (64 hex), unwrapped by the Android Keystore
  /// bridge in memory only — never stored as a plaintext file.
  String _seedHex = '';
  String? _localConfig;
  String _server = 'Loading configuration…';

  /// This phone's own device ID (what the host owner allowlists).
  String _myId = '';
  String _notice = '';
  // Pesan informasi (bukan kesalahan) tampil netral, bukan merah.
  bool _noticeInfo = false;
  SessionState _state = SessionState.idle;
  MobileViewer? _viewer;

  // --- video (F2-3) ---
  Uint8List? _frame;

  // --- H.264 (ADR-0009): MediaCodec into a Texture; MJPEG when unavailable ---
  /// The phone has an AVC decoder (checked once at start).
  bool _h264Supported = false;

  /// The decoder failed in this app run: connect without H.264 from now on.
  bool _h264Broken = false;

  /// The session reconnects only to switch to MJPEG.
  bool _fallingBack = false;
  H264Decoder? _h264;

  /// Codec of the last frame shown (lock screen = JPEG even in H.264).
  int _codec = VideoCodec.jpeg;
  int _videoW = 0;
  int _videoH = 0;
  DateTime? _connectedAt;
  int? _firstFrameMs;

  // --- kualitas sesi (F2-4): dihitung dari delta stats viewer ---
  double _fps = 0;
  double _mbps = 0;
  int? _rttMs;
  int _sampleFrames = 0;
  int _sampleBytes = 0;
  DateTime _sampleAt = DateTime.now();
  bool _showQuality = true;

  // --- keyboard (F2-6) ---
  bool _showKeyBar = true;
  final _kbd = TextEditingController();
  final _kbdFocus = FocusNode();
  String _kbdText = '';
  int _mods = 0;

  // --- input mode (F2-7) ---
  bool _trackpad = false;
  bool _viewOnly = false;

  // --- stream resolution (F2-12): 0 = native, else longest edge in pixels ---
  // 1280×720 default: a 2K stream saturates a typical uplink and RTT climbs
  // past 1 s (bufferbloat), so a phone session starts at 720p unless Kak
  // picks "Asli" — the choice is stored in max_edge.txt.
  int _maxEdge = 1280;

  // --- displays (V-13) ---
  List<MobileDisplay> _displays = const [];
  int _currentDisplay = 0;

  /// The user's pick, applied again after a reconnect.
  int _wantedDisplay = 0;

  // --- auto-reconnect (F2-8) ---
  bool _manualDisconnect = false;

  /// Drop the decoder (and its texture) of the previous session.
  void _resetVideo() {
    _h264?.dispose();
    _h264 = null;
    _codec = VideoCodec.jpeg;
  }

  H264Decoder _decoderFor(MobileViewer viewer) {
    final decoder = H264Decoder(
      onFailure: (reason) => _onDecoderFailure(viewer, reason),
      onKeyframeNeeded: () =>
          unawaited(viewer.requestKeyframe().catchError((Object _) {})),
    );
    decoder.addListener(() {
      if (decoder.rendered) _onFrameDecoded(0);
    });
    return decoder;
  }

  /// ADR-0009: the phone cannot decode the stream after all — reconnect
  /// without the H.264 cap and stay on MJPEG for the rest of this app run.
  void _onDecoderFailure(MobileViewer viewer, String reason) {
    if (_h264Broken || _viewer != viewer) return;
    _h264Broken = true;
    _fallingBack = true;
    _viewer = null; // the pump stops and reconnects
    unawaited(viewer.close().catchError((Object _) {}));
    if (!mounted) return;
    setState(() {
      _resetVideo();
      _frame = null;
      _state = SessionState.reconnecting;
      _noticeInfo = true;
      _notice = 'Video decoder failed — switching to MJPEG…';
    });
  }

  void _onFrameDecoded(int decodeMs) {
    if (_firstFrameMs != null || _connectedAt == null) return;
    _firstFrameMs = DateTime.now().difference(_connectedAt!).inMilliseconds;
    if (!mounted) return;
    setState(() {});
  }

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    final viewer = _viewer;
    _viewer = null;
    if (viewer != null) unawaited(viewer.close());
    _h264?.dispose();
    _restoreSystemUi();
    _id.dispose();
    _password.dispose();
    _kbd.dispose();
    _kbdFocus.dispose();
    super.dispose();
  }

  /// Tap on a special/modifier-combo key: with sticky modifiers active it is
  /// sent as a one-shot chord (Ctrl+C), otherwise as press + release.
  void _sendKeyTap(int usage) {
    final viewer = _viewer;
    if (viewer == null || _viewOnly) return;
    final mods = _mods;
    if (mods != 0) {
      setState(() => _mods = 0);
      unawaited(
        viewer
            .sendCombo(hidUsage: usage, modifiers: mods)
            .catchError((Object _) {}),
      );
      return;
    }
    unawaited(
      viewer
          .sendKey(hidUsage: usage, modifiers: 0, down: true)
          .then(
            (_) => viewer.sendKey(hidUsage: usage, modifiers: 0, down: false),
          )
          .catchError((Object _) {}),
    );
  }

  /// Soft-keyboard buffer changed → forward characters/backspaces to the host.
  void _onKbdChanged(String value) {
    final events = diffTypedText(_kbdText, value);
    _kbdText = value;
    final viewer = _viewer;
    if (viewer == null || events.isEmpty || _viewOnly) return;
    final buffer = StringBuffer();
    void flush() {
      if (buffer.isEmpty) return;
      final text = buffer.toString();
      buffer.clear();
      unawaited(
        viewer.sendText(text: text, enter: false).catchError((Object _) {}),
      );
    }

    for (final ch in events) {
      if (ch == kBackspace) {
        flush();
        _sendKeyTap(KeyUsage.backspace);
      } else if (ch == '\n' || ch == '\r') {
        flush();
        _sendKeyTap(KeyUsage.enter);
      } else if (_mods != 0) {
        flush();
        final usage = hidUsageForChar(ch);
        if (usage != null) _sendKeyTap(usage);
      } else {
        buffer.write(ch);
      }
    }
    flush();
    if (_kbdText.length > 64) {
      _kbd.value = TextEditingValue.empty;
      _kbdText = '';
    }
  }

  /// F2-5 (V-12): the session may be watched in landscape and without the
  /// system bars; both are restored as soon as the session ends.
  void _enterSessionUi() {
    unawaited(
      SystemChrome.setPreferredOrientations([
        DeviceOrientation.portraitUp,
        DeviceOrientation.landscapeLeft,
        DeviceOrientation.landscapeRight,
      ]),
    );
    unawaited(
      SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky),
    );
  }

  void _restoreSystemUi() {
    unawaited(
      SystemChrome.setPreferredOrientations([DeviceOrientation.portraitUp]),
    );
    unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
  }

  void _sendMove(int nx, int ny) {
    final viewer = _viewer;
    if (viewer == null || _viewOnly) return;
    unawaited(viewer.sendMove(nx: nx, ny: ny).catchError((Object _) {}));
  }

  /// Button events are chained: a tap sends press and release back to back,
  /// and two independent async calls are not guaranteed to reach the host in
  /// that order (a release before its press leaves the button stuck down).
  Future<void> _buttonChain = Future<void>.value();

  void _sendButton(bool down) {
    final viewer = _viewer;
    if (viewer == null || _viewOnly) return;
    _buttonChain = _buttonChain
        .then((_) => viewer.sendButton(down: down))
        .catchError((Object _) {});
  }

  void _sendMoveRel(int dx, int dy) {
    final viewer = _viewer;
    if (viewer == null || _viewOnly) return;
    unawaited(viewer.sendMoveRel(dx: dx, dy: dy).catchError((Object _) {}));
  }

  void _sendScroll(int vertical) {
    final viewer = _viewer;
    if (viewer == null || _viewOnly) return;
    unawaited(
      viewer
          .sendScroll(vertical: vertical, horizontal: 0)
          .catchError((Object _) {}),
    );
  }

  Future<void> _load() async {
    try {
      final dir = await _storage.invokeMethod<String>('filesDir');
      if (dir == null) {
        throw StateError('filesDir is unavailable');
      }
      _dir = dir;
      final configFile = File('$_dir/config.toml');
      if (await configFile.exists()) {
        _localConfig = await configFile.readAsString();
      }
      final historyFile = File('$_dir/history.txt');
      final loaded = await historyFile.exists()
          ? HostHistory.parse(await historyFile.readAsString())
          : HostHistory();
      if (loaded.isEmpty) {
        // Migrasi dari versi sebelum riwayat: hanya satu ID terakhir.
        final legacy = File('$_dir/last_host.txt');
        if (await legacy.exists()) {
          loaded.add((await legacy.readAsString()).trim());
        }
      }
      final lastHost = loaded.latest ?? '';
      final edgeFile = File('$_dir/max_edge.txt');
      final edge = int.tryParse(
        await edgeFile.exists() ? (await edgeFile.readAsString()).trim() : '',
      );
      String myId = '';
      try {
        _seedHex = await _storage.invokeMethod<String>('identitySeed') ?? '';
        if (_seedHex.isNotEmpty) {
          myId = await deviceIdFromSeed(seedHex: _seedHex);
        }
      } catch (_) {
        // Shown as unavailable; connecting still works.
      }
      _h264Supported = Platform.isAndroid && await H264Decoder.supported();
      final cfg = await resolveServerConfig(localConfigToml: _localConfig);
      if (!mounted) return;
      setState(() {
        _server =
            '${cfg.host}  •  rendezvous ${cfg.rendezvousPort}  •  relay ${cfg.relayPort}';
        _myId = myId;
        _history = loaded;
        if (RegExp(r'^\d{9}$').hasMatch(lastHost)) {
          _id.text = lastHost;
        }
        if (edge != null && edge >= 0) {
          _maxEdge = edge;
        }
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _server = 'Configuration failed: $e');
    }
  }

  /// Catat [id] sebagai yang terbaru (V-10) dan simpan ke history.txt.
  Future<void> _rememberHost(String id) async {
    if (mounted) setState(() => _history.add(id));
    await _saveHistory();
  }

  void _forgetHost(String id) {
    setState(() => _history.remove(id));
    unawaited(_saveHistory());
  }

  Future<void> _saveHistory() async {
    if (_dir.isEmpty) return;
    try {
      await File('$_dir/history.txt').writeAsString(_history.serialize());
    } catch (_) {
      // Riwayat itu kenyamanan, bukan syarat sesi.
    }
  }

  Future<void> _connect() async {
    final id = _id.text.trim();
    if (!RegExp(r'^\d{9}$').hasMatch(id)) {
      setState(() {
        _noticeInfo = false;
        _notice = 'Host ID must be exactly 9 digits.';
      });
      return;
    }
    if (_password.text.isEmpty) {
      setState(() {
        _noticeInfo = false;
        _notice = 'Enter the host password.';
      });
      return;
    }
    setState(() {
      _state = SessionState.connecting;
      _manualDisconnect = false;
      _displays = const [];
      _wantedDisplay = 0;
      _notice = '';
      _frame = null;
      _firstFrameMs = null;
      _fps = 0;
      _mbps = 0;
      _rttMs = null;
    });
    try {
      final viewer = await connectViewerWithSeed(
        seedHex: _seedHex,
        hostId: id,
        password: _password.text,
        localConfigToml: _localConfig,
        h264: _h264Supported && !_h264Broken,
      );
      final size = await viewer.displaySize();
      unawaited(_rememberHost(id));
      if (!mounted) {
        await viewer.close();
        return;
      }
      setState(() {
        _resetVideo();
        _viewer = viewer;
        _videoW = size.$1;
        _videoH = size.$2;
        _connectedAt = DateTime.now();
        _sampleAt = DateTime.now();
        _sampleFrames = 0;
        _sampleBytes = 0;
        _state = SessionState.connected;
        _notice = '';
        _viewOnly =
            false; // fresh host session starts with input allowed (V-11)
      });
      _enterSessionUi();
      unawaited(_pump(viewer));
      _applyResolution(viewer);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _state = SessionState.idle;
        _noticeInfo = false;
        _notice = _humanError(e);
      });
    }
  }

  void _selectDisplay(int index) {
    _wantedDisplay = index;
    final viewer = _viewer;
    if (viewer == null) return;
    unawaited(viewer.selectDisplay(index: index).catchError((Object _) {}));
  }

  Future<void> _pump(MobileViewer viewer) async {
    var listed = false;
    while (_viewer == viewer) {
      try {
        await viewer.tick();
        final frame = await viewer.nextFrame(waitMs: 50);
        final s = await viewer.stats();
        if (!mounted) return;
        if (_viewer != viewer) break;
        final now = DateTime.now();
        final dtMs = now.difference(_sampleAt).inMilliseconds;
        final sampled = dtMs >= 500;
        if (sampled) {
          _fps = (s.frames - _sampleFrames) * 1000 / dtMs;
          _mbps = (s.bytes - _sampleBytes) * 8 / dtMs / 1000;
          _rttMs = s.rttLastMs?.round();
          _sampleFrames = s.frames;
          _sampleBytes = s.bytes;
          _sampleAt = now;
        }
        if (!listed && s.displays.isNotEmpty) {
          listed = true;
          if (_wantedDisplay != s.currentDisplay &&
              _wantedDisplay < s.displays.length) {
            _selectDisplay(_wantedDisplay);
          }
        }
        setState(() {
          _displays = s.displays;
          _currentDisplay = s.currentDisplay;
          if (frame != null) {
            if (frame.width != _videoW || frame.height != _videoH) {
              // F2-12: the host rescaled the stream after VIDEO_OPTIONS.
              _videoW = frame.width;
              _videoH = frame.height;
            }
            if (frame.codec == VideoCodec.h264) {
              // Every access unit goes to the decoder, in order.
              (_h264 ??= _decoderFor(viewer)).feed(
                data: frame.data,
                width: frame.width,
                height: frame.height,
                tsUs: frame.tsUs,
                keyframe: frame.keyframe,
              );
            } else {
              _frame = frame.data;
            }
            _codec = frame.codec;
          }
        });
      } catch (e) {
        if (!mounted) return;
        // A session given up on purpose (decoder fallback) ends here.
        if (_viewer != viewer) break;
        if (_manualDisconnect) {
          setState(() {
            _viewer = null;
            _state = SessionState.idle;
          });
          break;
        }
        // F2-8 (V-9): unexpected drop → auto-reconnect with backoff.
        setState(() {
          _viewer = null;
          _state = SessionState.reconnecting;
          _noticeInfo = true;
          _notice = 'Connection lost — reconnecting…';
        });
        break;
      }
    }
    if (mounted && _state == SessionState.reconnecting && !_manualDisconnect) {
      unawaited(_autoReconnect());
    }
  }

  /// F2-8: three attempts with growing backoff (3 s, 10 s, 25 s). The last
  /// window is long enough for the host to notice the dropped session and
  /// stop answering `busy` (V-9).
  static const _reconnectDelays = [3, 10, 25];

  Future<void> _autoReconnect() async {
    final id = _id.text.trim();
    final password = _password.text;
    for (var i = 0; i < _reconnectDelays.length; i++) {
      final attempt = i + 1;
      // Switching to MJPEG needs no backoff: the host got our BYE.
      final delay = i == 0 && _fallingBack ? 1 : _reconnectDelays[i];
      _fallingBack = false;
      await Future<void>.delayed(Duration(seconds: delay));
      if (!mounted || _manualDisconnect) return;
      setState(() {
        _noticeInfo = true;
        _notice = 'Reconnecting ($attempt/3)…';
      });
      try {
        final viewer = await connectViewerWithSeed(
          seedHex: _seedHex,
          hostId: id,
          password: password,
          localConfigToml: _localConfig,
          h264: _h264Supported && !_h264Broken,
        );
        final size = await viewer.displaySize();
        if (!mounted || _manualDisconnect) {
          await viewer.close();
          return;
        }
        setState(() {
          _resetVideo();
          _viewer = viewer;
          _videoW = size.$1;
          _videoH = size.$2;
          _connectedAt = DateTime.now();
          _sampleAt = DateTime.now();
          _sampleFrames = 0;
          _sampleBytes = 0;
          _state = SessionState.connected;
          _notice = '';
          _viewOnly = false;
        });
        _enterSessionUi();
        unawaited(_pump(viewer));
        _applyResolution(viewer);
        return;
      } catch (e) {
        if (!mounted) return;
        if (attempt == 3) {
          setState(() {
            _state = SessionState.idle;
            _noticeInfo = false;
            _notice = 'Reconnect failed — ${_humanError(e)}';
          });
          _restoreSystemUi();
        }
      }
    }
  }

  /// F2-12: kirim pilihan resolusi ke host (sesi baru selalu mulai native).
  void _applyResolution(MobileViewer viewer) {
    if (_maxEdge == 0) return;
    unawaited(
      viewer
          .setVideoOptions(maxEdge: _maxEdge, quality: 0)
          .catchError((Object _) {}),
    );
  }

  /// Pilih resolusi stream: 0 = asli, atau sisi terpanjang dalam piksel.
  void _setResolution(int edge) {
    setState(() => _maxEdge = edge);
    final viewer = _viewer;
    if (viewer != null) {
      _applyResolution(viewer);
    }
    if (_dir.isNotEmpty) {
      final file = File('$_dir/max_edge.txt');
      unawaited(() async {
        try {
          await file.writeAsString(edge.toString());
        } catch (_) {
          // Menyimpan pilihan bukan syarat sesi.
        }
      }());
    }
  }

  Future<void> _disconnect() async {
    _manualDisconnect = true;
    final viewer = _viewer;
    _viewer = null;
    if (viewer != null) {
      try {
        await viewer.close();
      } catch (_) {}
    }
    if (!mounted) return;
    _restoreSystemUi();
    setState(() {
      _state = SessionState.idle;
      _noticeInfo = true;
      _notice = 'Session closed.';
      _frame = null;
      _resetVideo();
      _fps = 0;
      _mbps = 0;
      _rttMs = null;
    });
  }

  /// Error Rust diterjemahkan ke kalimat yang bisa ditindaklanjuti.
  String _humanError(Object e) {
    final text = e.toString();
    final lower = text.toLowerCase();
    if (lower.contains('offline')) {
      return 'The host is offline. Make sure the PC is on and Wekanz Deskmate is running.';
    }
    if (lower.contains('password') ||
        lower.contains('auth') ||
        lower.contains('denied')) {
      return 'The host refused the connection. Check the password, and that this device is allowed on the host.';
    }
    if (lower.contains('timeout') || lower.contains('timed out')) {
      return 'The server did not respond (timeout). Check your internet connection.';
    }
    if (lower.contains('busy')) {
      return 'The host is in another session. Wait a moment and try again.';
    }
    if (lower.contains('refused') || lower.contains('connection reset')) {
      return 'The server refused the connection. Try again shortly.';
    }
    return 'Could not connect: $text';
  }

  String get _stateLabel => switch (_state) {
    SessionState.idle => 'ready',
    SessionState.connecting => 'connecting…',
    SessionState.connected => 'connected',
    SessionState.reconnecting => 'reconnecting…',
  };
  @override
  Widget build(BuildContext context) {
    final connected = _state == SessionState.connected;
    final title = connected && _displays.length > 1 ? '' : 'Wekanz Deskmate';
    return Scaffold(
      appBar: AppBar(
        title: title.isEmpty ? null : Text(title),
        actions: [
          if (connected) ...[
            WkButton(
              tooltip: _trackpad ? 'Direct touch mode' : 'Mode trackpad',
              icon: _trackpad ? Icons.touch_app_outlined : Icons.mouse_outlined,
              size: WkButtonSize.icon,
              variant: WkButtonVariant.ghost,
              onPressed: () => setState(() => _trackpad = !_trackpad),
            ),
            WkButton(
              tooltip: _viewOnly ? 'Turn off view-only mode' : 'View-only mode',
              icon: _viewOnly
                  ? Icons.visibility_off_outlined
                  : Icons.visibility_outlined,
              size: WkButtonSize.icon,
              variant: WkButtonVariant.ghost,
              onPressed: () {
                final next = !_viewOnly;
                setState(() => _viewOnly = next);
                // V-11: the host is told too, so it refuses input injection
                // even if a stray input message arrives.
                final viewer = _viewer;
                if (viewer != null) {
                  unawaited(
                    viewer
                        .sendViewOnly(enabled: next)
                        .catchError((Object _) {}),
                  );
                }
              },
            ),
            WkButton(
              tooltip: _showKeyBar
                  ? 'Hide keyboard buttons'
                  : 'Show keyboard buttons',
              icon: _showKeyBar
                  ? Icons.keyboard_hide_outlined
                  : Icons.keyboard_outlined,
              size: WkButtonSize.icon,
              variant: WkButtonVariant.ghost,
              onPressed: () => setState(() => _showKeyBar = !_showKeyBar),
            ),
            WkButton(
              tooltip: _showQuality
                  ? 'Hide quality stats'
                  : 'Show quality stats',
              icon: _showQuality ? Icons.speed_outlined : Icons.speed,
              size: WkButtonSize.icon,
              variant: WkButtonVariant.ghost,
              onPressed: () => setState(() => _showQuality = !_showQuality),
            ),
            if (_displays.length > 1)
              DisplayMenu(
                displays: _displays,
                current: _currentDisplay,
                onSelected: _selectDisplay,
              ),
            PopupMenuButton<int>(
              tooltip: 'Stream resolution',
              icon: const Icon(Icons.aspect_ratio),
              initialValue: _maxEdge,
              onSelected: _setResolution,
              itemBuilder: (context) => const [
                PopupMenuItem(
                  value: 0,
                  child: Text('Native (screen resolution)'),
                ),
                PopupMenuItem(value: 1920, child: Text('1920 × 1080')),
                PopupMenuItem(value: 1280, child: Text('1280 × 720')),
                PopupMenuItem(value: 854, child: Text('854 × 480')),
              ],
            ),
            WkButton(
              tooltip: 'Disconnect',
              icon: Icons.link_off,
              size: WkButtonSize.icon,
              variant: WkButtonVariant.ghost,
              onPressed: _disconnect,
            ),
            const SizedBox(width: 4),
          ],
        ],
      ),
      body: connected ? _sessionView(context) : _connectView(context),
    );
  }

  Widget _connectView(BuildContext context) {
    final c = WkColors.of(context);
    final busy =
        _state == SessionState.connecting ||
        _state == SessionState.reconnecting;
    final serverLine = _server.replaceAll('  •  ', ' · ');
    return SafeArea(
      top: false,
      child: Column(
        children: [
          Expanded(
            child: ListView(
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 24),
              children: [
                Text(serverLine, style: WkText.monoCaption(c)),
                if (_myId.isNotEmpty) ...[
                  const SizedBox(height: 16),
                  WkCard(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        const WkSectionLabel('This device'),
                        const SizedBox(height: 4),
                        Row(
                          children: [
                            Expanded(
                              child: Text(
                                groupHostId(_myId),
                                style: WkText.body(c).copyWith(
                                  fontSize: 22,
                                  height: 1.4,
                                  fontWeight: FontWeight.w500,
                                  letterSpacing: 0.5,
                                ),
                              ),
                            ),
                            WkButton(
                              label: 'Copy',
                              icon: Icons.copy_outlined,
                              size: WkButtonSize.sm,
                              variant: WkButtonVariant.outline,
                              onPressed: () async {
                                await Clipboard.setData(
                                  ClipboardData(text: _myId),
                                );
                                if (!context.mounted) return;
                                ScaffoldMessenger.of(context).showSnackBar(
                                  const SnackBar(
                                    content: Text('Device ID copied'),
                                  ),
                                );
                              },
                            ),
                          ],
                        ),
                        const SizedBox(height: 4),
                        Text(
                          'Give this ID to the host owner to allow this phone.',
                          style: WkText.label(
                            c,
                            color: c.mutedForeground,
                          ).copyWith(fontWeight: FontWeight.w400),
                        ),
                      ],
                    ),
                  ),
                ],
                const SizedBox(height: 24),
                WkInput(
                  controller: _id,
                  label: 'Host ID (9 digits)',
                  hintText: '000 000 000',
                  helper: 'Shown in the Windows host app',
                  keyboardType: TextInputType.number,
                  maxLength: 9,
                  showCounter: true,
                  invalid: !_noticeInfo && _notice.startsWith('Host ID'),
                  onSubmitted: (_) => _connect(),
                ),
                const SizedBox(height: 16),
                WkInput(
                  controller: _password,
                  label: 'Password',
                  helper: 'Set in the Windows host app',
                  obscure: true,
                  invalid: !_noticeInfo && _notice.startsWith('Enter the host'),
                  onSubmitted: (_) => _connect(),
                ),
                const SizedBox(height: 24),
                WkButton(
                  label: _state == SessionState.connecting
                      ? 'Connecting…'
                      : _state == SessionState.reconnecting
                      ? 'Reconnecting…'
                      : 'Connect',
                  icon: _state == SessionState.connecting ? null : Icons.link,
                  expand: true,
                  size: WkButtonSize.lg,
                  onPressed: busy ? null : _connect,
                ),
                if (_notice.isNotEmpty) ...[
                  const SizedBox(height: 16),
                  WkAlert(
                    message: _notice,
                    tone: _noticeInfo ? WkAlertTone.info : WkAlertTone.error,
                  ),
                ],
                const SizedBox(height: 24),
                HostHistoryList(
                  ids: _history.ids,
                  onPick: (id) => setState(() => _id.text = id),
                  onRemove: _forgetHost,
                ),
              ],
            ),
          ),
          WkStatusBar(
            message: 'Status: $_stateLabel',
            tone: switch (_state) {
              SessionState.idle => WkStatusTone.idle,
              SessionState.connecting ||
              SessionState.connected ||
              SessionState.reconnecting => WkStatusTone.active,
            },
            end: _state == SessionState.connected
                ? '${_fps.toStringAsFixed(1)} fps · v$_appVersion'
                : 'v$_appVersion',
          ),
        ],
      ),
    );
  }

  Widget _sessionView(BuildContext context) {
    final waiting = Center(
      child: Text(
        'waiting for first frame…',
        style: WkText.monoCaption(WkColors.dark, color: Colors.white70),
      ),
    );
    final h264 = _h264;
    final video = _codec == VideoCodec.h264 && h264 != null
        ? H264View(decoder: h264, placeholder: waiting)
        : _frame == null
        ? waiting
        : RemoteVideo(
            jpeg: _frame,
            onDecoded: (_, decodeMs) => _onFrameDecoded(decodeMs),
          );
    return Column(
      children: [
        Expanded(
          child: ColoredBox(
            color: Colors.black,
            child: Stack(
              children: [
                Positioned.fill(
                  child: _trackpad
                      ? TrackpadSurface(
                          // Zoom and pan belong to one display.
                          key: ValueKey(_currentDisplay),
                          hostWidth: _videoW,
                          hostHeight: _videoH,
                          onMoveRel: _sendMoveRel,
                          onMove: _sendMove,
                          onButton: _sendButton,
                          onScroll: _sendScroll,
                          child: video,
                        )
                      : RemoteSurface(
                          // Zoom and pan belong to one display.
                          key: ValueKey(_currentDisplay),
                          hostWidth: _videoW,
                          hostHeight: _videoH,
                          onMove: _sendMove,
                          onButton: _sendButton,
                          child: video,
                        ),
                ),
                // Hidden input buffer: the soft keyboard types here and the
                // text diff is forwarded to the host (F2-6).
                Positioned(
                  left: -600,
                  top: 0,
                  child: SizedBox(
                    width: 240,
                    height: 44,
                    child: TextField(
                      controller: _kbd,
                      focusNode: _kbdFocus,
                      autocorrect: false,
                      enableSuggestions: false,
                      keyboardType: TextInputType.multiline,
                      onChanged: _onKbdChanged,
                      decoration: const InputDecoration.collapsed(hintText: ''),
                    ),
                  ),
                ),
                if (_showQuality)
                  Positioned(
                    left: 10,
                    top: 10,
                    child: IgnorePointer(
                      child: WkLogBox(
                        children: [
                          WkLogLine(
                            '${_fps.toStringAsFixed(1)} fps  •  '
                            '${_mbps.toStringAsFixed(1)} Mbps  •  '
                            '${_rttMs?.toString() ?? '-'} ms  •  '
                            '${_codec == VideoCodec.h264 ? 'H.264' : 'MJPEG'}',
                          ),
                        ],
                      ),
                    ),
                  ),
                Positioned(
                  left: 10,
                  right: 10,
                  bottom: 10,
                  child: IgnorePointer(
                    child: WkLogBox(
                      children: [
                        WkLogLine(
                          'host ${_id.text.trim()} · $_stateLabel'
                          '${_videoW > 0 ? ' · $_videoW×$_videoH' : ''}'
                          '${_trackpad ? ' · trackpad' : ''}'
                          '${_viewOnly ? ' · view-only' : ''}'
                          '${_firstFrameMs == null ? '' : ' · first frame $_firstFrameMs ms'}',
                        ),
                      ],
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
        if (_notice.isNotEmpty)
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 0),
            child: WkAlert(
              message: _notice,
              tone: _noticeInfo ? WkAlertTone.info : WkAlertTone.error,
            ),
          ),
        if (_showKeyBar) _keyBar(context),
      ],
    );
  }

  /// F2-6 toolbar: sticky modifiers (Ctrl/Alt/Shift/Win) + special keys,
  /// drawn with the WK Button component (xs outlines; active modifier =
  /// primary fill).
  Widget _keyBar(BuildContext context) {
    final c = WkColors.of(context);
    Widget modifier(String label, int bit) {
      final on = _mods & bit != 0;
      return Padding(
        padding: const EdgeInsets.only(right: 4),
        child: WkButton(
          label: label,
          size: WkButtonSize.xs,
          variant: on ? WkButtonVariant.primary : WkButtonVariant.outline,
          onPressed: () =>
              setState(() => _mods = on ? _mods & ~bit : _mods | bit),
        ),
      );
    }

    Widget key(String label, int usage) => Padding(
      padding: const EdgeInsets.only(right: 4),
      child: WkButton(
        label: label,
        size: WkButtonSize.xs,
        variant: WkButtonVariant.outline,
        onPressed: () => _sendKeyTap(usage),
      ),
    );

    return Container(
      decoration: BoxDecoration(
        color: c.card,
        border: Border(top: BorderSide(color: c.border, width: 1)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              modifier('Ctrl', KeyMods.ctrl),
              modifier('Alt', KeyMods.alt),
              modifier('Shift', KeyMods.shift),
              modifier('Win', KeyMods.win),
              const Spacer(),
              WkButton(
                tooltip: 'Show keyboard',
                icon: Icons.keyboard_outlined,
                size: WkButtonSize.iconSm,
                variant: WkButtonVariant.ghost,
                onPressed: () => _kbdFocus.requestFocus(),
              ),
            ],
          ),
          const SizedBox(height: 4),
          Row(
            children: [
              key('Esc', KeyUsage.escape),
              key('Tab', KeyUsage.tab),
              key('Del', KeyUsage.delete),
              key('Enter', KeyUsage.enter),
              key('⌫', KeyUsage.backspace),
            ],
          ),
        ],
      ),
    );
  }
}
