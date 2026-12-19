import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// Frame `codec` values from the host (protocol §5.3).
abstract final class VideoCodec {
  static const h264 = 0;
  static const jpeg = 3;
}

/// Dart side of the Android H.264 decoder (ADR-0009): frames go to
/// `MediaCodec` over the `deskmate/video` channel and the pictures come back
/// as a Flutter [Texture] ([textureId]), never as bytes.
///
/// Frames must be fed in arrival order and none may be skipped; the native
/// side drops predicted frames until the first IDR after (re)starting.
/// When the native decoder fails, [failed] turns true and [onFailure] runs
/// once: the session then reconnects without H.264 (MJPEG).
class H264Decoder extends ChangeNotifier {
  H264Decoder({MethodChannel? channel, this.onFailure, this.onKeyframeNeeded})
    : _channel = channel ?? defaultChannel {
    _channel.setMethodCallHandler(_onNativeCall);
  }

  static const defaultChannel = MethodChannel('deskmate/video');

  final MethodChannel _channel;

  /// Called once, with the native error text, when decoding failed.
  final void Function(String reason)? onFailure;

  /// The native decoder restarted (new surface) and needs an IDR.
  final VoidCallback? onKeyframeNeeded;

  int? _textureId;
  int _width = 0;
  int _height = 0;
  bool _failed = false;
  bool _rendered = false;
  bool _disposed = false;

  /// Texture showing the decoded pictures; `null` until the decoder exists.
  int? get textureId => _textureId;

  /// Size of the stream being decoded.
  int get width => _width;
  int get height => _height;

  /// The decoder failed; stop feeding it.
  bool get failed => _failed;

  /// At least one picture reached the texture.
  bool get rendered => _rendered;

  /// Whether this phone can decode H.264 at all. Any channel error (e.g. no
  /// native side, as in tests or on Windows) counts as "no".
  static Future<bool> supported({MethodChannel? channel}) async {
    try {
      return await (channel ?? defaultChannel).invokeMethod<bool>(
            'supported',
          ) ??
          false;
    } catch (_) {
      return false;
    }
  }

  /// Hand one access unit to the decoder. A size change (re)starts the
  /// decoder for the new size on the same texture; the host sends an IDR
  /// with every new size.
  void feed({
    required Uint8List data,
    required int width,
    required int height,
    required int tsUs,
    required bool keyframe,
  }) {
    if (_failed || _disposed) return;
    if (width != _width || height != _height) {
      _width = width;
      _height = height;
      _channel
          .invokeMethod<int>('create', {'width': width, 'height': height})
          .then((id) {
            if (_disposed || id == null) return;
            if (_textureId != id) {
              _textureId = id;
              notifyListeners();
            }
          }, onError: _fail);
    }
    _channel
        .invokeMethod<int>('decode', {
          'data': data,
          'tsUs': tsUs,
          'keyframe': keyframe,
        })
        .then((rendered) {
          if (_disposed || _rendered || (rendered ?? 0) == 0) return;
          _rendered = true;
          notifyListeners();
        }, onError: _fail);
  }

  void _fail(Object error) {
    if (_failed || _disposed) return;
    _failed = true;
    final reason = error is PlatformException
        ? (error.message ?? error.code)
        : error.toString();
    notifyListeners();
    // Last: the handler may dispose this decoder.
    onFailure?.call(reason);
  }

  Future<dynamic> _onNativeCall(MethodCall call) async {
    if (call.method == 'keyframe' && !_disposed) {
      onKeyframeNeeded?.call();
    }
    return null;
  }

  @override
  void dispose() {
    _disposed = true;
    _channel.setMethodCallHandler(null);
    unawaited(_channel.invokeMethod<void>('release').catchError((Object _) {}));
    super.dispose();
  }
}

/// The decoded H.264 picture, letterboxed like [BoxFit.contain] so touch
/// mapping matches the JPEG path ([RemoteVideo]).
class H264View extends StatelessWidget {
  const H264View({super.key, required this.decoder, this.placeholder});

  final H264Decoder decoder;

  /// Shown until the first picture is decoded.
  final Widget? placeholder;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: decoder,
      builder: (context, _) {
        final id = decoder.textureId;
        if (id == null || !decoder.rendered || decoder.height == 0) {
          return placeholder ??
              const Center(child: Text('waiting for first frame…'));
        }
        return Center(
          child: AspectRatio(
            aspectRatio: decoder.width / decoder.height,
            child: Texture(textureId: id, filterQuality: FilterQuality.medium),
          ),
        );
      },
    );
  }
}
