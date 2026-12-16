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
              MobileDisplay(width: 2560, height: 1440, primary: true),
              MobileDisplay(width: 1440, height: 2560, primary: false),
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
    await tester.tap(find.text('Display 2 (1440 × 2560)'));
    await tester.pumpAndSettle();
    expect(picked, 1);
  });
}
