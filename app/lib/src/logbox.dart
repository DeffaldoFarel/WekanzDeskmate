import 'package:material_ui/material_ui.dart';

import 'wk/theme.dart';

/// `LogBox` / `LogLine` from the Wekanz Design System: a quiet mono log
/// block used for the session HUD chips (fps, bitrate, host line). It is
/// drawn on `foreground` so it reads over the black video surface; text is
/// 12px Geist Mono in `background` (inverted, like a Tooltip).
class WkLogBox extends StatelessWidget {
  const WkLogBox({
    super.key,
    required this.children,
    this.padding = const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
  });

  final List<Widget> children;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    return Container(
      padding: padding,
      decoration: BoxDecoration(
        color: c.foreground.withValues(alpha: 0.78),
        borderRadius: BorderRadius.zero,
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: children,
      ),
    );
  }
}

/// One mono-caption line inside a [WkLogBox].
class WkLogLine extends StatelessWidget {
  const WkLogLine(this.text, {super.key, this.color});

  final String text;
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    return Text(
      text,
      maxLines: 2,
      overflow: TextOverflow.ellipsis,
      style: WkText.monoCaption(c, color: color ?? c.background),
    );
  }
}
