import 'package:deskmate/src/h264_decoder.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

const _channel = MethodChannel('deskmate/video-test');

/// Fake native side: records calls, answers like `VideoDecoder.kt`.
class _FakeNative {
  final calls = <MethodCall>[];
  int rendered = 1;
  String? decodeError;

  Future<Object?> handle(MethodCall call) async {
    calls.add(call);
    switch (call.method) {
      case 'supported':
        return true;
      case 'create':
        return 7;
      case 'decode':
        if (decodeError != null) {
          throw PlatformException(code: 'DECODER', message: decodeError);
        }
        return rendered;
      case 'release':
        return null;
    }
    throw MissingPluginException();
  }

  List<String> get methods => calls.map((c) => c.method).toList();
}

Uint8List _au(int n) => Uint8List.fromList([0, 0, 0, 1, n]);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  late _FakeNative native;

  setUp(() {
    native = _FakeNative();
    messenger.setMockMethodCallHandler(_channel, native.handle);
  });
  tearDown(() => messenger.setMockMethodCallHandler(_channel, null));

  test('supported is false when there is no native side', () async {
    expect(await H264Decoder.supported(channel: _channel), isTrue);
    messenger.setMockMethodCallHandler(_channel, null);
    expect(await H264Decoder.supported(channel: _channel), isFalse);
  });

  test(
    'frames are fed in order; a size change restarts the decoder first',
    () async {
      final decoder = H264Decoder(channel: _channel);
      decoder.feed(
        data: _au(1),
        width: 1280,
        height: 720,
        tsUs: 10,
        keyframe: true,
      );
      decoder.feed(
        data: _au(2),
        width: 1280,
        height: 720,
        tsUs: 20,
        keyframe: false,
      );
      decoder.feed(
        data: _au(3),
        width: 1920,
        height: 1080,
        tsUs: 30,
        keyframe: true,
      );
      await pumpEventQueue();

      expect(native.methods, [
        'create',
        'decode',
        'decode',
        'create',
        'decode',
      ]);
      expect(native.calls[0].arguments, {'width': 1280, 'height': 720});
      expect(native.calls[3].arguments, {'width': 1920, 'height': 1080});
      final last = native.calls[4].arguments as Map;
      expect(last['data'], _au(3));
      expect(last['tsUs'], 30);
      expect(last['keyframe'], isTrue);
      expect((native.calls[2].arguments as Map)['keyframe'], isFalse);

      expect(decoder.textureId, 7);
      expect((decoder.width, decoder.height), (1920, 1080));
      expect(decoder.rendered, isTrue);
      expect(decoder.failed, isFalse);

      decoder.dispose();
      await pumpEventQueue();
      expect(native.methods.last, 'release');
    },
  );

  test('nothing counts as rendered until a picture comes out', () async {
    native.rendered = 0;
    final decoder = H264Decoder(channel: _channel);
    decoder.feed(data: _au(1), width: 64, height: 48, tsUs: 1, keyframe: true);
    await pumpEventQueue();
    expect(decoder.textureId, 7);
    expect(decoder.rendered, isFalse);
    decoder.dispose();
  });

  test(
    'a decoder error reports failure once and stops feeding (MJPEG fallback)',
    () async {
      native.decodeError = 'codec died';
      final reasons = <String>[];
      final decoder = H264Decoder(channel: _channel, onFailure: reasons.add);
      decoder.feed(
        data: _au(1),
        width: 64,
        height: 48,
        tsUs: 1,
        keyframe: true,
      );
      decoder.feed(
        data: _au(2),
        width: 64,
        height: 48,
        tsUs: 2,
        keyframe: false,
      );
      await pumpEventQueue();
      expect(reasons, ['codec died']);
      expect(decoder.failed, isTrue);

      final before = native.calls.length;
      decoder.feed(
        data: _au(3),
        width: 64,
        height: 48,
        tsUs: 3,
        keyframe: true,
      );
      await pumpEventQueue();
      expect(native.calls.length, before, reason: 'no frames after failure');
      decoder.dispose();
    },
  );

  test('the native side can ask for a keyframe', () async {
    var asked = 0;
    final decoder = H264Decoder(
      channel: _channel,
      onKeyframeNeeded: () => asked++,
    );
    await messenger.handlePlatformMessage(
      _channel.name,
      _channel.codec.encodeMethodCall(const MethodCall('keyframe')),
      (_) {},
    );
    expect(asked, 1);
    decoder.dispose();
  });

  testWidgets('the view shows a letterboxed texture after the first picture', (
    tester,
  ) async {
    final decoder = H264Decoder(channel: _channel);
    await tester.pumpWidget(
      MaterialApp(
        home: SizedBox(
          width: 400,
          height: 400,
          child: H264View(decoder: decoder),
        ),
      ),
    );
    expect(find.text('waiting for first frame…'), findsOneWidget);
    expect(find.byType(Texture), findsNothing);

    decoder.feed(
      data: _au(1),
      width: 1600,
      height: 900,
      tsUs: 1,
      keyframe: true,
    );
    await tester.pumpAndSettle();
    final texture = tester.widget<Texture>(find.byType(Texture));
    expect(texture.textureId, 7);
    expect(
      tester.widget<AspectRatio>(find.byType(AspectRatio)).aspectRatio,
      closeTo(16 / 9, 1e-9),
    );
    decoder.dispose();
  });
}
