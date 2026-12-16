import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:artemis_rum/artemis_rum.dart';
import 'package:dio/dio.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;

class _RealNetworking extends HttpOverrides {}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('test/artemis/io');
  const parent = '00-11111111111111111111111111111111-2222222222222222-01';
  late Directory temporary;
  late SecurityContext serverContext, clientContext;
  late HttpServer first, second;
  final received = <String, List<Map<String, String?>>>{};
  final calls = <MethodCall>[];
  var enabled = false, generation = 0;
  String state() => jsonEncode({
    'enabled': enabled,
    'lease': '$generation',
    'labels': ['/orders/{id}'],
    'metricKeys': ['network.duration_ms', 'network.status'],
    'nativeNetwork': false,
    'traceOrigins': ['https://localhost:${first.port}'],
  });
  HttpClient client() => HttpOverrides.runWithHttpOverrides(
    () => HttpClient(context: clientContext),
    _RealNetworking(),
  )..connectionTimeout = const Duration(seconds: 3);
  setUpAll(() async {
    temporary = Directory.systemTemp.createTempSync('artemis-dart-tls-');
    final certificate = '${temporary.path}/tls.crt', key = '${temporary.path}/tls.key';
    final generated = await Process.run('python3', ['-c', 'import runpy,sys; from pathlib import Path; runpy.run_path(sys.argv[1])["certs"](Path(sys.argv[2]),dns="localhost")', '../../tests/kubernetes/fixtures.py', temporary.path]);
    expect(generated.exitCode, 0);
    serverContext = SecurityContext()
      ..useCertificateChain(certificate)
      ..usePrivateKey(key);
    clientContext = SecurityContext(withTrustedRoots: false)
      ..setTrustedCertificates('${temporary.path}/ca.crt');
  });
  tearDownAll(() async {
    await temporary.delete(recursive: true);
  });
  setUp(() async {
    received.clear();
    calls.clear();
    enabled = false;
    generation = 0;
    first = await HttpServer.bindSecure(
      InternetAddress.loopbackIPv4,
      0,
      serverContext,
    );
    second = await HttpServer.bindSecure(
      InternetAddress.loopbackIPv4,
      0,
      serverContext,
    );
    void handle(HttpRequest request, String tag) async {
      final body = await utf8.decoder.bind(request).join();
      received.putIfAbsent(tag, () => []).add({
        'path': request.uri.path,
        'body': body,
        'traceparent': request.headers.value('traceparent'),
        'tracestate': request.headers.value('tracestate'),
        'authorization': request.headers.value('authorization'),
        'method': request.method,
      });
      if (request.uri.path == '/cross') {
        request.response.statusCode = 302;
        request.response.headers.set(
          'location',
          'https://localhost:${second.port}/target?SECRET_CANARY=raw',
        );
      } else if (request.uri.path == '/same') {
        request.response.statusCode = 302;
        request.response.headers.set('location', '/target');
      } else if (request.uri.path == '/post303') {
        request.response.statusCode = 303;
        request.response.headers.set('location', '/target');
      } else if (request.uri.path == '/cycle') {
        request.response.statusCode = 302;
        request.response.headers.set('location', '/cycle');
      } else if (request.uri.path == '/slow') {
        await Future<void>.delayed(const Duration(milliseconds: 200));
      } else if (request.uri.path == '/failure') {
        request.response.statusCode = 418;
      }
      request.response.headers.add('set-cookie', 'a=1');
      request.response.headers.add('set-cookie', 'b=2');
      request.response.write('application response');
      await request.response.close();
    }

    first.listen((request) => handle(request, 'first'));
    second.listen((request) => handle(request, 'second'));
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          calls.add(call);
          switch (call.method) {
            case 'state':
              return state();
            case 'consent':
              enabled = call.arguments as bool;
              generation++;
              return state();
            case 'resetAccount':
              generation++;
              return state();
            case 'networkPrepare':
              final args = call.arguments as Map;
              if (args['lease'] != '$generation' || !enabled) return null;
              return jsonEncode({
                'handle': 'opaque-$generation',
                'traceparent': parent,
              });
            case 'networkComplete':
              return true;
            case 'capture':
              return true;
          }
          return null;
        });
  });
  tearDown(() async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null);
    await first.close(force: true);
    await second.close(force: true);
  });
  Uri url(String path, [bool other = false]) =>
      Uri.parse('https://localhost:${other ? second.port : first.port}$path');
  Future<ArtemisRum> connect() async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    return rum;
  }

  test('http traces only exact HTTPS origin and strips context+auth on cross-origin redirect', () async {
    final rum = await connect();
    final httpClient = rum.tracingHttpClient(
      route: '/orders/{id}',
      client: client(),
    );
    final response = await httpClient.get(
      url('/cross?SECRET_CANARY=raw'),
      headers: {'authorization': 'private'},
    );
    expect(response.statusCode, 200);
    expect(response.body, 'application response');
    expect(received['first']!.single['traceparent'], parent);
    expect(received['second']!.single['traceparent'], null);
    expect(received['second']!.single['authorization'], null);
    await Future<void>.delayed(Duration.zero);
    final prepare =
        calls.singleWhere((call) => call.method == 'networkPrepare').arguments
            as Map;
    expect(prepare['origin'], 'https://localhost:${first.port}');
    expect(
      jsonEncode(calls.map((call) => call.arguments).toList()),
      isNot(contains('SECRET_CANARY')),
    );
    expect(calls.where((call) => call.method == 'networkComplete').length, 1);
    httpClient.close();
    rum.dispose();
  });
  test(
    'same-origin redirects strip context; denied port never injects',
    () async {
      final rum = await connect();
      final httpClient = rum.tracingHttpClient(
        route: '/orders/{id}',
        client: client(),
      );
      await httpClient.get(url('/same'));
      expect(received['first']!.map((row) => row['traceparent']), [
        parent,
        null,
      ]);
      final count = calls
          .where((call) => call.method == 'networkPrepare')
          .length;
      await httpClient.get(url('/target', true));
      expect(received['second']!.single['traceparent'], null);
      expect(
        calls.where((call) => call.method == 'networkPrepare').length,
        count,
      );
      httpClient.close();
      rum.dispose();
    },
  );
  test('application trace context is preserved initially and never attributed as SDK-generated', () async {
    final rum = await connect();
    final httpClient = rum.tracingHttpClient(
      route: '/orders/{id}',
      client: client(),
    );
    await httpClient.get(
      url('/same'),
      headers: {
        'traceparent': 'application-context',
        'tracestate': 'app=value',
      },
    );
    expect(received['first']!.first['traceparent'], 'application-context');
    expect(received['first']!.last['traceparent'], null);
    expect(received['first']!.last['tracestate'], null);
    expect(calls.where((call) => call.method == 'networkPrepare'), isEmpty);
    httpClient.close();
    rum.dispose();
  });
  test('POST body survives initial request; 303 follows as GET without replaying body', () async {
    final rum = await connect();
    final httpClient = rum.tracingHttpClient(
      route: '/orders/{id}',
      client: client(),
    );
    final request = http.Request('POST', url('/post303'))
      ..body = 'private body';
    final originalHeaders = Map<String, String>.of(request.headers);
    expect(
      (await http.Response.fromStream(await httpClient.send(request)))
          .statusCode,
      200,
    );
    expect(received['first']!.first['body'], 'private body');
    expect(received['first']!.last['method'], 'GET');
    expect(received['first']!.last['body'], '');
    expect(request.headers, originalHeaders);
    expect(request.followRedirects, true);
    httpClient.close();
    rum.dispose();
  });
  test('http redirect opt-out/cycle and cancellation preserve application outcomes', () async {
    final rum = await connect();
    final httpClient = rum.tracingHttpClient(
      route: '/orders/{id}',
      client: client(),
    );
    final request = http.Request('GET', url('/same'))..followRedirects = false;
    expect((await httpClient.send(request)).statusCode, 302);
    await expectLater(
      httpClient.get(url('/cycle')),
      throwsA(isA<http.ClientException>()),
    );
    final abort = Completer<void>();
    final pending = httpClient.send(
      http.AbortableRequest('GET', url('/slow'), abortTrigger: abort.future),
    );
    await Future<void>.delayed(const Duration(milliseconds: 20));
    abort.complete();
    await expectLater(pending, throwsA(isA<http.RequestAbortedException>()));
    httpClient.close();
    rum.dispose();
  });
  test('Dio preserves streamed body, response headers and status validation callbacks', () async {
    final rum = await connect();
    final dio = Dio()
      ..httpClientAdapter = rum.tracingDioAdapter(
        route: '/orders/{id}',
        client: client(),
      );
    final progress = <int>[];
    final response = await dio.post<String>(
      url('/target').toString(),
      data: 'private body',
      onSendProgress: (sent, _) => progress.add(sent),
    );
    expect(response.data, 'application response');
    expect(received['first']!.single['body'], 'private body');
    expect(response.headers['set-cookie'], ['a=1', 'b=2']);
    expect(progress, isNotEmpty);
    await expectLater(
      dio.get<dynamic>(url('/failure').toString()),
      throwsA(
        isA<DioException>().having(
          (e) => e.type,
          'type',
          DioExceptionType.badResponse,
        ),
      ),
    );
    dio.close(force: true);
    rum.dispose();
  });
  test(
    'Dio cancellation and receive timeout use Dio exception types',
    () async {
      final rum = await connect();
      final dio = Dio()
        ..httpClientAdapter = rum.tracingDioAdapter(
          route: '/orders/{id}',
          client: client(),
        );
      final cancellation = CancelToken();
      final pending = dio.get<dynamic>(
        url('/slow').toString(),
        cancelToken: cancellation,
      );
      await Future<void>.delayed(const Duration(milliseconds: 20));
      cancellation.cancel('app cancellation');
      await expectLater(
        pending,
        throwsA(
          isA<DioException>().having(
            (e) => e.type,
            'type',
            DioExceptionType.cancel,
          ),
        ),
      );
      await expectLater(
        dio.get<dynamic>(
          url('/slow').toString(),
          options: Options(receiveTimeout: const Duration(milliseconds: 20)),
        ),
        throwsA(
          isA<DioException>().having(
            (e) => e.type,
            'type',
            DioExceptionType.receiveTimeout,
          ),
        ),
      );
      dio.close(force: true);
      rum.dispose();
    },
  );
}
