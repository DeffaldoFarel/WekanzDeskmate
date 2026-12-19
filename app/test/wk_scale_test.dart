import 'package:deskmate/src/wk/scale.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  testWidgets('the UI is laid out smaller and drawn larger, touch included', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1000, 2000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    Size? laidOut;
    Offset? tapped;
    await tester.pumpWidget(
      WkScaled(
        factor: 1.25,
        child: Builder(
          builder: (context) {
            laidOut = MediaQuery.sizeOf(context);
            return Directionality(
              textDirection: TextDirection.ltr,
              child: Align(
                alignment: Alignment.topLeft,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTapDown: (d) => tapped = d.localPosition,
                  child: const SizedBox(
                    key: Key('box'),
                    width: 100,
                    height: 40,
                  ),
                ),
              ),
            );
          },
        ),
      ),
    );

    expect(laidOut, const Size(800, 1600));
    // 100×40 design pixels cover 125×50 screen pixels.
    expect(tester.getSize(find.byKey(const Key('box'))), const Size(100, 40));
    final rect = tester.getRect(find.byKey(const Key('box')));
    expect(rect, const Rect.fromLTWH(0, 0, 125, 50));

    await tester.tapAt(const Offset(120, 45));
    expect(tapped!.dx, closeTo(96, 1e-6));
    expect(tapped!.dy, closeTo(36, 1e-6));
  });

  testWidgets('factor 1 leaves the tree untouched', (tester) async {
    await tester.pumpWidget(
      const WkScaled(factor: 1, child: SizedBox(key: Key('c'))),
    );
    expect(find.byType(FittedBox), findsNothing);
    expect(find.byKey(const Key('c')), findsOneWidget);
  });
}
