import 'package:deskmate/src/host_history.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  group('HostHistory', () {
    test('newest first, and re-using an ID moves it to the front', () {
      final h = HostHistory()
        ..add('111111111')
        ..add('222222222')
        ..add('111111111');
      expect(h.ids, ['111111111', '222222222']);
      expect(h.latest, '111111111');
    });

    test('keeps only the newest HostHistory.max IDs', () {
      final h = HostHistory();
      for (var i = 1; i <= 8; i++) {
        h.add('${i}00000000'.substring(0, 9));
      }
      expect(h.ids.length, HostHistory.max);
      expect(h.ids.first, '800000000');
      expect(h.ids.contains('100000000'), isFalse);
    });

    test('ignores anything that is not a 9-digit ID', () {
      final h = HostHistory()
        ..add('12345')
        ..add('12345678a')
        ..add('1234567890')
        ..add('')
        ..add('  123456789 ');
      expect(h.ids, ['123456789']);
    });

    test('serialize/parse round-trips and keeps the order', () {
      final h = HostHistory()
        ..add('111111111')
        ..add('222222222')
        ..add('333333333');
      final back = HostHistory.parse(h.serialize());
      expect(back.ids, ['333333333', '222222222', '111111111']);
    });

    test('parse survives a damaged file (CRLF, junk, duplicates)', () {
      final h = HostHistory.parse(
        '333333333\r\nsampah\n\n333333333\n222222222\n',
      );
      expect(h.ids, ['333333333', '222222222']);
      expect(HostHistory.parse('').isEmpty, isTrue);
      expect(HostHistory.parse('').serialize(), '');
    });

    test('remove and clear', () {
      final h = HostHistory(['111111111', '222222222']);
      h.remove('111111111');
      expect(h.ids, ['222222222']);
      h.clear();
      expect(h.isEmpty, isTrue);
      expect(h.latest, isNull);
    });
  });

  test('groupHostId groups by three and leaves other text alone', () {
    expect(groupHostId('123456789'), '123 456 789');
    expect(groupHostId('abc'), 'abc');
  });

  group('HostHistoryList', () {
    Widget host(
      List<String> ids,
      void Function(String) pick,
      void Function(String) remove,
    ) {
      return MaterialApp(
        home: Scaffold(
          body: HostHistoryList(ids: ids, onPick: pick, onRemove: remove),
        ),
      );
    }

    testWidgets('shows nothing when the history is empty', (tester) async {
      await tester.pumpWidget(host(const [], (_) {}, (_) {}));
      expect(find.text('Recent hosts'), findsNothing);
    });

    testWidgets('tap picks the ID, the X removes only that ID', (tester) async {
      String? picked;
      String? removed;
      await tester.pumpWidget(
        host(
          ['111111111', '222222222'],
          (id) => picked = id,
          (id) => removed = id,
        ),
      );
      expect(find.text('Recent hosts'), findsOneWidget);
      expect(find.text('111 111 111'), findsOneWidget);
      expect(find.text('222 222 222'), findsOneWidget);

      await tester.tap(find.text('222 222 222'));
      expect(picked, '222222222');
      expect(removed, isNull);

      await tester.tap(find.byKey(const ValueKey('history-remove-111111111')));
      expect(removed, '111111111');
    });
  });
}
