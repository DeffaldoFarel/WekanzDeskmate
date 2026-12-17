import 'package:deskmate/main.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  testWidgets('connect screen shows the ID and password fields', (
    WidgetTester tester,
  ) async {
    await tester.pumpWidget(const DeskmateApp());
    await tester.pump();

    expect(find.text('Wekanz Deskmate'), findsOneWidget);
    expect(find.text('Host ID (9 digits)'), findsOneWidget);
    expect(find.text('Password'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
    // Design system: the device card and the status bar speak the WK voice.
    expect(find.text('Status: ready'), findsOneWidget);
  });

  testWidgets('rejects a host ID that is not 9 digits', (
    WidgetTester tester,
  ) async {
    await tester.pumpWidget(const DeskmateApp());
    await tester.pump();

    // The label lives above the field now (WkInput), so type into the TextField
    // that follows the "Host ID (9 digits)" label.
    final hostField = find.descendant(
      of: find.byType(Column),
      matching: find.byType(TextField),
    );
    await tester.enterText(hostField.first, '12345');
    await tester.tap(find.text('Connect'));
    await tester.pump();

    expect(find.text('Host ID must be exactly 9 digits.'), findsOneWidget);
  });
}
