import 'dart:convert';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:deskmate/src/remote_video.dart';

/// 1×1 baseline JPEG.
const _onePixelJpegBase64 =
    '/9j/4AAQSkZJRgABAQEAYABgAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0a'
    'HBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAA'
    'AAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==';

void main() {
  testWidgets(
    'decodes a jpeg that is already present when the widget is built',
    (WidgetTester tester) async {
      // F2-10b: the first frame can arrive before the session UI is built, so
      // RemoteVideo is created with a non-null jpeg and didUpdateWidget never
      // fires for it. Before the fix the viewer stayed on "menunggu frame…"
      // until the host changed something on screen.
      final jpeg = Uint8List.fromList(base64Decode(_onePixelJpegBase64));
      ui.Image? decoded;

      await tester.runAsync(() async {
        await tester.pumpWidget(
          MaterialApp(
            home: RemoteVideo(
              jpeg: jpeg,
              onDecoded: (image, _) {
                decoded = image;
              },
            ),
          ),
        );
        // Give the async image codec a moment to finish.
        await Future<void>.delayed(const Duration(milliseconds: 200));
      });
      await tester.pump();

      expect(decoded, isNotNull);
      expect(decoded!.width, 1);
      expect(decoded!.height, 1);
    },
  );
}
