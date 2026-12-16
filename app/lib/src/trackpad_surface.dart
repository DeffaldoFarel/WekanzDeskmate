import 'package:material_ui/material_ui.dart';

/// Trackpad-style touch surface (F2-7: V-7).
///
/// - one-finger drag → relative pointer movement (MOVE_REL), no absolute jump
/// - tap → left click at the pointer's current position
/// - two-finger drag → wheel scroll (multiples of 120)
class TrackpadSurface extends StatefulWidget {
  const TrackpadSurface({
    super.key,
    required this.child,
    required this.hostWidth,
    required this.onMoveRel,
    required this.onButton,
    required this.onScroll,
  });

  final Widget child;

  /// Host display width; sets the gain so a drag across the surface crosses
  /// the whole host desktop.
  final int hostWidth;

  /// Relative movement in host pixels.
  final void Function(int dx, int dy) onMoveRel;

  /// Left button press (`true`) / release (`false`).
  final void Function(bool down) onButton;

  /// Wheel delta, multiples of 120 (negative = up).
  final void Function(int vertical) onScroll;

  @override
  State<TrackpadSurface> createState() => TrackpadSurfaceState();
}

class TrackpadSurfaceState extends State<TrackpadSurface> {
  double _width = 1;
  double _fracX = 0;
  double _fracY = 0;
  double _scrollAcc = 0;
  bool _moved = false;

  /// Pixels on the host per gesture pixel.
  @visibleForTesting
  double get gain => widget.hostWidth > 0 ? widget.hostWidth / _width : 1.0;

  void _onScaleStart(ScaleStartDetails details) {
    _moved = false;
  }

  void _onScaleUpdate(ScaleUpdateDetails details) {
    if (details.pointerCount >= 2) {
      // Two fingers: scroll (one wheel notch = 120 per ~36 device pixels).
      _scrollAcc += details.focalPointDelta.dy;
      const notch = 36.0;
      while (_scrollAcc.abs() >= notch) {
        final dir = _scrollAcc.isNegative ? -1 : 1;
        _scrollAcc -= dir * notch;
        widget.onScroll(-dir * 120);
      }
      return;
    }
    _moved = true;
    _fracX += details.focalPointDelta.dx * gain;
    _fracY += details.focalPointDelta.dy * gain;
    final dx = _fracX.truncate();
    final dy = _fracY.truncate();
    if (dx == 0 && dy == 0) return;
    _fracX -= dx;
    _fracY -= dy;
    widget.onMoveRel(dx, dy);
  }

  void _onScaleEnd(ScaleEndDetails details) {
    if (!_moved && details.pointerCount == 0) {
      // Tap: click at the pointer's current position.
      widget.onButton(true);
      widget.onButton(false);
    }
    _scrollAcc = 0;
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        _width = constraints.maxWidth > 0 ? constraints.maxWidth : 1;
        return Stack(
          children: [
            Positioned.fill(child: widget.child),
            Positioned.fill(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onScaleStart: _onScaleStart,
                onScaleUpdate: _onScaleUpdate,
                onScaleEnd: _onScaleEnd,
              ),
            ),
          ],
        );
      },
    );
  }
}
