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

  // Tap detection runs on raw pointer events (a Listener takes no part in the
  // gesture arena, so it cannot steal or lose against the drag/scroll
  // recognizers): one finger, little travel, short contact, never two fingers.
  int _pointers = 0;
  bool _multiTouch = false;
  Offset _downAt = Offset.zero;
  Duration _downTime = Duration.zero;
  double _travel = 0;
  static const double _tapSlop = 14;
  static const Duration _tapMax = Duration(milliseconds: 350);

  /// Pixels on the host per gesture pixel.
  @visibleForTesting
  double get gain => widget.hostWidth > 0 ? widget.hostWidth / _width : 1.0;

  void _onScaleStart(ScaleStartDetails details) {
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
    _scrollAcc = 0;
  }

  void _onPointerDown(PointerDownEvent e) {
    _pointers++;
    if (_pointers > 1) _multiTouch = true;
    if (_pointers == 1) {
      _multiTouch = false;
      _downAt = e.position;
      _downTime = e.timeStamp;
      _travel = 0;
    }
  }

  void _onPointerMove(PointerMoveEvent e) {
    if (_pointers == 1) {
      final d = (e.position - _downAt).distance;
      if (d > _travel) _travel = d;
    }
  }

  void _onPointerEnd(PointerEvent e, {required bool up}) {
    final wasLast = _pointers == 1;
    if (_pointers > 0) _pointers--;
    if (up &&
        wasLast &&
        !_multiTouch &&
        _travel <= _tapSlop &&
        e.timeStamp - _downTime <= _tapMax) {
      // Tap: click at the pointer current position.
      widget.onButton(true);
      widget.onButton(false);
    }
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
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: _onPointerDown,
                onPointerMove: _onPointerMove,
                onPointerUp: (e) => _onPointerEnd(e, up: true),
                onPointerCancel: (e) => _onPointerEnd(e, up: false),
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onScaleStart: _onScaleStart,
                  onScaleUpdate: _onScaleUpdate,
                  onScaleEnd: _onScaleEnd,
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}
