// Runs a Dart program under its VM's sampling profiler and writes one row per function.
import 'dart:convert';
import 'dart:io';

const periodMicros = 250;

Future<void> main(List<String> args) async {
  final out = args[0];
  var rest = args.sublist(1);
  if (rest.isNotEmpty && rest.first == 'run') rest = rest.sublist(1);
  // `dart run` with no script starts the package's own program.
  if (rest.isEmpty || rest.first.startsWith('-') && !rest.any((a) => a.endsWith('.dart'))) {
    final name = RegExp(r'^name:\s*(\S+)', multiLine: true)
        .firstMatch(File('pubspec.yaml').readAsStringSync())![1];
    rest = [...rest, 'bin/$name.dart'];
  }
  final root = Directory.current.uri.toString().toLowerCase();
  final rows = <String, Map<String, dynamic>>{};
  var all = 0;
  var micros = 0.0;
  // The sampler wakes only every 15 ms on Windows: a short program is run again until it has
  // enough samples to tell its functions apart.
  final watch = Stopwatch()..start();
  for (var run = 0; run < 8 && all < 200 && (run == 0 || watch.elapsed.inSeconds < 8); run++) {
    final (count, extent) = await measure(rest, root, rows);
    all += count;
    micros += extent;
  }
  // How long one sample really stands for, which may be far more than was asked.
  final each = all < 2 ? periodMicros.toDouble() : micros / all;
  for (final row in rows.values) {
    row['share'] = all == 0 ? 0 : row['self'] / all;
    row['self'] = row['self'] * each / 1e6;
    row['total'] = row['total'] * each / 1e6;
  }
  File(out).writeAsStringSync(jsonEncode({'functions': rows.values.toList()}));
  exit(0);
}

/// One run of the program. Adds its samples to [rows], in ticks, and returns how many samples
/// there were and the time they span.
Future<(int, int)> measure(
    List<String> rest, String root, Map<String, Map<String, dynamic>> rows) async {
  final child = await Process.start(Platform.resolvedExecutable, [
    '--profiler',
    '--profile-period=$periodMicros',
    '--enable-vm-service=0',
    '--pause-isolates-on-exit',
    ...rest,
  ]);
  var printed = '';
  String? service;
  var ended = false;
  child.stdout.transform(const Utf8Decoder(allowMalformed: true)).listen((chunk) {
    if (service != null) return;
    printed += chunk;
    service = RegExp(r'http://127\.0\.0\.1:\d+/[^\s/]*/?').firstMatch(printed)?.group(0);
  });
  child.stderr.drain<void>();
  child.exitCode.then((_) => ended = true);
  final client = HttpClient();
  Future<Map<String, dynamic>> call(String method) async {
    final base = service!.endsWith('/') ? service! : '${service!}/';
    final request = await client.getUrl(Uri.parse('$base$method'));
    final response = await request.close();
    final body = await response.transform(utf8.decoder).join();
    return (jsonDecode(body) as Map<String, dynamic>)['result'] as Map<String, dynamic>;
  }

  // The program is over when every isolate waits at its exit.
  List<String> isolates = [];
  while (!ended) {
    await Future<void>.delayed(const Duration(milliseconds: 100));
    if (service == null) continue;
    try {
      final vm = await call('getVM');
      isolates = [for (final i in vm['isolates'] as List) i['id'] as String];
      var running = isolates.isEmpty;
      for (final id in isolates) {
        final isolate = await call('getIsolate?isolateId=${Uri.encodeQueryComponent(id)}');
        if (isolate['pauseEvent']?['kind'] != 'PauseExit') running = true;
      }
      if (!running) break;
    } catch (_) {
      // The service is not listening yet, or has just gone away.
    }
  }
  if (ended) {
    stderr.writeln('The program ended before its profile could be read. A call to exit() stops the '
        'VM at once: let main return and set exitCode instead.');
    exit(1);
  }

  var all = 0;
  var extent = 0;
  for (final id in isolates) {
    final samples = await call('getCpuSamples?isolateId=${Uri.encodeQueryComponent(id)}'
        '&timeOriginMicros=0&timeExtentMicros=9007199254740991');
    extent += samples['timeExtentMicros'] as int;
    // The row of each entry of the function table, when it is a function of the project.
    final table = <Map<String, dynamic>?>[];
    for (final entry in samples['functions'] as List) {
      table.add(null);
      final url = entry['resolvedUrl'] as String? ?? '';
      if (entry['kind'] != 'Dart' || !url.toLowerCase().startsWith(root)) continue;
      final function = entry['function'] as Map<String, dynamic>;
      var name = function['name'] as String;
      if (name.startsWith('<')) continue;
      final owner = function['owner'] as Map<String, dynamic>?;
      if (owner?['type'] == '@Class') name = '${owner!['name']}.$name';
      final file = Uri.decodeFull(url.substring(root.length));
      final row = rows.putIfAbsent(
          '$file::$name',
          () => {
                'file': file,
                'name': name,
                'line': function['location']?['line'],
                'self': 0,
                'total': 0,
              });
      table[table.length - 1] = row;
    }
    // The innermost project function owns a sample, with the library code it called.
    // Helper threads of the VM only wait; the program's time is that of the threads running Dart.
    final kinds = [for (final entry in samples['functions'] as List) entry['kind'] == 'Dart'];
    final threads = <Object?>{
      for (final sample in samples['samples'] as List)
        if ((sample['stack'] as List).any((index) => kinds[index as int])) sample['tid'],
    };
    for (final sample in samples['samples'] as List) {
      if (!threads.contains(sample['tid'])) continue;
      all++;
      final seen = <Map<String, dynamic>>{};
      for (final index in sample['stack'] as List) {
        final row = table[index as int];
        if (row == null || !seen.add(row)) continue;
        if (seen.length == 1) row['self']++;
        row['total']++;
      }
    }
  }
  client.close(force: true);
  child.kill();
  return (all, extent);
}
