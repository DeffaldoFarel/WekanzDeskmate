import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:deskmate/src/trackpad_surface.dart';

void main() {
  gainTests();
  late List<(int, int)> moves;
  late List<bool> buttons;
  late List<int> scrolls;

  Future<void> pump(WidgetTester tester) async {
    moves = <(int, int)>[];
    buttons = <bool>[];
    scrolls = <int>[];
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Center(
            child: SizedBox(
              width: 400,
              height: 400,
              child: TrackpadSurface(
                hostWidth: 800,
                hostHeight: 400,
                onMoveRel: (dx, dy) => moves.add((dx, dy)),
                onButton: (down) => buttons.add(down),
                onScroll: (v) => scrolls.add(v),
                child: const ColoredBox(color: Colors.black),
              ),
            ),
          ),
        ),
      ),
    );
  }

  testWidgets('drag sends relative movement in host pixels', (tester) async {
    await pump(tester);
    // Surface is 400 px wide, host is 800 → gain 2 host px per touch px.
    final gesture = await tester.startGesture(const Offset(400, 300));
    await gesture.moveBy(const Offset(30, 0));
    await tester.pump();
    await gesture.up();
    await tester.pump();

    expect(buttons, isEmpty, reason: 'a drag is not a click');
    final sumX = moves.fold<int>(0, (a, m) => a + m.$1);
    final sumY = moves.fold<int>(0, (a, m) => a + m.$2);
    expect(sumX, greaterThan(30));
    expect(sumX, lessThanOrEqualTo(60));
    expect(sumY, 0);
  });

  testWidgets('tap clicks without moving', (tester) async {
    await pump(tester);
    await tester.tapAt(const Offset(400, 300));
    await tester.pump();

    expect(moves, isEmpty);
    expect(buttons, [true, false]);
  });

  testWidgets(
    'a tap with finger jitter inside the touch slop still clicks once',
    (tester) async {
      await pump(tester);
      final g = await tester.startGesture(const Offset(400, 300));
      await g.moveBy(const Offset(3, 2));
      await tester.pump(const Duration(milliseconds: 60));
      await g.up();
      await tester.pump(const Duration(milliseconds: 400));

      expect(buttons, [
        true,
        false,
      ], reason: 'exactly one click, never doubled');
    },
  );

  testWidgets('two-finger drag scrolls the wheel', (tester) async {
    await pump(tester);
    final a = await tester.startGesture(const Offset(380, 260), pointer: 1);
    final b = await tester.startGesture(const Offset(420, 260), pointer: 2);
    await a.moveBy(const Offset(0, 50));
    await b.moveBy(const Offset(0, 50));
    await tester.pump();
    await a.up();
    await b.up();
    await tester.pump();

    expect(scrolls, isNotEmpty);
    expect(scrolls.first % 120, 0);
    expect(scrolls.first, lessThan(0), reason: 'drag down scrolls up');
  });
}

void gainTests() {
  testWidgets('gain follows the picture, not the width of the surface', (
    tester,
  ) async {
    Future<double> gainFor(int w, int h) async {
      final key = GlobalKey<TrackpadSurfaceState>();
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Center(
              child: SizedBox(
                width: 400,
                height: 200,
                child: TrackpadSurface(
                  key: key,
                  hostWidth: w,
                  hostHeight: h,
                  onMoveRel: (_, _) {},
                  onButton: (_) {},
                  onScroll: (_) {},
                  child: const ColoredBox(color: Colors.black),
                ),
              ),
            ),
          ),
        ),
      );
      return key.currentState!.gain;
    }

    // Landscape picture in a wide surface: limited by the width.
    expect(await gainFor(800, 200), closeTo(2.0, 1e-9));
    // Portrait picture in the same surface: limited by the height, so the
    // pointer is not slowed down by the unused width.
    expect(await gainFor(360, 640), closeTo(3.2, 1e-9));
  });
}
