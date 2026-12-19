// F2-2 smoke test: Dart → Rust FFI → real host session through the VPS.
//
// Secrets are passed at run time and never committed:
//   flutter test integration_test/connect_smoke_test.dart -d <device> \
//     --dart-define=DESKMATE_TEST_ID=<9 digits> \
//     --dart-define=DESKMATE_TEST_PASSWORD=<password> \
//     --dart-define=DESKMATE_TEST_HOST=<server host or ip> \
//     --dart-define=DESKMATE_TEST_PUBKEY=<64 hex pinned server pubkey>

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

import 'package:deskmate/src/rust/api.dart';
import 'package:deskmate/src/rust/frb_generated.dart';

const _hostId = String.fromEnvironment('DESKMATE_TEST_ID');
const _password = String.fromEnvironment('DESKMATE_TEST_PASSWORD');
const _serverHost = String.fromEnvironment('DESKMATE_TEST_HOST');
const _serverPubkey = String.fromEnvironment('DESKMATE_TEST_PUBKEY');

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('connects to the real host through the VPS and gets frames', (
    WidgetTester tester,
  ) async {
    expect(_hostId.length, 9, reason: 'DESKMATE_TEST_ID must be 9 digits');
    expect(_serverHost.isNotEmpty, isTrue, reason: 'DESKMATE_TEST_HOST');
    expect(_serverPubkey.length, 64, reason: 'DESKMATE_TEST_PUBKEY');

    await RustLib.init();

    final dir = await const MethodChannel(
      'deskmate/storage',
    ).invokeMethod<String>('filesDir');
    final identityPath = '${dir ?? Directory.systemTemp.path}/identity.key';

    final configToml =
        '[server]\nhost = "$_serverHost"\nserver_pubkey = "$_serverPubkey"\n';
    final cfg = await resolveServerConfig(localConfigToml: configToml);
    expect(cfg.host, _serverHost);
    expect(cfg.serverPubkeyHex, _serverPubkey);

    final viewer = await connectViewer(
      identityPath: identityPath,
      hostId: _hostId,
      password: _password,
      localConfigToml: configToml,
      // This smoke test decodes the first frame as JPEG.
      h264: false,
    );

    final (width, height) = await viewer.displaySize();
    expect(width, greaterThan(0));
    expect(height, greaterThan(0));

    MobileFrame? first;
    final deadline = DateTime.now().add(const Duration(seconds: 10));
    while (first == null && DateTime.now().isBefore(deadline)) {
      await viewer.tick();
      first = await viewer.nextFrame(waitMs: 200);
    }
    expect(first, isNotNull, reason: 'no frame within 10 s');
    expect(first!.data.length, greaterThan(1000));
    expect(first.width, width);

    // F2-3: the frame must decode to a real image of the announced size.
    final sw = Stopwatch()..start();
    final codec = await ui.instantiateImageCodec(first.data);
    final decoded = await codec.getNextFrame();
    codec.dispose();
    expect(decoded.image.width, first.width);
    expect(decoded.image.height, first.height);
    // ignore: avoid_print
    print('first frame decode: ${sw.elapsedMilliseconds} ms');
    decoded.image.dispose();

    final stats = await viewer.stats();
    expect(stats.frames, greaterThan(0));

    await viewer.close();
  });
}
