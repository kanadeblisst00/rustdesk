import 'dart:io';

import 'package:flutter_hbb/utils/download_paths.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as path;

void main() {
  test('only a single valid file name can be joined to the destination', () {
    for (final name in ['', '.', '..', '../a', '/a', 'a/b', 'a\x00b']) {
      expect(DownloadPaths.validName(name, windows: false), isFalse);
    }
    for (final name in [r'..\a', 'C:other', 'a.', 'a ']) {
      expect(DownloadPaths.validName(name, windows: true), isFalse);
    }
    expect(DownloadPaths.validName('report.txt', windows: true), isTrue);
  });

  test('empty directories must stay below the selected remote root', () {
    String mapped(String remote) => DownloadPaths.mapDirectory(
        '/remote/docs', remote, '/downloads/docs',
        remoteWindows: false, localWindows: false);
    expect(mapped('/remote/docs'), '/downloads/docs');
    expect(mapped('/remote/docs/sub/empty'), '/downloads/docs/sub/empty');
    for (final remote in ['/remote/docs2', '/other', '/remote/docs/../docs']) {
      expect(() => mapped(remote), throwsFormatException);
    }
  });

  test('a Windows peer cannot change drives or inject a local separator', () {
    String mapped(String remote) => DownloadPaths.mapDirectory(
        r'C:\docs', remote, '/downloads/docs',
        remoteWindows: true, localWindows: false);
    expect(mapped(r'C:\docs\empty'), '/downloads/docs/empty');
    expect(() => mapped(r'D:\docs'), throwsFormatException);
    expect(
        () => DownloadPaths.mapDirectory('/src', r'/src/..\other', r'C:\dst',
            remoteWindows: false, localWindows: true),
        throwsFormatException);
  });

  test('a link in the local destination blocks directory creation', () async {
    final root = await Directory.systemTemp.createTemp('download_paths_');
    addTearDown(() => root.delete(recursive: true));
    await Link(path.join(root.path, 'link')).create(root.path);
    await expectLater(
        DownloadPaths.ensureNoLinks(root.path, path.join(root.path, 'link', 'a')),
        throwsFormatException);
    await DownloadPaths.ensureNoLinks(root.path, path.join(root.path, 'safe'));
  }, skip: Platform.isWindows);
}
