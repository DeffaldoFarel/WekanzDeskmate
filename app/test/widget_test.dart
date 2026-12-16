import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

import 'package:deskmate/main.dart';

void main() {
  testWidgets('connect screen shows the ID and password fields', (
    WidgetTester tester,
  ) async {
    await tester.pumpWidget(const DeskmateApp());
    await tester.pump();

    expect(find.text('Wekanz Deskmate'), findsOneWidget);
    expect(find.text('ID host (9 digit)'), findsOneWidget);
    expect(find.text('Password'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
  });

  testWidgets('rejects a host ID that is not 9 digits', (WidgetTester tester) async {
    await tester.pumpWidget(const DeskmateApp());
    await tester.pump();

    await tester.enterText(
      find.widgetWithText(TextField, 'ID host (9 digit)'),
      '12345',
    );
    await tester.tap(find.text('Connect'));
    await tester.pump();

    expect(find.text('ID host harus 9 digit angka.'), findsOneWidget);
  });
}
