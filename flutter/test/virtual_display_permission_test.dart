import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_test/flutter_test.dart';

class _Session implements FFI {
  @override
  final _Model ffiModel = _Model();

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Model implements FfiModel {
  @override
  final PeerInfo pi = PeerInfo()..platform = kPeerPlatformWindows;

  @override
  bool keyboard = true;

  @override
  bool viewOnly = false;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  test('virtual displays require control permission throughout a session', () {
    final session = _Session();
    final model = session.ffiModel;
    model.pi.platformAdditions.addAll({
      kPlatformAdditionsIsInstalled: true,
      kPlatformAdditionsIddImpl: 'rustdesk_idd',
    });
    expect(showVirtualDisplayMenu(session), isTrue);
    model.viewOnly = true;
    expect(showVirtualDisplayMenu(session), isFalse);
    model.viewOnly = false;
    model.keyboard = false;
    expect(showVirtualDisplayMenu(session), isFalse);
    model.keyboard = true;
    expect(showVirtualDisplayMenu(session), isTrue);
  });
}
