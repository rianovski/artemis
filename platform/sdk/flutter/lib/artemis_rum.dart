library;

import 'dart:async';
import 'dart:convert';
import 'dart:isolate';
import 'dart:io' as io;
import 'dart:ui';

import 'package:dio/dio.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:http/http.dart' as http;

part 'src/io_transport.dart';
part 'src/replay.dart';

/// A connection to one host-installed native client; stores no upload queue.
class ArtemisRum {
  ArtemisReplayController replayController({
    int maxNodes = 512,
    int maxFrames = 30,
  }) {
    if (maxNodes < 1 || maxNodes > 1024 || maxFrames < 1 || maxFrames > 60) {
      throw ArgumentError('Replay bounds exceeded');
    }
    return ArtemisReplayController._(this, maxNodes, maxFrames);
  }

  ArtemisRum._(this._channel, this.maxPending);
  final MethodChannel _channel;
  final int maxPending;
  String _lease = '';
  Set<String> _labels = {}, _keys = {}, _traceOrigins = {};
  bool _nativeNetwork = true;
  int _generation = 0, _pending = 0, _controls = 0;
  bool _reserved = false, _disposed = false;
  final Set<VoidCallback> _resources = {};

  static Future<ArtemisRum> connect({
    MethodChannel channel = const MethodChannel('io.artemis/rum'),
    int maxPending = 64,
  }) async {
    if (maxPending < 1 || maxPending > 256) {
      throw ArgumentError.value(maxPending, 'maxPending');
    }
    final rum = ArtemisRum._(channel, maxPending);
    rum._read(await channel.invokeMethod<String>('state'));
    return rum;
  }

  bool get enabled => !_disposed && _lease.isNotEmpty;
  void _read(String? json) {
    if (json == null || json.length > 65536) {
      throw const FormatException('Native state rejected');
    }
    final value = jsonDecode(json) as Map<String, dynamic>;
    final labels = (value['labels'] as List).cast<String>();
    final keys = (value['metricKeys'] as List).cast<String>();
    if (labels.length > 256 || keys.length > 32) {
      throw const FormatException('Native policy rejected');
    }
    _labels = labels.toSet();
    _keys = keys.toSet();
    _nativeNetwork = value['nativeNetwork'] == true;
    final origins = (value['traceOrigins'] as List? ?? const []).cast<String>();
    if (origins.length > 64) {
      throw const FormatException('Native origin policy rejected');
    }
    _traceOrigins = origins.toSet();
    _lease = value['enabled'] == true ? value['lease'] as String : '';
  }

  void _fence() {
    _generation++;
    _lease = '';
    final resources = _resources.toList();
    _resources.clear();
    for (final close in resources) {
      close();
    }
  }

  Future<bool> _control(String method, [bool? value]) async {
    if (_disposed) return false;
    _fence();
    final generation = _generation;
    final reserved = method == 'resetAccount' || value == false;
    final useReserved = _controls >= 16;
    if (useReserved && (!reserved || _reserved)) return false;
    if (useReserved) {
      _reserved = true;
    }
    _controls++;
    try {
      final state = await _channel.invokeMethod<String>(method, value);
      if (_disposed || generation != _generation) return false;
      _read(state);
      return true;
    } on PlatformException {
      return false;
    } finally {
      _controls--;
      if (useReserved) _reserved = false;
    }
  }

  Future<bool> setConsent(bool enabled) => _control('consent', enabled);
  Future<bool> resetAccount() => _control('resetAccount');
  void dispose() {
    _fence();
    _disposed = true;
  }

  Future<bool> _capture(
    String token,
    int generation,
    String kind,
    String label, [
    Map<String, double> metrics = const {},
  ]) async {
    if (!enabled ||
        token != _lease ||
        generation != _generation ||
        !_labels.contains(label) ||
        metrics.length > 32 ||
        metrics.entries.any(
          (e) => !_keys.contains(e.key) || !e.value.isFinite,
        ) ||
        _pending >= maxPending) {
      return false;
    }
    // Copy only bounded policy-approved numeric values before crossing the channel.
    final args = <String, Object>{
      'lease': token,
      'kind': kind,
      'label': label,
      'keys': metrics.keys.toList(),
      'values': metrics.values.toList(),
    };
    _pending++;
    try {
      return await _channel.invokeMethod<bool>('capture', args) ?? false;
    } on PlatformException {
      return false;
    } finally {
      _pending--;
    }
  }

  Future<bool> screen(String label) =>
      _capture(_lease, _generation, 'view', label);
  Future<bool> action(String label) =>
      _capture(_lease, _generation, 'action', label);
  Future<bool> error(String staticCode) =>
      _capture(_lease, _generation, 'error', staticCode);
  Future<bool> metric(String label, String key, double value) =>
      _capture(_lease, _generation, 'vital', label, {key: value});
  Future<bool> custom(String label, Map<String, double> metrics) =>
      _capture(_lease, _generation, 'custom', label, metrics);

  Future<bool> flush() async {
    if (!enabled || _pending >= maxPending) return false;
    _pending++;
    try {
      return await _channel.invokeMethod<bool>('flush') ?? false;
    } on PlatformException {
      return false;
    } finally {
      _pending--;
    }
  }

  Future<Map<String, num>> stats() async {
    if (_disposed || _pending >= maxPending) return const {};
    _pending++;
    try {
      final json = await _channel.invokeMethod<String>('stats');
      if (json == null || json.length > 2048) return const {};
      final data = jsonDecode(json) as Map<String, dynamic>;
      return {
        for (final key in [
          'queued',
          'bytes',
          'dropped',
          'sent',
          'retries',
          'failures',
        ])
          if (data[key] is num) key: data[key] as num,
      };
    } on PlatformException {
      return const {};
    } finally {
      _pending--;
    }
  }

  VoidCallback _attach(VoidCallback close) {
    if (!enabled || _resources.length >= 32) {
      close();
      return () {};
    }
    var active = true;
    void detach() {
      if (active) {
        active = false;
        _resources.remove(detach);
        close();
      }
    }

    _resources.add(detach);
    return detach;
  }

  VoidCallback lifecycle({
    String foreground = 'foreground',
    String background = 'background',
  }) {
    final observer = _RumLifecycle(
      this,
      _lease,
      _generation,
      _labels.contains(foreground) ? foreground : '',
      _labels.contains(background) ? background : '',
    );
    WidgetsBinding.instance.addObserver(observer);
    return _attach(() => WidgetsBinding.instance.removeObserver(observer));
  }

  NavigatorObserver navigator() => _RumNavigator(this, _lease, _generation);

  /// Installs opt-in hooks. Existing handlers retain ownership of presentation.
  VoidCallback frameworkErrors({String code = 'framework_error'}) {
    final token = _lease, generation = _generation;
    final safeCode = _labels.contains(code) ? code : '';
    final previous = FlutterError.onError;
    void handler(FlutterErrorDetails details) {
      unawaited(_capture(token, generation, 'error', safeCode));
      previous?.call(details);
    }

    FlutterError.onError = handler;
    return _attach(() {
      if (FlutterError.onError == handler) FlutterError.onError = previous;
    });
  }

  VoidCallback asyncErrors({String code = 'async_error'}) {
    final token = _lease, generation = _generation;
    final safeCode = _labels.contains(code) ? code : '';
    final previous = PlatformDispatcher.instance.onError;
    bool handler(Object error, StackTrace stack) {
      unawaited(_capture(token, generation, 'error', safeCode));
      return previous?.call(error, stack) ?? false;
    }

    PlatformDispatcher.instance.onError = handler;
    return _attach(() {
      if (PlatformDispatcher.instance.onError == handler) {
        PlatformDispatcher.instance.onError = previous;
      }
    });
  }

  /// Adds a listener to an explicitly supplied isolate; raw payload is discarded.
  VoidCallback isolateErrors(Isolate isolate, {String code = 'isolate_error'}) {
    final token = _lease, generation = _generation;
    final safeCode = _labels.contains(code) ? code : '';
    final port = ReceivePort();
    final subscription = port.listen((_) {
      unawaited(_capture(token, generation, 'error', safeCode));
    });
    isolate.addErrorListener(port.sendPort);
    return _attach(() {
      isolate.removeErrorListener(port.sendPort);
      unawaited(subscription.cancel());
      port.close();
    });
  }

  VoidCallback frameTimings({String label = 'timing'}) {
    final token = _lease, generation = _generation;
    final safeLabel = _labels.contains(label) ? label : '';
    void timings(List<FrameTiming> frames) {
      // Aggregate each bounded callback to two actual engine measurements.
      if (frames.isEmpty) return;
      final batch = frames.take(120).toList();
      final build =
          batch.fold<int>(
            0,
            (sum, frame) => sum + frame.buildDuration.inMicroseconds,
          ) /
          batch.length /
          1000;
      final raster =
          batch.fold<int>(
            0,
            (sum, frame) => sum + frame.rasterDuration.inMicroseconds,
          ) /
          batch.length /
          1000;
      unawaited(
        _capture(token, generation, 'vital', safeLabel, {
          'flutter.build_ms': build,
        }),
      );
      unawaited(
        _capture(token, generation, 'vital', safeLabel, {
          'flutter.raster_ms': raster,
        }),
      );
    }

    WidgetsBinding.instance.addTimingsCallback(timings);
    return _attach(
      () => WidgetsBinding.instance.removeTimingsCallback(timings),
    );
  }

  /// Explicit IO terminal transport: automatic redirects are disabled internally.
  http.Client tracingHttpClient({
    required String route,
    io.HttpClient? client,
  }) => _TracingHttpClient(
    _TraceIoTransport(this, route, client ?? io.HttpClient()),
  );

  HttpClientAdapter tracingDioAdapter({
    required String route,
    io.HttpClient? client,
  }) => _TracingDioAdapter(
    _TraceIoTransport(this, route, client ?? io.HttpClient()),
  );

  Future<_NetworkCapture?> _prepareNetwork(
    Uri uri,
    String route,
    String token,
    int generation,
  ) async {
    if (!enabled ||
        token != _lease ||
        generation != _generation ||
        _nativeNetwork ||
        !_labels.contains(route) ||
        uri.scheme != 'https' ||
        uri.userInfo.isNotEmpty ||
        _pending >= maxPending) {
      return null;
    }
    final origin = Uri(
      scheme: 'https',
      host: uri.host.toLowerCase(),
      port: uri.port == 443 ? null : uri.port,
    ).origin;
    if (!_traceOrigins.contains(origin)) return null;
    _pending++;
    try {
      final value = await _channel.invokeMethod<String>('networkPrepare', {
        'lease': token,
        'origin': origin,
        'route': route,
      });
      if (value == null ||
          value.length > 1024 ||
          token != _lease ||
          generation != _generation) {
        return null;
      }
      final data = jsonDecode(value) as Map<String, dynamic>;
      final handle = data['handle'], parent = data['traceparent'];
      if (handle is! String ||
          handle.length > 64 ||
          parent is! String ||
          !RegExp(r'^00-[a-f0-9]{32}-[a-f0-9]{16}-01$').hasMatch(parent)) {
        return null;
      }
      return _NetworkCapture(handle, parent, token, generation);
    } on PlatformException {
      return null;
    } finally {
      _pending--;
    }
  }

  Future<void> _completeNetwork(_NetworkCapture capture, int? status) async {
    if (!enabled ||
        capture.token != _lease ||
        capture.generation != _generation ||
        _pending >= maxPending) {
      return;
    }
    _pending++;
    try {
      await _channel.invokeMethod<bool>('networkComplete', {
        'lease': capture.token,
        'handle': capture.handle,
        'status': status,
      });
    } on PlatformException {
      /* Telemetry completion does not alter the application response. */
    } finally {
      _pending--;
    }
  }

  http.Client httpClient(http.Client inner, {required String route}) =>
      _RumHttp(this, inner, route);
  Interceptor dioInterceptor({required String route}) => _RumDio(this, route);
}

class _RumLifecycle extends WidgetsBindingObserver {
  _RumLifecycle(
    this.rum,
    this.token,
    this.generation,
    this.foreground,
    this.background,
  );
  final ArtemisRum rum;
  final String token, foreground, background;
  final int generation;
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed ||
        state == AppLifecycleState.paused) {
      unawaited(
        rum._capture(
          token,
          generation,
          'lifecycle',
          state == AppLifecycleState.resumed ? foreground : background,
        ),
      );
    }
  }
}

class _RumNavigator extends NavigatorObserver {
  _RumNavigator(this.rum, this.token, this.generation);
  final ArtemisRum rum;
  final String token;
  final int generation;
  void _view(Route<dynamic>? route) {
    final label = route?.settings.name;
    if (label != null) {
      unawaited(rum._capture(token, generation, 'view', label));
    }
  }

  @override
  void didPush(Route<dynamic> route, Route<dynamic>? previousRoute) =>
      _view(route);
  @override
  void didPop(Route<dynamic> route, Route<dynamic>? previousRoute) =>
      _view(previousRoute);
  @override
  void didReplace({Route<dynamic>? newRoute, Route<dynamic>? oldRoute}) =>
      _view(newRoute);
}

class _RumHttp extends http.BaseClient {
  _RumHttp(this.rum, this.inner, String route)
    : route = rum._labels.contains(route) ? route : '',
      token = rum._lease,
      generation = rum._generation;
  final ArtemisRum rum;
  final http.Client inner;
  final String route, token;
  final int generation;
  @override
  Future<http.StreamedResponse> send(http.BaseRequest request) async {
    final watch = Stopwatch()..start();
    int? status;
    try {
      final response = await inner.send(request);
      status = response.statusCode;
      return response;
    } finally {
      if (!rum._nativeNetwork) {
        unawaited(
          rum._capture(token, generation, 'network', route, {
            'network.duration_ms': watch.elapsedMicroseconds / 1000,
            if (status != null) 'network.status': status.toDouble(),
          }),
        );
      }
    }
  }

  @override
  void close() => inner.close();
}

class _RumDio extends Interceptor {
  _RumDio(this.rum, String route)
    : route = rum._labels.contains(route) ? route : '',
      token = rum._lease,
      generation = rum._generation;
  final ArtemisRum rum;
  final String route, token;
  final int generation;
  final Expando<Stopwatch> _watches = Expando();
  @override
  void onRequest(RequestOptions options, RequestInterceptorHandler handler) {
    _watches[options] = Stopwatch()..start();
    handler.next(options);
  }

  void _finish(RequestOptions options, int? status) {
    final watch = _watches[options];
    _watches[options] = null;
    if (watch != null && !rum._nativeNetwork) {
      unawaited(
        rum._capture(token, generation, 'network', route, {
          'network.duration_ms': watch.elapsedMicroseconds / 1000,
          if (status != null) 'network.status': status.toDouble(),
        }),
      );
    }
  }

  @override
  void onResponse(
    Response<dynamic> response,
    ResponseInterceptorHandler handler,
  ) {
    _finish(response.requestOptions, response.statusCode);
    handler.next(response);
  }

  @override
  void onError(DioException err, ErrorInterceptorHandler handler) {
    _finish(err.requestOptions, err.response?.statusCode);
    handler.next(err);
  }
}
