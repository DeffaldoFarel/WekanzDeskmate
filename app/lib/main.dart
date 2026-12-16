import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'src/remote_video.dart';
import 'src/rust/api.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const DeskmateApp());
}

const _storage = MethodChannel('deskmate/storage');

class DeskmateApp extends StatelessWidget {
  const DeskmateApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Wekanz Deskmate',
      theme: ThemeData(colorScheme: .fromSeed(seedColor: Colors.teal)),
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

  String _dir = '';
  String? _localConfig;
  String _server = 'memuat konfigurasi…';
  String _status = '';
  bool _busy = false;
  MobileViewer? _viewer;
  String _stats = '';

  // --- video (F2-3) ---
  Uint8List? _frame;
  int _videoW = 0;
  int _videoH = 0;
  DateTime? _connectedAt;
  int? _firstFrameMs;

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
    _id.dispose();
    _password.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    try {
      final dir = await _storage.invokeMethod<String>('filesDir');
      if (dir == null) {
        throw StateError('filesDir tidak tersedia');
      }
      _dir = dir;
      final file = File('$_dir/config.toml');
      if (await file.exists()) {
        _localConfig = await file.readAsString();
      }
      final cfg = await resolveServerConfig(localConfigToml: _localConfig);
      if (!mounted) return;
      setState(() {
        _server =
            '${cfg.host}  •  rendezvous ${cfg.rendezvousPort}  •  relay ${cfg.relayPort}';
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _server = 'konfigurasi gagal: $e');
    }
  }

  Future<void> _connect() async {
    final id = _id.text.trim();
    if (!RegExp(r'^\d{9}$').hasMatch(id)) {
      setState(() => _status = 'ID host harus 9 digit angka');
      return;
    }
    setState(() {
      _busy = true;
      _status = 'menghubungkan…';
    });
    try {
      final viewer = await connectViewer(
        identityPath: '$_dir/identity.key',
        hostId: id,
        password: _password.text,
        localConfigToml: _localConfig,
      );
      final size = await viewer.displaySize();
      if (!mounted) return;
      setState(() {
        _viewer = viewer;
        _videoW = size.$1;
        _videoH = size.$2;
        _frame = null;
        _connectedAt = DateTime.now();
        _firstFrameMs = null;
        _status = 'terhubung — host ${size.$1}×${size.$2} px';
        _busy = false;
      });
      _pump(viewer);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _status = 'gagal: $e';
        _busy = false;
      });
    }
  }

  Future<void> _pump(MobileViewer viewer) async {
    while (_viewer == viewer) {
      try {
        await viewer.tick();
        final frame = await viewer.nextFrame(waitMs: 50);
        final s = await viewer.stats();
        if (!mounted || _viewer != viewer) return;
        setState(() {
          if (frame != null) {
            _frame = frame.data;
          }
          _stats =
              'frame ${s.frames} • ${(s.bytes * 8 / 1024 / 1024).toStringAsFixed(1)} MB total • '
              'rtt ${s.rttLastMs?.toStringAsFixed(0) ?? '-'} ms'
              '${_firstFrameMs == null ? '' : ' • frame pertama $_firstFrameMs ms'}';
        });
      } catch (e) {
        if (!mounted) return;
        setState(() {
          _status = 'sesi berakhir: $e';
          _viewer = null;
        });
        break;
      }
    }
  }

  Future<void> _disconnect() async {
    final viewer = _viewer;
    _viewer = null;
    if (viewer != null) {
      try {
        await viewer.close();
      } catch (_) {}
    }
    if (!mounted) return;
    setState(() => _status = 'disconnect');
  }

  @override
  Widget build(BuildContext context) {
    final connected = _viewer != null;
    return Scaffold(
      appBar: AppBar(title: const Text('Wekanz Deskmate')),
      body: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(_server, style: const TextStyle(fontSize: 12)),
            const SizedBox(height: 16),
            TextField(
              controller: _id,
              enabled: !connected,
              keyboardType: TextInputType.number,
              maxLength: 9,
              decoration: const InputDecoration(labelText: 'ID host (9 digit)'),
            ),
            TextField(
              controller: _password,
              enabled: !connected,
              obscureText: true,
              decoration: const InputDecoration(labelText: 'Password'),
            ),
            const SizedBox(height: 12),
            FilledButton(
              onPressed: _busy ? null : (connected ? _disconnect : _connect),
              child: Text(connected ? 'Disconnect' : 'Connect'),
            ),
            const SizedBox(height: 16),
            Text(_status),
            if (connected) ...[
              const SizedBox(height: 8),
              Expanded(
                child: Center(
                  child: _frame == null
                      ? const Text('menunggu frame…')
                      : AspectRatio(
                          aspectRatio: _videoW > 0 && _videoH > 0
                              ? _videoW / _videoH
                              : 16 / 9,
                          child: RemoteVideo(
                            jpeg: _frame,
                            onDecoded: (_, decodeMs) => _onFrameDecoded(decodeMs),
                          ),
                        ),
                ),
              ),
              const SizedBox(height: 8),
              Text(_stats, style: const TextStyle(fontSize: 12)),
            ],
          ],
        ),
      ),
    );
  }
}
