import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:deskmate/src/remote_surface.dart';

void main() {
  late List<(int, int)> moves;
  late List<bool> buttons;

  Future<void> pump(WidgetTester tester) async {
    moves = <(int, int)>[];
    buttons = <bool>[];
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Center(
            child: SizedBox(
              width: 400,
              height: 400,
              child: RemoteSurface(
                hostWidth: 1600,
                hostHeight: 800,
                onMove: (nx, ny) => moves.add((nx, ny)),
                onButton: (down) => buttons.add(down),
                child: const ColoredBox(color: Colors.black),
              ),
            ),
          ),
        ),
      ),
    );
  }

  testWidgets('tap sends a left click at the touched point', (tester) async {
    await pump(tester);
    // Surface is 400x400 centred in the 800x600 test window, so its own
    // top-left is (200, 100); its centre is (400, 300). The 2:1 host video
    // fills the width, so the centre maps to 50% / 50% of the host display.
    await tester.tapAt(const Offset(400, 300));
    await tester.pump();

    expect(moves, hasLength(1));
    expect(moves.single, (32768, 32768));
    expect(buttons, [true, false]);
  });

  testWidgets('drag presses, moves and releases', (tester) async {
    await pump(tester);
    final gesture = await tester.startGesture(const Offset(400, 300));
    await gesture.moveBy(const Offset(60, 0));
    await tester.pump();
    await gesture.moveBy(const Offset(60, 0));
    await tester.pump();
    await gesture.up();
    await tester.pump();

    expect(buttons, [true, false]);
    expect(moves.length, greaterThanOrEqualTo(2));
    expect(moves.first.$1, greaterThan(32768));
    expect(moves.last.$1, greaterThan(moves.first.$1));
    expect(moves.last.$2, 32768);
  });

  testWidgets('pinch zooms locally and sends no mouse events', (tester) async {
    await pump(tester);
    final first = await tester.startGesture(const Offset(380, 300), pointer: 1);
    final second = await tester.startGesture(
      const Offset(420, 300),
      pointer: 2,
    );
    await first.moveBy(const Offset(-60, 0));
    await second.moveBy(const Offset(60, 0));
    await tester.pump();
    await first.up();
    await second.up();
    await tester.pump();

    final state = tester.state<RemoteSurfaceState>(find.byType(RemoteSurface));
    expect(state.zoom, greaterThan(1.0));
    expect(buttons, isEmpty);
    expect(moves, isEmpty);
  });
}
