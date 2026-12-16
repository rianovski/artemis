part of '../artemis_rum.dart';

class _ReplayTraversalLimit implements Exception {
  const _ReplayTraversalLimit();
}

/// Captures masked layout checkpoints from an explicitly mounted boundary.
class ArtemisReplayController extends WidgetsBindingObserver {
  ArtemisReplayController._(this._rum, this.maxNodes, this.maxFrames)
    : _token = _rum._lease,
      _generation = _rum._generation {
    _detach = _rum._attach(dispose);
    if (!_disposed) WidgetsBinding.instance.addObserver(this);
  }
  final ArtemisRum _rum;
  final String _token;
  final int _generation, maxNodes, maxFrames;
  final _watch = Stopwatch()..start();
  final List<Map<String, Object>> _frames = [];
  final List<int> _frameSizes = [];
  int _retainedBytes = 0;
  VoidCallback? _detach;
  bool _consent = false, _disposed = false;
  bool _capturing = false;
  Future<bool>? _verification;
  int _sequence = 0, _lastCapture = -500;
  bool get enabled =>
      !_disposed &&
      _consent &&
      _rum.enabled &&
      _token == _rum._lease &&
      _generation == _rum._generation;

  /// Replay has a separate consent decision and starts denied.
  void setConsent(bool granted) {
    _clear();
    _consent = granted && !_disposed;
  }

  Future<List<Map<String, Object>>> takeFrames() async {
    final result = await _verifyNativeLease()
        ? List<Map<String, Object>>.of(_frames)
        : <Map<String, Object>>[];
    _clear();
    return result;
  }

  Future<bool> _verifyNativeLease() =>
      _verification ??= _verify().whenComplete(() {
        _verification = null;
      });

  Future<bool> _verify() async {
    if (!enabled || _rum._pending >= _rum.maxPending) return false;
    _rum._pending++;
    try {
      final raw = await _rum._channel
          .invokeMethod<String>('state')
          .timeout(const Duration(milliseconds: 100));
      if (raw == null || raw.length > 65536) throw const FormatException();
      final state = jsonDecode(raw) as Map<String, dynamic>;
      if (state['enabled'] != true || state['lease'] != _token) {
        dispose();
        return false;
      }
      return enabled;
    } catch (_) {
      dispose();
      return false;
    } finally {
      _rum._pending--;
    }
  }

  void _clear() {
    _frames.clear();
    _frameSizes.clear();
    _retainedBytes = 0;
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _consent = false;
    _clear();
    _watch.stop();
    WidgetsBinding.instance.removeObserver(this);
    final detach = _detach;
    _detach = null;
    detach?.call();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.resumed) _clear();
  }

  Future<bool> _capture(BuildContext context) async {
    if (_capturing) return false;
    _capturing = true;
    try {
      return await _captureVerified(context);
    } finally {
      _capturing = false;
    }
  }

  Future<bool> _captureVerified(BuildContext context) async {
    final lifecycle = WidgetsBinding.instance.lifecycleState;
    if (lifecycle != null && lifecycle != AppLifecycleState.resumed) {
      return false;
    }
    if (!enabled || _watch.elapsedMilliseconds - _lastCapture < 500) {
      return false;
    }
    if (!await _verifyNativeLease() || !context.mounted) return false;
    final root = context.findRenderObject();
    if (root is! RenderBox || !root.attached || !root.hasSize) return false;
    final viewport = root.size;
    final pixelRatio = View.of(context).devicePixelRatio;
    if (!pixelRatio.isFinite || pixelRatio <= 0 || pixelRatio > 16) {
      return false;
    }
    if (!viewport.width.isFinite ||
        !viewport.height.isFinite ||
        viewport.width <= 0 ||
        viewport.height <= 0 ||
        viewport.width > 100000 ||
        viewport.height > 100000) {
      return false;
    }
    final nodes = <Map<String, Object>>[];
    final seen = <RenderObject>{};
    var truncated = false;
    var visitedElements = 0;
    void visit(Element element, int? parent, int depth) {
      if (nodes.length >= maxNodes || depth > 64 || ++visitedElements > 4096) {
        throw const _ReplayTraversalLimit();
      }
      var ancestor = parent;
      if (element is RenderObjectElement ||
          element.widget is EditableText ||
          element.widget is AndroidView ||
          element.widget is UiKitView) {
        final render = element.findRenderObject();
        if (render is RenderBox &&
            render.attached &&
            render.hasSize &&
            seen.add(render)) {
          final offset = render.localToGlobal(Offset.zero, ancestor: root);
          final size = render.size;
          if (![
                offset.dx,
                offset.dy,
                size.width,
                size.height,
              ].every((value) => value.isFinite) ||
              offset.dx.abs() > 100000 ||
              offset.dy.abs() > 100000 ||
              size.width < 0 ||
              size.height < 0 ||
              size.width > 100000 ||
              size.height > 100000) {
            return;
          }
          final widget = element.widget;
          final kind = widget is EditableText
              ? 'input'
              : widget is RichText
              ? 'text'
              : widget is RawImage
              ? 'image'
              : widget is AndroidView || widget is UiKitView
              ? 'platform'
              : widget is Padding ||
                    widget is Align ||
                    widget is SizedBox ||
                    widget is Flex ||
                    widget is Stack ||
                    widget is ColoredBox ||
                    widget is ConstrainedBox
              ? 'box'
              : 'custom';
          ancestor = nodes.length + 1;
          nodes.add({
            'id': ancestor,
            'parent_id': ?parent,
            'kind': kind,
            'x': offset.dx,
            'y': offset.dy,
            'width': size.width,
            'height': size.height,
            'masked': true,
            if (widget is ColoredBox)
              'background_argb': widget.color.toARGB32(),
            'support': kind == 'box' ? 'geometry' : 'placeholder',
            if (kind != 'box')
              'placeholder_reason': kind == 'custom' || kind == 'platform'
                  ? 'unsupported'
                  : 'privacy',
          });
        }
      }
      element.visitChildren((child) => visit(child, ancestor, depth + 1));
    }

    try {
      visit(context as Element, null, 0);
    } on _ReplayTraversalLimit {
      truncated = true;
    }
    if (!enabled) return false;
    _lastCapture = _watch.elapsedMilliseconds;
    final frame = <String, Object>{
      'codec': 'artemis.mobile@1',
      'renderer': 'flutter',
      'type': 'checkpoint',
      'sequence': _sequence++,
      'timestamp_ms': _lastCapture,
      'viewport': {
        'width': viewport.width,
        'height': viewport.height,
        'pixel_ratio': pixelRatio,
      },
      'nodes': nodes,
      'truncated': truncated,
    };
    final frameBytes = utf8.encode(jsonEncode(frame)).length;
    if (frameBytes > 262144) return false;
    while (_frames.isNotEmpty &&
        (_frames.length >= maxFrames ||
            _retainedBytes + frameBytes > 2097152)) {
      _frames.removeAt(0);
      _retainedBytes -= _frameSizes.removeAt(0);
    }
    _frames.add(frame);
    _frameSizes.add(frameBytes);
    _retainedBytes += frameBytes;
    return true;
  }
}

/// Masks all content before retaining bounded geometry frames in [controller].
class ArtemisReplayBoundary extends StatefulWidget {
  const ArtemisReplayBoundary({
    super.key,
    required this.controller,
    required this.child,
  });
  final ArtemisReplayController controller;
  final Widget child;
  @override
  State<ArtemisReplayBoundary> createState() => _ReplayBoundaryState();
}

class _ReplayBoundaryState extends State<ArtemisReplayBoundary> {
  @override
  void initState() {
    super.initState();
    _observe();
  }

  void _observe() {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      widget.controller._capture(context);
      _observe();
    });
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
