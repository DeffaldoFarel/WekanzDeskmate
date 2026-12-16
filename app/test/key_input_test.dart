import 'package:flutter_test/flutter_test.dart';

import 'package:deskmate/src/key_input.dart';

void main() {
  test('maps letters, digits and space to HID usages', () {
    expect(hidUsageForChar('a'), 0x04);
    expect(hidUsageForChar('z'), 0x1D);
    expect(hidUsageForChar('A'), 0x04);
    expect(hidUsageForChar('1'), 0x1E);
    expect(hidUsageForChar('0'), 0x27);
    expect(hidUsageForChar(' '), KeyUsage.space);
    expect(hidUsageForChar('é'), isNull);
  });

  test('diffTypedText reports appended characters', () {
    expect(diffTypedText('', 'ab'), ['a', 'b']);
    expect(diffTypedText('a', 'abc'), ['b', 'c']);
  });

  test('diffTypedText reports backspaces on deletion', () {
    expect(diffTypedText('abc', 'ab'), [kBackspace]);
    expect(diffTypedText('abc', ''), [kBackspace, kBackspace, kBackspace]);
  });

  test('diffTypedText ignores rewrites it cannot express', () {
    expect(diffTypedText('abc', 'axc'), isEmpty);
    expect(diffTypedText('halo', 'halo'), isEmpty);
  });
}
