/// Keyboard helpers for F2-6 (V-4, V-5, V-6): HID usage mapping and the
/// text-diff that turns soft-keyboard changes into host key/text events.
library;

/// Modifier bits carried in `INPUT_KEY.modifiers` (bit0..bit3 left variants).
class KeyMods {
  static const int ctrl = 1 << 0;
  static const int alt = 1 << 1;
  static const int shift = 1 << 2;
  static const int win = 1 << 3;
}

/// HID usage ids (page 0x07) for the special keys the toolbar sends.
class KeyUsage {
  static const int enter = 0x28;
  static const int escape = 0x29;
  static const int backspace = 0x2A;
  static const int tab = 0x2B;
  static const int space = 0x2C;
  static const int delete = 0x4C;
}

/// Sentinel emitted by [diffTypedText] for one backspace.
const String kBackspace = '\u0008';

/// HID usage for a single typed character, or `null` when it should go through
/// `INPUT_TEXT` instead (letters, digits and common punctuation only).
int? hidUsageForChar(String ch) {
  if (ch.length != 1) return null;
  final code = ch.codeUnitAt(0);
  if (code >= 0x61 && code <= 0x7A) return 0x04 + (code - 0x61); // a-z
  if (code >= 0x41 && code <= 0x5A) return 0x04 + (code - 0x41); // A-Z
  if (code >= 0x31 && code <= 0x39) return 0x1E + (code - 0x31); // 1-9
  if (code == 0x30) return 0x27; // 0
  if (ch == ' ') return KeyUsage.space;
  return null;
}

/// What the host should receive for a change of the hidden input buffer.
///
/// Returns single characters to type (or map with [hidUsageForChar]) and
/// [kBackspace] for deletions. A change that is neither a pure append nor a
/// pure delete against [prev] is ignored (IME rewriting mid-buffer).
List<String> diffTypedText(String prev, String next) {
  if (next == prev) return const [];
  if (next.startsWith(prev)) {
    return next.substring(prev.length).split('');
  }
  if (prev.startsWith(next)) {
    return List<String>.filled(prev.length - next.length, kBackspace);
  }
  return const [];
}
