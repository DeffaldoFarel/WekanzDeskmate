import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';

/// Paints the latest whole JPEG frame from the host (V-2).
///
/// Decoding happens outside the build path; when frames arrive faster than
/// they decode, only the newest one is decoded next (latest wins, no queue
/// that would fall behind).
class RemoteVideo extends StatefulWidget {
  const RemoteVideo({super.key, required this.jpeg, this.onDecoded});

  /// Latest whole JPEG frame; `null` keeps the placeholder.
  final Uint8List? jpeg;

  /// Called after a frame was decoded, with its decode time in milliseconds.
  final void Function(ui.Image image, int decodeMs)? onDecoded;

  @override
  State<RemoteVideo> createState() => _RemoteVideoState();
}

class _RemoteVideoState extends State<RemoteVideo> {
  ui.Image? _image;
  Uint8List? _pending;
  bool _decoding = false;

  @override
  void initState() {
    super.initState();
    // The first frame can arrive before the session UI is built: the widget is
    // then created with a non-null jpeg and didUpdateWidget never fires for it.
    // Decode it here so the viewer never sits on "waiting for first frame…" until the
    // host happens to change something on screen (F2-10b).
    final jpeg = widget.jpeg;
    if (jpeg != null) {
      _pending = jpeg;
      _drain();
    }
  }

  @override
  void didUpdateWidget(covariant RemoteVideo oldWidget) {
    super.didUpdateWidget(oldWidget);
    final jpeg = widget.jpeg;
    if (jpeg != null && !identical(jpeg, oldWidget.jpeg)) {
      _pending = jpeg;
      if (!_decoding) {
        _drain();
      }
    }
  }

  Future<void> _drain() async {
    _decoding = true;
    while (_pending != null) {
      final bytes = _pending!;
      _pending = null;
      final sw = Stopwatch()..start();
      ui.Codec? codec;
      try {
        codec = await ui.instantiateImageCodec(bytes);
        final frame = await codec.getNextFrame();
        final image = frame.image;
        if (!mounted) {
          image.dispose();
          return;
        }
        final old = _image;
        setState(() => _image = image);
        if (old != null) {
          WidgetsBinding.instance.addPostFrameCallback((_) => old.dispose());
        }
        widget.onDecoded?.call(image, sw.elapsedMilliseconds);
      } catch (_) {
        // A malformed frame is ignored; the next one replaces it.
      } finally {
        codec?.dispose();
      }
    }
    _decoding = false;
  }

  @override
  Widget build(BuildContext context) {
    final image = _image;
    if (image == null) {
      return const Center(child: Text('waiting for first frame…'));
    }
    return RawImage(
      image: image,
      fit: BoxFit.contain,
      filterQuality: FilterQuality.medium,
    );
  }
}
