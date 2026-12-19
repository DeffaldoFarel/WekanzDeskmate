import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:deskmate/src/trackpad_surface.dart';

void main() {
  gainTests();
  zoomFollowTests();
  late List<(int, int)> moves;
  late List<(int, int)> absolute;
  late List<bool> buttons;
  late List<int> scrolls;

  Future<void> pump(WidgetTester tester) async {
    moves = <(int, int)>[];
    absolute = <(int, int)>[];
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
                onMove: (nx, ny) => absolute.add((nx, ny)),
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
    // Both fingers move together, a little at a time, like a real scroll.
    for (var i = 0; i < 10; i++) {
      await a.moveBy(const Offset(0, 5));
      await b.moveBy(const Offset(0, 5));
      await tester.pump();
    }
    await a.up();
    await b.up();
    await tester.pump();

    expect(scrolls, isNotEmpty);
    expect(
      tester.state<TrackpadSurfaceState>(find.byType(TrackpadSurface)).zoom,
      1.0,
      reason: 'a scroll does not zoom',
    );
    expect(scrolls.first % 120, 0);
    expect(scrolls.first, lessThan(0), reason: 'drag down scrolls up');
  });

  testWidgets('pinch zooms the view without scrolling or clicking', (
    tester,
  ) async {
    await pump(tester);
    final state = tester.state<TrackpadSurfaceState>(
      find.byType(TrackpadSurface),
    );
    final gainBefore = state.gain;
    final a = await tester.startGesture(const Offset(380, 300), pointer: 1);
    final b = await tester.startGesture(const Offset(420, 300), pointer: 2);
    for (var i = 0; i < 10; i++) {
      await a.moveBy(const Offset(-4, 0));
      await b.moveBy(const Offset(4, 0));
      await tester.pump();
    }
    await a.up();
    await b.up();
    await tester.pump();

    expect(state.zoom, greaterThan(1.5));
    expect(scrolls, isEmpty, reason: 'a pinch is not a scroll');
    expect(buttons, isEmpty);
    expect(moves, isEmpty);
    expect(find.textContaining('×'), findsOneWidget);
    // Zoomed in, the pointer moves as far as the finger over the enlarged
    // picture: finer control.
    expect(state.gain, closeTo(gainBefore / state.zoom, 1e-9));

    // Pinching back in returns to the whole picture.
    final c = await tester.startGesture(const Offset(340, 300), pointer: 3);
    final d = await tester.startGesture(const Offset(460, 300), pointer: 4);
    for (var i = 0; i < 10; i++) {
      await c.moveBy(const Offset(5, 0));
      await d.moveBy(const Offset(-5, 0));
      await tester.pump();
    }
    await c.up();
    await d.up();
    await tester.pump();
    expect(state.zoom, 1.0);
    expect(find.textContaining('×'), findsNothing);
  });
}

void zoomFollowTests() {
  testWidgets('zoomed in, the view follows the pointer', (tester) async {
    final absolute = <(int, int)>[];
    final relative = <(int, int)>[];
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Center(
            child: SizedBox(
              width: 400,
              height: 400,
              child: TrackpadSurface(
                hostWidth: 400,
                hostHeight: 400,
                onMoveRel: (dx, dy) => relative.add((dx, dy)),
                onMove: (nx, ny) => absolute.add((nx, ny)),
                onButton: (_) {},
                onScroll: (_) {},
                child: const ColoredBox(
                  key: ValueKey('picture'),
                  color: Colors.black,
                ),
              ),
            ),
          ),
        ),
      ),
    );
    final a = await tester.startGesture(const Offset(380, 300), pointer: 1);
    final b = await tester.startGesture(const Offset(420, 300), pointer: 2);
    for (var i = 0; i < 10; i++) {
      await a.moveBy(const Offset(-8, 0));
      await b.moveBy(const Offset(8, 0));
      await tester.pump();
    }
    await a.up();
    await b.up();
    await tester.pump();
    final state = tester.state<TrackpadSurfaceState>(
      find.byType(TrackpadSurface),
    );
    expect(state.zoom, 4.0);
    final picture = find.byKey(const ValueKey('picture'));
    final before = tester.getTopLeft(picture);

    // Drag far to the right, in steps.
    final g = await tester.startGesture(const Offset(300, 300), pointer: 3);
    for (var i = 0; i < 40; i++) {
      await g.moveBy(const Offset(10, 0));
      await tester.pump();
    }
    await g.up();
    await tester.pump();

    expect(relative, isEmpty, reason: 'zoomed moves are absolute');
    expect(absolute.first.$1, inInclusiveRange(32768, 34000));
    final (nx, ny) = absolute.last;
    expect(nx, greaterThan(absolute.first.$1));
    expect(ny, inInclusiveRange(32000, 33500));
    expect(
      tester.getTopLeft(picture).dx,
      lessThan(before.dx),
      reason: 'the picture pans left as the pointer goes right',
    );
    // The pointer is still inside the 400 px surface (centre at x = 400).
    final x = tester.getTopLeft(picture).dx + nx / 65535 * 1600;
    expect(x, inInclusiveRange(200, 600));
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
                  onMove: (_, _) {},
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
