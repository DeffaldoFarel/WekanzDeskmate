import 'dart:math';

import 'package:material_ui/material_ui.dart';

/// Trackpad-style touch surface (F2-7: V-7).
///
/// - one-finger drag → relative pointer movement (MOVE_REL), no absolute jump
/// - tap → left click at the pointer's current position
/// - two-finger drag → wheel scroll (multiples of 120)
/// - two-finger pinch → zoom the *local* view (1×–4×, like [RemoteSurface]);
///   moving the fingers while pinching pans it. Each two-finger gesture picks
///   one of scroll or zoom when it starts: spreading the fingers is a pinch,
///   moving them together is a scroll.
///
/// While zoomed in, the view follows the pointer. The host never says where its
/// pointer is, so a one-finger drag then keeps the position here and sends it
/// as an absolute MOVE; it starts in the middle of what is visible.
class TrackpadSurface extends StatefulWidget {
  const TrackpadSurface({
    super.key,
    required this.child,
    required this.hostWidth,
    required this.hostHeight,
    required this.onMoveRel,
    required this.onMove,
    required this.onButton,
    required this.onScroll,
  });

  final Widget child;

  /// Size of the picture being shown. It is drawn as large as fits the surface
  /// (letterboxed), and the gain is set so that a finger travels as far over
  /// the picture as the pointer does: a drag across the picture crosses the
  /// whole display, whatever its shape and however the phone is held.
  final int hostWidth;
  final int hostHeight;

  /// Relative movement in host pixels.
  final void Function(int dx, int dy) onMoveRel;

  /// Absolute position in normalised picture coordinates (0..=65535), used
  /// while zoomed in.
  final void Function(int nx, int ny) onMove;

  /// Left button press (`true`) / release (`false`).
  final void Function(bool down) onButton;

  /// Wheel delta, multiples of 120 (negative = up).
  final void Function(int vertical) onScroll;

  @override
  State<TrackpadSurface> createState() => TrackpadSurfaceState();
}

class TrackpadSurfaceState extends State<TrackpadSurface> {
  double _width = 1;
  double _height = 1;
  double _fracX = 0;
  double _fracY = 0;
  double _scrollAcc = 0;

  // Local zoom (pinch). The host never sees it.
  static const double _minZoom = 1.0;
  static const double _maxZoom = 4.0;
  static const double _pinchSlop = 0.06; // scale change that makes a pinch
  static const double _scrollSlop = 12; // focal travel that makes a scroll
  static const double _followMargin = 48; // pointer's distance from the edge
  double _zoom = 1.0;
  Offset _offset = Offset.zero;
  double _zoomAtStart = 1.0;
  Offset _offsetAtStart = Offset.zero;
  Offset _focalAtStart = Offset.zero;
  _TwoFinger _twoFinger = _TwoFinger.undecided;

  /// The pointer while zoomed, as fractions of the picture; `null` until the
  /// first drag, and again once the view is back to 1×.
  Offset? _cursor;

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

  /// Pixels on the host per gesture pixel: one over the scale at which the
  /// picture is drawn. (Measuring against the width of the surface made the
  /// pointer three times slower on a portrait display with the phone held
  /// sideways.)
  @visibleForTesting
  double get gain =>
      (widget.hostWidth > 0 && widget.hostHeight > 0
          ? max(widget.hostWidth / _width, widget.hostHeight / _height)
          : 1.0) /
      _zoom;

  /// Current local zoom factor (1.0 = whole picture).
  @visibleForTesting
  double get zoom => _zoom;

  Offset _clampOffset(Offset offset, double zoom) {
    if (zoom <= _minZoom) return Offset.zero;
    final maxX = _width * (zoom - 1) / 2;
    final maxY = _height * (zoom - 1) / 2;
    return Offset(offset.dx.clamp(-maxX, maxX), offset.dy.clamp(-maxY, maxY));
  }

  /// The picture as drawn at 1× (letterboxed in the surface).
  Size get _picture {
    if (widget.hostWidth <= 0 || widget.hostHeight <= 0) {
      return Size(_width, _height);
    }
    final s = min(_width / widget.hostWidth, _height / widget.hostHeight);
    return Size(widget.hostWidth * s, widget.hostHeight * s);
  }

  /// One-finger drag while zoomed: move the tracked pointer by the finger's
  /// travel over the enlarged picture, then pan so it stays in view.
  void _moveZoomed(Offset delta) {
    final picture = _picture;
    final drawn = Size(picture.width * _zoom, picture.height * _zoom);
    // Where a fraction of the picture sits, relative to the surface centre.
    Offset onScreen(Offset f) =>
        _offset +
        Offset((f.dx - 0.5) * drawn.width, (f.dy - 0.5) * drawn.height);

    var from = _cursor;
    final seen = from == null ? null : onScreen(from);
    if (seen == null ||
        seen.dx.abs() > _width / 2 ||
        seen.dy.abs() > _height / 2) {
      // Not tracked yet, or panned out of view: start where the user looks.
      from = Offset(
        (0.5 - _offset.dx / drawn.width).clamp(0.0, 1.0),
        (0.5 - _offset.dy / drawn.height).clamp(0.0, 1.0),
      );
    }
    final next = Offset(
      (from!.dx + delta.dx / drawn.width).clamp(0.0, 1.0),
      (from.dy + delta.dy / drawn.height).clamp(0.0, 1.0),
    );
    _cursor = next;

    final at = onScreen(next);
    final limitX = _width / 2 - min(_followMargin, _width / 4);
    final limitY = _height / 2 - min(_followMargin, _height / 4);
    final pan = Offset(
      at.dx.clamp(-limitX, limitX) - at.dx,
      at.dy.clamp(-limitY, limitY) - at.dy,
    );
    if (pan != Offset.zero) {
      setState(() => _offset = _clampOffset(_offset + pan, _zoom));
    }
    widget.onMove((next.dx * 65535).round(), (next.dy * 65535).round());
  }

  void _onScaleStart(ScaleStartDetails details) {
    // The recognizer starts again whenever a finger is added or lifted, so a
    // two-finger start is the baseline for scale and pan.
    _twoFinger = _TwoFinger.undecided;
    _zoomAtStart = _zoom;
    _offsetAtStart = _offset;
    _focalAtStart = details.localFocalPoint;
  }

  void _onScaleUpdate(ScaleUpdateDetails details) {
    if (details.pointerCount >= 2) {
      if (_twoFinger == _TwoFinger.undecided) {
        if ((details.scale - 1).abs() > _pinchSlop) {
          _twoFinger = _TwoFinger.zoom;
        } else if ((details.localFocalPoint - _focalAtStart).distance >
            _scrollSlop) {
          _twoFinger = _TwoFinger.scroll;
        } else {
          return;
        }
      }
      if (_twoFinger == _TwoFinger.zoom) {
        final zoom = (_zoomAtStart * details.scale).clamp(_minZoom, _maxZoom);
        final pan = details.localFocalPoint - _focalAtStart;
        if (zoom <= _minZoom) _cursor = null;
        setState(() {
          _zoom = zoom;
          _offset = _clampOffset(_offsetAtStart + pan, zoom);
        });
        return;
      }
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
    if (_zoom > _minZoom) {
      _moveZoomed(details.focalPointDelta);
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
    _twoFinger = _TwoFinger.undecided;
    if (_zoom <= _minZoom && _offset != Offset.zero) {
      setState(() => _offset = Offset.zero);
    }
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
        _height = constraints.maxHeight > 0 ? constraints.maxHeight : 1;
        return Stack(
          clipBehavior: Clip.hardEdge,
          children: [
            Positioned.fill(
              child: Transform(
                alignment: Alignment.center,
                transform: Matrix4.identity()
                  ..translateByDouble(_offset.dx, _offset.dy, 0, 1)
                  ..scaleByDouble(_zoom, _zoom, 1, 1),
                child: widget.child,
              ),
            ),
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
            if (_zoom > 1.01)
              Positioned(
                right: 8,
                top: 8,
                child: IgnorePointer(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      color: Colors.black54,
                      borderRadius: BorderRadius.circular(12),
                    ),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 4,
                      ),
                      child: Text(
                        '${_zoom.toStringAsFixed(1)}×',
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 12,
                        ),
                      ),
                    ),
                  ),
                ),
              ),
          ],
        );
      },
    );
  }
}

/// What a two-finger gesture turned out to be.
enum _TwoFinger { undecided, scroll, zoom }
