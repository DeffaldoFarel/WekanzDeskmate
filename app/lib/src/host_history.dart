import 'package:material_ui/material_ui.dart';

import 'wk/theme.dart';
import 'wk/widgets.dart';

/// V-10: riwayat ID host yang pernah dipakai — terbaru di depan, tanpa
/// duplikat, dibatasi [max]. Hanya ID (bukan password): ID bukan rahasia.
class HostHistory {
  HostHistory([Iterable<String> ids = const []]) {
    for (final id in ids.toList().reversed) {
      add(id);
    }
  }

  /// Berapa ID yang disimpan.
  static const int max = 5;

  static final RegExp _valid = RegExp(r'^\d{9}$');

  /// Terbaru lebih dulu.
  final List<String> _ids = [];

  List<String> get ids => List.unmodifiable(_ids);

  bool get isEmpty => _ids.isEmpty;

  /// ID terbaru, atau null bila kosong.
  String? get latest => _ids.isEmpty ? null : _ids.first;

  /// Baca dari isi berkas: satu ID per baris; baris yang bukan 9 digit
  /// dilewati (berkas rusak tidak boleh menjatuhkan aplikasi).
  factory HostHistory.parse(String text) {
    final ids = text
        .split(RegExp(r'\r?\n'))
        .map((l) => l.trim())
        .where(_valid.hasMatch);
    return HostHistory(ids);
  }

  /// Isi berkas: satu ID per baris, terbaru di atas.
  String serialize() => _ids.isEmpty ? '' : '${_ids.join('\n')}\n';

  /// Catat [id] sebagai yang terbaru. ID yang bukan 9 digit diabaikan.
  void add(String id) {
    id = id.trim();
    if (!_valid.hasMatch(id)) return;
    _ids.remove(id);
    _ids.insert(0, id);
    if (_ids.length > max) _ids.removeRange(max, _ids.length);
  }

  void remove(String id) => _ids.remove(id);

  void clear() => _ids.clear();
}

/// `123456789` → `123 456 789` (sama dengan tampilan di aplikasi host).
String groupHostId(String id) => RegExp(r'^\d{9}$').hasMatch(id)
    ? '${id.substring(0, 3)} ${id.substring(3, 6)} ${id.substring(6)}'
    : id;

/// Daftar riwayat di layar connect: ketuk = isi kolom ID, ✕ = hapus satu.
class HostHistoryList extends StatelessWidget {
  const HostHistoryList({
    super.key,
    required this.ids,
    required this.onPick,
    required this.onRemove,
  });

  final List<String> ids;
  final ValueChanged<String> onPick;
  final ValueChanged<String> onRemove;

  @override
  Widget build(BuildContext context) {
    if (ids.isEmpty) return const SizedBox.shrink();
    final c = WkColors.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const WkSectionLabel('Recent hosts'),
        const SizedBox(height: 4),
        for (final id in ids)
          Container(
            key: ValueKey('history-$id'),
            height: 40,
            decoration: BoxDecoration(
              border: Border(
                bottom: BorderSide(color: c.border.withValues(alpha: 0.6)),
              ),
            ),
            child: Row(
              children: [
                Expanded(
                  child: InkWell(
                    onTap: () => onPick(id),
                    child: Align(
                      alignment: Alignment.centerLeft,
                      child: Text(
                        groupHostId(id),
                        style: WkText.label(c).copyWith(fontSize: 13),
                      ),
                    ),
                  ),
                ),
                WkButton(
                  key: ValueKey('history-remove-$id'),
                  tooltip: 'Remove from recent hosts',
                  icon: Icons.close,
                  size: WkButtonSize.iconXs,
                  variant: WkButtonVariant.ghost,
                  onPressed: () => onRemove(id),
                ),
              ],
            ),
          ),
      ],
    );
  }
}
