import 'dart:async';
import 'dart:convert';
import 'dart:isolate';
import 'dart:ui';

import 'package:artemis_rum/artemis_rum.dart';
import 'package:dio/dio.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('test/artemis');
  final events = <Map<dynamic, dynamic>>[];
  var enabled = false, lease = 0;
  Completer<bool>? held;
  String state() => jsonEncode({
    'enabled': enabled,
    'lease': '$lease',
    'labels': [
      'Home',
      'foreground',
      'background',
      'tap',
      'framework_error',
      'async_error',
      'isolate_error',
      'timing',
      '/orders/{id}',
    ],
    'metricKeys': [
      'network.duration_ms',
      'network.status',
      'flutter.build_ms',
      'flutter.raster_ms',
    ],
    'nativeNetwork': false,
  });
  setUp(() {
    events.clear();
    enabled = false;
    lease = 0;
    held = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          switch (call.method) {
            case 'state':
              return state();
            case 'consent':
              enabled = call.arguments as bool;
              lease++;
              if (!enabled) events.clear();
              return state();
            case 'resetAccount':
              lease++;
              events.clear();
              return state();
            case 'capture':
              final args = call.arguments as Map;
              if (args['lease'] != '$lease' || !enabled) return false;
              events.add(Map.of(args));
              return held == null ? true : held!.future;
            case 'stats':
              return jsonEncode({'queued': events.length});
            case 'flush':
              return true;
          }
          return null;
        });
  });
  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null);
  });

  test('default denial and policy checks retain no raw values', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    expect(await rum.action('tap'), false);
    expect(await rum.setConsent(true), true);
    expect(await rum.action('private@example.com?token=x'), false);
    expect(await rum.custom('tap', {'password': 1}), false);
    expect(await rum.metric('timing', 'flutter.build_ms', double.nan), false);
    expect(await rum.action('tap'), true);
    expect(events.single['label'], 'tap');
    rum.dispose();
  });
  test('bounded pending producers preserve reserved controls', () async {
    final rum = await ArtemisRum.connect(channel: channel, maxPending: 1);
    await rum.setConsent(true);
    held = Completer();
    final pending = rum.action('tap');
    await Future<void>.delayed(Duration.zero);
    expect(await rum.action('tap'), false);
    expect(await rum.setConsent(false), true);
    held!.complete(true);
    await pending;
    expect(events, isEmpty);
    rum.dispose();
  });
  test('old navigator and in-flight HTTP cannot cross account reset', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final observer = rum.navigator();
    final response = Completer<http.Response>();
    final client = rum.httpClient(
      MockClient((_) => response.future),
      route: '/orders/{id}',
    );
    final request = client.get(
      Uri.parse('https://private.invalid/customer?token=raw'),
    );
    await rum.resetAccount();
    observer.didPush(
      PageRouteBuilder<void>(
        settings: const RouteSettings(name: 'Home', arguments: 'secret'),
        pageBuilder: (_, _, _) => const SizedBox(),
      ),
      null,
    );
    response.complete(http.Response('private response', 201));
    await request;
    expect(events, isEmpty);
    client.close();
    rum.dispose();
  });
  test(
    'HTTP preserves request/response and records approved metadata',
    () async {
      final rum = await ArtemisRum.connect(channel: channel);
      await rum.setConsent(true);
      final client = rum.httpClient(
        MockClient((request) async {
          expect(request.body, 'private body');
          return http.Response('private response', 202);
        }),
        route: '/orders/{id}',
      );
      expect(
        (await client.post(
          Uri.parse('https://private.invalid?token=secret'),
          body: 'private body',
        )).body,
        'private response',
      );
      await Future<void>.delayed(Duration.zero);
      expect(events.single['kind'], 'network');
      expect(events.single['values'], contains(202.0));
      expect(jsonEncode(events), isNot(contains('private')));
      client.close();
      rum.dispose();
    },
  );
  test('Dio interceptor leaves request and response untouched', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final dio = Dio();
    dio.interceptors.add(rum.dioInterceptor(route: '/orders/{id}'));
    dio.interceptors.add(
      InterceptorsWrapper(
        onRequest: (request, handler) {
          expect(request.data, 'private');
          handler.resolve(
            Response(
              requestOptions: request,
              statusCode: 200,
              data: 'response',
            ),
            true,
          );
        },
      ),
    );
    expect(
      (await dio.post<dynamic>(
        'https://private.invalid?secret=raw',
        data: 'private',
      )).data,
      'response',
    );
    await Future<void>.delayed(Duration.zero);
    expect(events.single['kind'], 'network');
    dio.close();
    rum.dispose();
  });
  test(
    'framework and async hooks preserve handlers and detach on denial',
    () async {
      final rum = await ArtemisRum.connect(channel: channel);
      await rum.setConsent(true);
      final oldFramework = FlutterError.onError,
          oldAsync = PlatformDispatcher.instance.onError;
      var framework = 0, async = 0;
      void previous(FlutterErrorDetails _) {
        framework++;
      }

      bool previousAsync(Object _, StackTrace _) {
        async++;
        return true;
      }

      FlutterError.onError = previous;
      PlatformDispatcher.instance.onError = previousAsync;
      rum.frameworkErrors();
      rum.asyncErrors();
      FlutterError.onError!(
        FlutterErrorDetails(exception: 'private stack message'),
      );
      expect(
        PlatformDispatcher.instance.onError!('private', StackTrace.current),
        true,
      );
      await Future<void>.delayed(Duration.zero);
      expect(framework, 1);
      expect(async, 1);
      expect(events.length, 2);
      expect(jsonEncode(events), isNot(contains('private')));
      await rum.setConsent(false);
      expect(FlutterError.onError, previous);
      expect(PlatformDispatcher.instance.onError, previousAsync);
      FlutterError.onError = oldFramework;
      PlatformDispatcher.instance.onError = oldAsync;
      rum.dispose();
    },
  );
  test('isolate error listener discards raw payload', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final ready = ReceivePort();
    final isolate = await Isolate.spawn<SendPort>(
      (port) {
        final receive = ReceivePort();
        port.send(receive.sendPort);
        receive.listen((_) => throw StateError('private isolate payload'));
      },
      ready.sendPort,
      errorsAreFatal: false,
    );
    final send = await ready.first as SendPort;
    ready.close();
    final detach = rum.isolateErrors(isolate);
    send.send(true);
    for (var i = 0; i < 30 && events.isEmpty; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
    expect(events.single['label'], 'isolate_error');
    expect(jsonEncode(events), isNot(contains('private')));
    detach();
    isolate.kill(priority: Isolate.immediate);
    rum.dispose();
  });
  test('lifecycle observer detaches at consent boundaries', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    rum.lifecycle();
    WidgetsBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.paused,
    );
    WidgetsBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.resumed,
    );
    await Future<void>.delayed(Duration.zero);
    expect(events.map((event) => event['label']), ['background', 'foreground']);
    await rum.setConsent(false);
    WidgetsBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.paused,
    );
    WidgetsBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.resumed,
    );
    expect(events, isEmpty);
    rum.dispose();
  });
  test('engine frame timings use build and raster durations', () async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final detach = rum.frameTimings();
    PlatformDispatcher.instance.onReportTimings!([
      FrameTiming(
        vsyncStart: 0,
        buildStart: 1000,
        buildFinish: 4000,
        rasterStart: 5000,
        rasterFinish: 9000,
        rasterFinishWallTime: 9000,
      ),
    ]);
    await Future<void>.delayed(Duration.zero);
    expect(events.map((event) => (event['values'] as List).single), [3.0, 4.0]);
    detach();
    rum.dispose();
  });
  testWidgets('Navigator observes only allowed route names', (tester) async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: Navigator(
          observers: [rum.navigator()],
          onGenerateRoute: (_) => PageRouteBuilder<void>(
            settings: const RouteSettings(name: 'Home', arguments: 'secret'),
            pageBuilder: (_, _, _) => const SizedBox(),
          ),
        ),
      ),
    );
    await tester.pump();
    expect(events.single['label'], 'Home');
    rum.dispose();
  });
}
