import 'package:material_ui/material_ui.dart';

/// Touch surface over the remote video (F2-5: V-3 / V-12).
///
/// - tap → left click at that point (press + release, no movement)
/// - one-finger drag → press, move with the finger, release
/// - two-finger pinch → zoom the *local* view only (1×–4×); the host never
///   sees the pinch, so the desktop resolution stays what it is
///
/// Coordinates are normalised to 0..=65535 on each axis for the protocol.
class RemoteSurface extends StatefulWidget {
  const RemoteSurface({
    super.key,
    required this.child,
    required this.hostWidth,
    required this.hostHeight,
    required this.onMove,
    required this.onButton,
  });

  /// The video widget, laid out with [BoxFit.contain] inside this surface.
  final Widget child;

  /// Host display size in pixels (decides the video's aspect ratio).
  final int hostWidth;
  final int hostHeight;

  /// Move the host pointer to normalised coordinates (0..=65535).
  final void Function(int nx, int ny) onMove;

  /// Left button press (`true`) or release (`false`).
  final void Function(bool down) onButton;

  @override
  State<RemoteSurface> createState() => RemoteSurfaceState();
}

class RemoteSurfaceState extends State<RemoteSurface> {
  static const double _minZoom = 1.0;
  static const double _maxZoom = 4.0;

  double _zoom = 1.0;
  Offset _offset = Offset.zero;

  double _zoomAtStart = 1.0;
  Offset _offsetAtStart = Offset.zero;
  Offset _focalAtStart = Offset.zero;

  bool _pressing = false;
  bool _moved = false;
  Offset? _startPoint;
  Size _size = Size.zero;

  /// Current local zoom factor (1.0 = whole desktop, untouched).
  @visibleForTesting
  double get zoom => _zoom;

  Rect _videoRect(Size size) {
    final aspect = (widget.hostWidth > 0 && widget.hostHeight > 0)
        ? widget.hostWidth / widget.hostHeight
        : 16 / 9;
    final double w;
    final double h;
    if (size.width / size.height > aspect) {
      h = size.height;
      w = h * aspect;
    } else {
      w = size.width;
      h = w / aspect;
    }
    return Rect.fromLTWH(
      (size.width - w) / 2,
      (size.height - h) / 2,
      w,
      h,
    );
  }

  /// Surface point → normalised host coordinates (null outside the video).
  (int, int) _toNormalized(Offset surfacePoint) {
    final rect = _videoRect(_size);
    final center = Offset(_size.width / 2, _size.height / 2);
    // Undo the view transform: what the user touches is scaled + shifted.
    final untransformed =
        center + (surfacePoint - _offset - center) / _zoom;
    final fx = ((untransformed.dx - rect.left) / rect.width).clamp(0.0, 1.0);
    final fy = ((untransformed.dy - rect.top) / rect.height).clamp(0.0, 1.0);
    return ((fx * 65535).round(), (fy * 65535).round());
  }

  Offset _clampOffset(Offset offset, double zoom) {
    if (zoom <= _minZoom) return Offset.zero;
    final maxX = _size.width * (zoom - 1) / 2;
    final maxY = _size.height * (zoom - 1) / 2;
    return Offset(
      offset.dx.clamp(-maxX, maxX),
      offset.dy.clamp(-maxY, maxY),
    );
  }

  void _onScaleStart(ScaleStartDetails details) {
    _moved = false;
    if (details.pointerCount >= 2) {
      _zoomAtStart = _zoom;
      _offsetAtStart = _offset;
      _focalAtStart = details.localFocalPoint;
      _startPoint = null;
    } else {
      _startPoint = details.localFocalPoint;
    }
    // No button yet: a single-finger gesture might still become a pinch, so
    // the press is only sent once the finger actually moves (see _onScaleUpdate).
  }

  void _onScaleUpdate(ScaleUpdateDetails details) {
    if (details.pointerCount >= 2) {
      // Pinch zooms the local view only — release any held button first.
      if (_pressing) {
        _pressing = false;
        widget.onButton(false);
      }
      _zoomAtStart = _zoomAtStart == 0 ? _zoom : _zoomAtStart;
      final zoom = (_zoomAtStart * details.scale).clamp(_minZoom, _maxZoom);
      final pan = details.localFocalPoint - _focalAtStart;
      setState(() {
        _zoom = zoom;
        _offset = _clampOffset(_offsetAtStart + pan, zoom);
      });
      return;
    }
    final (nx, ny) = _toNormalized(details.localFocalPoint);
    if (!_pressing) {
      // First real movement with one finger: this is a drag, press now.
      _moved = true;
      _pressing = true;
      widget.onButton(true);
    }
    widget.onMove(nx, ny);
  }

  void _onScaleEnd(ScaleEndDetails details) {
    if (_pressing) {
      _pressing = false;
      widget.onButton(false);
    } else if (!_moved && _startPoint != null && details.pointerCount == 0) {
      // One finger went down and up without moving: that is a tap → click.
      final (nx, ny) = _toNormalized(_startPoint!);
      widget.onMove(nx, ny);
      widget.onButton(true);
      widget.onButton(false);
    }
    _startPoint = null;
    _zoomAtStart = _zoom;
    _offsetAtStart = _offset;
    if (_zoom <= _minZoom) {
      setState(() {
        _zoom = _minZoom;
        _offset = Offset.zero;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        _size = Size(constraints.maxWidth, constraints.maxHeight);
        final rect = _videoRect(_size);
        return ClipRect(
          child: Stack(
            children: [
              Positioned.fill(
                child: Transform(
                  alignment: Alignment.center,
                  transform: Matrix4.identity()
                    ..translateByDouble(_offset.dx, _offset.dy, 0, 1)
                    ..scaleByDouble(_zoom, _zoom, 1, 1),
                  child: Stack(
                    children: [
                      Positioned.fromRect(rect: rect, child: widget.child),
                    ],
                  ),
                ),
              ),
              Positioned.fill(
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onScaleStart: _onScaleStart,
                  onScaleUpdate: _onScaleUpdate,
                  onScaleEnd: _onScaleEnd,
                ),
              ),
              if (_zoom > 1.01)
                Positioned(
                  right: 8,
                  top: 8,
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
            ],
          ),
        );
      },
    );
  }
}
