import 'package:flutter_test/flutter_test.dart';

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
}
