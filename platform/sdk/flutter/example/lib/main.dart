import 'dart:convert';
import 'dart:io';

import 'package:dio/dio.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter/services.dart';
import 'package:artemis_rum/artemis_rum.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const Fixture());
}

class Fixture extends StatefulWidget {
  const Fixture({super.key});
  @override
  State<Fixture> createState() => _FixtureState();
}

class _FixtureState extends State<Fixture> {
  String result = 'Running internal checks';
  @override
  void initState() {
    super.initState();
    check();
  }

  Future<void> check() async {
    try {
      final rum = await ArtemisRum.connect();
      final denied = !rum.enabled && !await rum.action('tap');
      final grant = await rum.setConsent(true);
      final view = await rum.screen('Home');
      final action = await rum.action('tap');
      final error = await rum.error('framework_error');
      final private = !await rum.action('secret@example.com?token=private');
      final native =
          await const MethodChannel('io.artemis/fixture')
              .invokeMethod<bool>('nativeAction') ==
          true;
      final queued = (await rum.stats())['queued'];
      final second = await ArtemisRum.connect();
      final shared = (await second.stats())['queued'] == queued;
      var dartNetwork = true;
      final network = await const MethodChannel('io.artemis/fixture')
          .invokeMapMethod<String, String>('networkConfiguration');
      if (network != null) {
        try {
          final trust = SecurityContext(withTrustedRoots: false)
            ..setTrustedCertificatesBytes(utf8.encode(network['ca']!));
          final io = HttpClient(context: trust)
            ..connectionTimeout = const Duration(seconds: 5);
          if (network['mode'] == 'dio') {
            final dio = Dio()
              ..httpClientAdapter = rum.tracingDioAdapter(
                route: '/orders/{id}',
                client: io,
              );
            final response = await dio.get<String>(network['backend']!);
            dartNetwork = response.statusCode == 200;
            dio.close(force: true);
          } else {
            final http = rum.tracingHttpClient(
              route: '/orders/{id}',
              client: io,
            );
            dartNetwork =
                (await http.get(Uri.parse(network['backend']!))).statusCode ==
                200;
            http.close();
          }
        } catch (_) {
          dartNetwork = false;
        }
        await Future<void>.delayed(Duration.zero);
      }
      await rum.flush();
      await rum.flush();
      var sent = (await rum.stats())['sent'];
      if (network != null && dartNetwork) {
        for (var attempt = 0; sent != 5 && attempt < 40; attempt++) {
          await Future<void>.delayed(const Duration(milliseconds: 250));
          await rum.flush();
          sent = (await rum.stats())['sent'];
        }
      }
      final reset = await rum.resetAccount();
      final empty = (await rum.stats())['queued'] == 0;
      final stale = !await second.action('tap');
      final revoked =
          await rum.setConsent(false) && (await rum.stats())['queued'] == 0;
      final checks = {
        'denied': denied,
        'grant': grant,
        'view': view,
        'action': action,
        'private': private,
        'queued': queued == 4,
        'error': error,
        'native': native,
        'shared': shared,
        'sent': sent == 0 || sent == 5,
        'dartNetwork': dartNetwork,
        'delivered': sent == 5,
        'reset': reset,
        'empty': empty,
        'stale': stale,
        'revoked': revoked,
      };
      await const MethodChannel('io.artemis/fixture')
          .invokeMethod<bool>('report', checks);
      final text = 'ARTEMIS_FLUTTER_FIXTURE ${jsonEncode(checks)}';
      // This fixture result contains only boolean assertions.
      debugPrint(text);
      if (mounted) setState(() => result = text);
      rum.dispose();
      second.dispose();
    } catch (_) {
      if (mounted) setState(() => result = 'ARTEMIS_FLUTTER_FIXTURE failed');
    }
  }

  @override
  Widget build(BuildContext context) => Directionality(
    textDirection: TextDirection.ltr,
    child: ColoredBox(
      color: const Color(0xFFFFFFFF),
      child: SafeArea(
        child: Text(result, style: const TextStyle(color: Color(0xFF111111))),
      ),
    ),
  );
}
