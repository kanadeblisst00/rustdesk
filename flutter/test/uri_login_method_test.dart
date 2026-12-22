import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart' as app;
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a malformed incoming link stays out of the error log', () async {
    const link = 'rustdesk://demo:invalid/connect?label=review-sample';
    const channel = EventChannel('uni_links/events');
    final messenger =
        TestWidgetsFlutterBinding.ensureInitialized().defaultBinaryMessenger;
    messenger.setMockStreamHandler(
      channel,
      MockStreamHandler.inline(onListen: (_, events) => events.success(link)),
    );
    addTearDown(() => messenger.setMockStreamHandler(channel, null));
    await expectLater(() async {
      final sub = app.listenUniLinks()!;
      await Future<void>.delayed(Duration.zero);
      await sub.cancel();
    },
        prints(allOf(
            contains('FormatException'), isNot(contains('review-sample')))));
  }, skip: app.isLinux || app.isWeb);
}
