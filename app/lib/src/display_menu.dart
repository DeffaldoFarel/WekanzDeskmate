import 'package:material_ui/material_ui.dart';

import 'rust/api.dart';

/// V-13: picks which of the host's displays is shown.
class DisplayMenu extends StatelessWidget {
  const DisplayMenu({
    super.key,
    required this.displays,
    required this.current,
    required this.onSelected,
  });

  /// As listed by the host: primary first, the others left to right.
  final List<MobileDisplay> displays;
  final int current;
  final ValueChanged<int> onSelected;

  @override
  Widget build(BuildContext context) {
    return PopupMenuButton<int>(
      tooltip: 'Select display',
      icon: const Icon(Icons.monitor),
      initialValue: current,
      onSelected: onSelected,
      itemBuilder: (context) => [
        for (final (i, d) in displays.indexed)
          CheckedPopupMenuItem(
            value: i,
            checked: i == current,
            child: Text(
              d.all
                  ? 'All displays (${d.width} × ${d.height})'
                  : 'Display ${i + 1} (${d.width} × ${d.height})'
                        '${d.primary ? ', primary' : ''}',
            ),
          ),
      ],
    );
  }
}
