import 'package:deskmate/src/display_menu.dart';
import 'package:deskmate/src/rust/api.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  testWidgets('lists the displays and reports the pick', (tester) async {
    int? picked;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: DisplayMenu(
            displays: const [
              MobileDisplay(
                width: 2560,
                height: 1440,
                primary: true,
                all: false,
              ),
              MobileDisplay(
                width: 1440,
                height: 2560,
                primary: false,
                all: false,
              ),
              MobileDisplay(
                width: 4000,
                height: 2560,
                primary: false,
                all: true,
              ),
            ],
            current: 0,
            onSelected: (i) => picked = i,
          ),
        ),
      ),
    );

    await tester.tap(find.byIcon(Icons.monitor));
    await tester.pumpAndSettle();
    expect(find.text('Display 1 (2560 × 1440), primary'), findsOneWidget);
    expect(find.text('All displays (4000 × 2560)'), findsOneWidget);
    await tester.tap(find.text('Display 2 (1440 × 2560)'));
    await tester.pumpAndSettle();
    expect(picked, 1);

    // The synthetic entry is pickable like any other.
    await tester.tap(find.byIcon(Icons.monitor));
    await tester.pumpAndSettle();
    await tester.tap(find.text('All displays (4000 × 2560)'));
    await tester.pumpAndSettle();
    expect(picked, 2);
  });
}
