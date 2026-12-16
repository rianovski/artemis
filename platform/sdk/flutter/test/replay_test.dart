import 'dart:convert';
import 'dart:io';

import 'package:artemis_rum/artemis_rum.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('test/replay');
  var enabled = false, lease = 0;
  String state() => jsonEncode({
    'enabled': enabled,
    'lease': '$lease',
    'labels': ['Home'],
    'metricKeys': <String>[],
    'nativeNetwork': false,
  });
  setUp(() {
    enabled = false;
    lease = 0;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          if (call.method == 'consent') {
            enabled = call.arguments as bool;
            lease++;
          }
          if (call.method == 'resetAccount') lease++;
          return state();
        });
  });
  tearDown(
    () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null),
  );

  Widget fixture(ArtemisReplayController replay) => Directionality(
    textDirection: TextDirection.ltr,
    child: ArtemisReplayBoundary(
      controller: replay,
      child: const SizedBox(
        width: 300,
        height: 200,
        child: Column(
          children: [
            Text('SECRET_ACCOUNT_TOKEN'),
            SizedBox(width: 40, height: 20, child: RawImage()),
            CustomPaint(size: Size(25, 25)),
          ],
        ),
      ),
    ),
  );

  testWidgets(
    'real render tree retains only masked geometry after both consents',
    (tester) async {
      final rum = await ArtemisRum.connect(channel: channel);
      final denied = rum.replayController();
      denied.setConsent(true);
      await tester.pumpWidget(fixture(denied));
      expect(await denied.takeFrames(), isEmpty);
      await rum.setConsent(true);
      final replay = rum.replayController();
      await tester.pumpWidget(fixture(replay));
      expect(await replay.takeFrames(), isEmpty);
      replay.setConsent(true);
      tester.binding.scheduleFrame();
      await tester.pump();
      final frames = await replay.takeFrames();
      expect(frames, hasLength(1));
      expect(frames.single['codec'], 'artemis.mobile@1');
      final nodes = frames.single['nodes'] as List;
      expect(
        nodes.any(
          (node) =>
              node['kind'] == 'text' && node['placeholder_reason'] == 'privacy',
        ),
        isTrue,
      );
      expect(nodes.any((node) => node['kind'] == 'image'), isTrue);
      expect(
        nodes.any(
          (node) =>
              node['kind'] == 'custom' &&
              node['placeholder_reason'] == 'unsupported',
        ),
        isTrue,
      );
      for (final node in nodes) {
        expect(node['masked'], isTrue);
        for (final key in ['x', 'y', 'width', 'height']) {
          expect((node[key] as num).isFinite, isTrue);
        }
      }
      final encoded = jsonEncode(frames);
      expect(encoded.contains('SECRET_ACCOUNT_TOKEN'), isFalse);
      expect(encoded.contains('RichText'), isFalse);
      File('artifacts/replay-checkpoint.json')
          .writeAsStringSync(jsonEncode(frames.single));
      replay.dispose();
      rum.dispose();
      await tester.pumpWidget(const SizedBox());
    },
  );

  testWidgets(
    'node and queue bounds, account fences and revoke purge retained frames',
    (tester) async {
      final rum = await ArtemisRum.connect(channel: channel);
      await rum.setConsent(true);
      final replay = rum.replayController(maxNodes: 2, maxFrames: 1)
        ..setConsent(true);
      await tester.pumpWidget(fixture(replay));
      var frames = await replay.takeFrames();
      expect(frames.single['truncated'], isTrue);
      expect(frames.single['nodes'] as List, hasLength(2));
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 510)),
      );
      tester.binding.scheduleFrame();
      await tester.pump();
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 510)),
      );
      tester.binding.scheduleFrame();
      await tester.pump();
      frames = await replay.takeFrames();
      expect(frames, hasLength(1));
      expect(frames.single['sequence'], 2);
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 510)),
      );
      tester.binding.scheduleFrame();
      await tester.pump();
      await rum.resetAccount();
      expect(replay.enabled, isFalse);
      expect(await replay.takeFrames(), isEmpty);
      replay.setConsent(true);
      expect(replay.enabled, isFalse);
      final fresh = rum.replayController()..setConsent(true);
      await tester.pumpWidget(fixture(fresh));
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
      expect(await fresh.takeFrames(), isEmpty);
      tester.binding.scheduleFrame();
      await tester.pump();
      expect(await fresh.takeFrames(), isEmpty);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      fresh.setConsent(false);
      expect(await fresh.takeFrames(), isEmpty);
      fresh.dispose();
      rum.dispose();
      await tester.pumpWidget(const SizedBox());
    },
  );
  testWidgets('editable values are input placeholders before frame retention', (
    tester,
  ) async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final replay = rum.replayController()..setConsent(true);
    final text = TextEditingController(text: 'PRIVATE_PASSWORD_SENTINEL');
    final focus = FocusNode();
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: ArtemisReplayBoundary(
          controller: replay,
          child: EditableText(
            controller: text,
            focusNode: focus,
            style: const TextStyle(),
            cursorColor: const Color(0xFF000000),
            backgroundCursorColor: const Color(0xFFFFFFFF),
          ),
        ),
      ),
    );
    final frames = await replay.takeFrames();
    final nodes = frames.single['nodes'] as List;
    expect(
      nodes.any((node) => node['kind'] == 'input' && node['masked'] == true),
      isTrue,
    );
    expect(jsonEncode(frames).contains('PRIVATE_PASSWORD_SENTINEL'), isFalse);
    await tester.pumpWidget(const SizedBox());
    replay.dispose();
    rum.dispose();
    text.dispose();
    focus.dispose();
  });
  testWidgets('native account changes invalidate replay before queue drain', (
    tester,
  ) async {
    final rum = await ArtemisRum.connect(channel: channel);
    await rum.setConsent(true);
    final replay = rum.replayController()..setConsent(true);
    await tester.pumpWidget(fixture(replay));
    lease++;
    expect(await replay.takeFrames(), isEmpty);
    expect(replay.enabled, isFalse);
    await tester.pumpWidget(const SizedBox());
    rum.dispose();
  });
}
