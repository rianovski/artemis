part of '../artemis_rum.dart';

class _NetworkCapture {
  _NetworkCapture(this.handle, this.traceparent, this.token, this.generation);
  final String handle, traceparent, token;
  final int generation;
}

class _IoResult {
  _IoResult(this.response, this.url, this.redirects, this.abort);
  final io.HttpClientResponse response;
  final Uri url;
  final List<RedirectRecord> redirects;
  final Future<void>? abort;
}

class _TransportTimeout implements Exception {
  _TransportTimeout(this.stage, this.duration);
  final String stage;
  final Duration duration;
}

class _TraceIoTransport {
  _TraceIoTransport(this.rum, String route, this.client)
    : route = rum._labels.contains(route) ? route : '',
      token = rum._lease,
      generation = rum._generation;
  final ArtemisRum rum;
  final io.HttpClient client;
  final String route, token;
  final int generation;
  bool closed = false;
  void close(bool force) {
    closed = true;
    client.close(force: force);
  }

  Future<_IoResult> send({
    required Uri uri,
    required String method,
    required Map<String, dynamic> headers,
    required Stream<List<int>> body,
    int? contentLength,
    bool followRedirects = true,
    int maxRedirects = 5,
    bool persistentConnection = true,
    bool preserveHeaderCase = false,
    Future<void>? abort,
    Duration? connectTimeout,
    Duration? sendTimeout,
    Duration? receiveTimeout,
  }) async {
    if (closed) throw StateError('Artemis HTTP transport is closed');
    final watch = Stopwatch()..start();
    var current = uri, verb = method;
    final outgoing = Map<String, dynamic>.of(headers);
    final capture =
        outgoing.keys.any((key) => key.toLowerCase() == 'traceparent')
        ? null
        : await rum
              ._prepareNetwork(uri, route, token, generation)
              .timeout(
                const Duration(milliseconds: 100),
                onTimeout: () => null,
              );
    if (capture != null) outgoing['traceparent'] = capture.traceparent;
    final redirects = <RedirectRecord>[];
    final visited = <Uri>{uri};
    var stream = body;
    var length = contentLength;
    int? status;
    var aborted = false;
    WeakReference<io.HttpClientRequest>? requestRef;
    abort?.then((_) {
      aborted = true;
      requestRef?.target?.abort(http.RequestAbortedException(uri));
    });
    try {
      while (true) {
        if (aborted) throw http.RequestAbortedException(uri);
        var opening = client.openUrl(verb, current);
        if (connectTimeout != null && connectTimeout > Duration.zero) {
          final raw = opening;
          opening = raw.timeout(
            connectTimeout,
            onTimeout: () {
              unawaited(raw.then((request) => request.abort()));
              throw _TransportTimeout('connect', connectTimeout);
            },
          );
        }
        final request = await opening;
        requestRef = WeakReference(request);
        if (aborted) {
          request.abort();
          throw http.RequestAbortedException(uri);
        }
        request.followRedirects = false;
        request.persistentConnection = persistentConnection;
        request.contentLength = length ?? -1;
        outgoing.forEach((key, value) {
          if (value != null) {
            request.headers.set(
              key,
              value,
              preserveHeaderCase: preserveHeaderCase,
            );
          }
        });
        var sending = request.addStream(stream);
        if (sendTimeout != null && sendTimeout > Duration.zero) {
          sending = sending.timeout(
            sendTimeout,
            onTimeout: () {
              request.abort();
              throw _TransportTimeout('send', sendTimeout);
            },
          );
        }
        await sending;
        var receiving = request.close();
        if (receiveTimeout != null && receiveTimeout > Duration.zero) {
          receiving = receiving.timeout(
            receiveTimeout,
            onTimeout: () {
              request.abort();
              throw _TransportTimeout('receive', receiveTimeout);
            },
          );
        }
        final response = await receiving;
        status = response.statusCode;
        final location = response.headers.value(io.HttpHeaders.locationHeader);
        final redirectStatus = const {301, 302, 303, 307, 308}.contains(status);
        final redirectMethod =
            verb == 'GET' || verb == 'HEAD' || status == 303 && verb == 'POST';
        if (!followRedirects ||
            !redirectStatus ||
            !redirectMethod ||
            location == null) {
          return _IoResult(response, current, redirects, abort);
        }
        await response.listen((_) {}).cancel();
        final target = current.resolve(location);
        if (redirects.length >= maxRedirects.clamp(0, 10) ||
            !visited.add(target)) {
          throw io.RedirectException('Redirect limit or cycle', const []);
        }
        final nextMethod = status == 303 && verb == 'POST' ? 'GET' : verb;
        redirects.add(RedirectRecord(status, nextMethod, target));
        // Never forward distributed-trace context to a redirect, even on the same origin.
        outgoing.removeWhere(
          (key, _) => const {
            'traceparent',
            'tracestate',
            'content-length',
            'transfer-encoding',
          }.contains(key.toLowerCase()),
        );
        if (current.origin != target.origin) {
          outgoing.removeWhere(
            (key, _) => const {
              'authorization',
              'www-authenticate',
              'proxy-authorization',
              'proxy-authenticate',
              'cookie',
            }.contains(key.toLowerCase()),
          );
        }
        if (nextMethod != verb) {
          outgoing.removeWhere((key, _) => key.toLowerCase() == 'content-type');
        }
        current = target;
        verb = nextMethod;
        stream = const Stream.empty();
        length = 0;
      }
    } finally {
      requestRef = null;
      if (capture != null) {
        unawaited(rum._completeNetwork(capture, status));
      } else if (!rum._nativeNetwork) {
        unawaited(
          rum._capture(token, generation, 'network', route, {
            'network.duration_ms': watch.elapsedMicroseconds / 1000,
            if (status != null) 'network.status': status.toDouble(),
          }),
        );
      }
    }
  }
}

Stream<Uint8List> _responseStream(_IoResult result, Uri original) {
  final source = result.response;
  if (result.abort == null) {
    return source.map(
      (bytes) => bytes is Uint8List ? bytes : Uint8List.fromList(bytes),
    );
  }
  StreamSubscription<List<int>>? subscription;
  var aborted = false;
  late StreamController<Uint8List> controller;
  controller = StreamController<Uint8List>(
    onListen: () {
      if (aborted) {
        controller.addError(http.RequestAbortedException(original));
        unawaited(controller.close());
        return;
      }
      subscription = source.listen(
        (bytes) => controller.add(
          bytes is Uint8List ? bytes : Uint8List.fromList(bytes),
        ),
        onError: controller.addError,
        onDone: () {
          subscription = null;
          unawaited(controller.close());
        },
      );
    },
    onPause: () => subscription?.pause(),
    onResume: () => subscription?.resume(),
    onCancel: () async {
      await subscription?.cancel();
      subscription = null;
    },
    sync: true,
  );
  final weak = WeakReference(controller);
  result.abort!.then((_) {
    aborted = true;
    final active = weak.target;
    if (active != null && !active.isClosed) {
      active.addError(http.RequestAbortedException(original));
      unawaited(active.close());
    }
    unawaited(subscription?.cancel());
    subscription = null;
  });
  return controller.stream;
}

class _TracingHttpClient extends http.BaseClient {
  _TracingHttpClient(this.transport);
  final _TraceIoTransport transport;
  @override
  Future<http.StreamedResponse> send(http.BaseRequest request) async {
    try {
      final body = request.finalize();
      final result = await transport.send(
        uri: request.url,
        method: request.method,
        headers: request.headers,
        body: body,
        contentLength: request.contentLength,
        followRedirects: request.followRedirects,
        maxRedirects: request.maxRedirects,
        persistentConnection: request.persistentConnection,
        abort: request is http.Abortable ? request.abortTrigger : null,
      );
      final response = result.response;
      final headers = <String, String>{};
      response.headers.forEach(
        (key, values) => headers[key] = values.join(','),
      );
      return _TracingResponse(
        _responseStream(result, request.url),
        response.statusCode,
        url: result.url,
        request: request,
        headers: headers,
        contentLength: response.contentLength < 0
            ? null
            : response.contentLength,
        isRedirect: response.isRedirect,
        persistentConnection: response.persistentConnection,
        reasonPhrase: response.reasonPhrase,
      );
    } on io.SocketException catch (error) {
      throw _TraceSocketException(error, request.url);
    } on io.HttpException catch (error) {
      throw http.ClientException(error.message, error.uri);
    }
  }

  @override
  void close() => transport.close(true);
}

class _TracingResponse extends http.StreamedResponse
    implements http.BaseResponseWithUrl {
  _TracingResponse(
    super.stream,
    super.statusCode, {
    required this.url,
    super.request,
    super.headers,
    super.contentLength,
    super.isRedirect,
    super.persistentConnection,
    super.reasonPhrase,
  });
  @override
  final Uri url;
}

class _TraceSocketException extends http.ClientException
    implements io.SocketException {
  _TraceSocketException(this.cause, Uri uri) : super(cause.message, uri);
  final io.SocketException cause;
  @override
  io.InternetAddress? get address => cause.address;
  @override
  io.OSError? get osError => cause.osError;
  @override
  int? get port => cause.port;
}

class _TracingDioAdapter implements HttpClientAdapter {
  _TracingDioAdapter(this.transport);
  final _TraceIoTransport transport;
  @override
  Future<ResponseBody> fetch(
    RequestOptions options,
    Stream<Uint8List>? requestStream,
    Future<void>? cancelFuture,
  ) async {
    try {
      final result = await transport.send(
        uri: options.uri,
        method: options.method,
        headers: options.headers,
        body: requestStream ?? const Stream.empty(),
        followRedirects: options.followRedirects,
        maxRedirects: options.maxRedirects,
        persistentConnection: options.persistentConnection,
        preserveHeaderCase: options.preserveHeaderCase,
        abort: cancelFuture,
        connectTimeout: options.connectTimeout,
        sendTimeout: options.sendTimeout,
        receiveTimeout: options.receiveTimeout,
      );
      final headers = <String, List<String>>{};
      result.response.headers.forEach((key, values) => headers[key] = values);
      return ResponseBody(
        _responseStream(result, options.uri),
        result.response.statusCode,
        headers: headers,
        statusMessage: result.response.reasonPhrase,
        isRedirect: result.response.isRedirect || result.redirects.isNotEmpty,
        redirects: result.redirects,
      );
    } catch (error, stack) {
      if (options.cancelToken?.isCancelled == true) {
        throw options.cancelToken!.cancelError!;
      }
      if (error is _TransportTimeout) {
        throw switch (error.stage) {
          'connect' => DioException.connectionTimeout(
            requestOptions: options,
            timeout: error.duration,
            error: error,
          ),
          'send' => DioException.sendTimeout(
            requestOptions: options,
            timeout: error.duration,
          ),
          _ => DioException.receiveTimeout(
            requestOptions: options,
            timeout: error.duration,
          ),
        };
      }
      if (error is io.SocketException) {
        throw DioException.connectionError(
          requestOptions: options,
          reason: error.message,
          error: error,
        );
      }
      throw DioException(
        requestOptions: options,
        error: error,
        stackTrace: stack,
      );
    }
  }

  @override
  void close({bool force = false}) => transport.close(force);
}
