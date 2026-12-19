import 'package:material_ui/material_ui.dart';

/// Mobile density for the Wekanz Design System.
///
/// The design system is sized for desktop (body 14px, controls 32px, a 4px
/// unit). On a phone that is too small to read and to touch, so the whole UI
/// is drawn [factor] times larger: every token keeps its ratio to the others
/// (body 17.5, controls 40, unit 5), only the density changes. Nothing is
/// rescaled by hand.
abstract final class WkScale {
  /// Phone density: body 14 → 17.5, default control 32 → 40 (touch size).
  static const double mobile = 1.25;
}

/// Lays [child] out on a screen [factor] times smaller and paints it
/// [factor] times larger, so every logical pixel of the design system becomes
/// [factor] screen pixels. Touch positions, the keyboard inset and system
/// paddings are scaled with it.
class WkScaled extends StatelessWidget {
  const WkScaled({super.key, required this.factor, required this.child});

  final double factor;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    if (factor == 1) return child;
    final mq = MediaQuery.of(context);
    final size = mq.size / factor;
    return MediaQuery(
      data: mq.copyWith(
        size: size,
        devicePixelRatio: mq.devicePixelRatio * factor,
        padding: mq.padding / factor,
        viewPadding: mq.viewPadding / factor,
        viewInsets: mq.viewInsets / factor,
        systemGestureInsets: mq.systemGestureInsets / factor,
      ),
      child: FittedBox(
        fit: BoxFit.fill,
        alignment: Alignment.topLeft,
        child: SizedBox(width: size.width, height: size.height, child: child),
      ),
    );
  }
}
