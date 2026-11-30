// ignore_for_file: non_constant_identifier_names
// Connection setup (#87): a failed engine load must settle connect() and
// leave the client retryable.
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;

import 'package:checkgate_flutter/checkgate_bindings.dart';
import 'package:checkgate_flutter/checkgate_flutter.dart';

/// Stands in for the native engine: every flag is on, no variants.
class FakeBindings implements CheckgateBindings {
  @override
  final UpsertFlagFn checkgate_upsert_flag = (a, b, c, d) {};
  @override
  final UpsertFlagV2Fn checkgate_upsert_flag_v2 = (flag) {};
  @override
  final DeleteFlagFn checkgate_delete_flag = (key) {};
  @override
  final ClearStoreFn checkgate_clear_store = () {};
  @override
  final IsEnabledFn checkgate_is_enabled = (flag, user, attrs) => 1;
  @override
  final GetVariantFn checkgate_get_variant = (flag, user, attrs) => nullptr;
  @override
  final FreeStringFn checkgate_free_string = (s) {};
}

/// A loader that throws on the calls listed in [failOn] (1-based) and
/// returns [FakeBindings] otherwise, the way `CheckgateBindings.open()` throws
/// when the engine is not linked.
class Loader {
  Loader({this.failOn = const {}});

  final Set<int> failOn;
  int calls = 0;

  CheckgateBindings call() {
    calls++;
    if (failOn.contains(calls)) {
      throw ArgumentError('Failed to lookup symbol (attempt $calls)');
    }
    return FakeBindings();
  }
}

/// A local Checkgate server: `/stream` sends `connected` (environment
/// `env-1`) and `ready`, then stays open; impression and event POSTs are
/// logged when their body has arrived.
class FakeServer {
  FakeServer._(this._server) {
    _server.listen(_handle);
  }

  static Future<FakeServer> start() async =>
      FakeServer._(await HttpServer.bind(InternetAddress.loopbackIPv4, 0));

  final HttpServer _server;

  /// What happened, in order.
  final List<String> log = [];
  final Map<String, List<dynamic>> bodies = {};
  int streams = 0;

  /// Status for `/stream`; anything but 200 ends the response at once.
  int streamStatus = 200;

  /// Read report bodies but never answer them.
  bool hangReports = false;

  /// Delay before answering a report.
  Duration reportDelay = Duration.zero;

  String get url => 'http://127.0.0.1:${_server.port}';

  Future<void> _handle(HttpRequest req) async {
    if (req.method == 'GET' && req.uri.path == '/stream') {
      streams++;
      if (streamStatus != 200) {
        req.response.statusCode = streamStatus;
        await req.response.close();
        return;
      }
      // Unbuffered, or the frames wait in the server's buffer.
      req.response.bufferOutput = false;
      req.response.headers.contentType = ContentType('text', 'event-stream');
      req.response.write('event: connected\n'
          'data: {"environment_id":"env-1"}\n\n'
          'event: ready\ndata: 0\n\n');
      await req.response.flush();
      return; // kept open until the client goes away
    }
    if (req.method == 'POST') {
      final kind = req.uri.pathSegments.last; // impressions | events
      final body = await utf8.decoder.bind(req).join();
      bodies[kind] = jsonDecode(body) as List<dynamic>;
      log.add('$kind received');
      if (hangReports) return; // never answered
      await Future<void>.delayed(reportDelay);
      req.response.statusCode = 204;
      await req.response.close();
    }
  }

  Future<void> close() => _server.close(force: true);
}

/// Fails the test instead of hanging it when a future never completes.
Future<T> settles<T>(Future<T> f) => f.timeout(const Duration(seconds: 5));

void main() {
  late FakeServer server;

  setUp(() async => server = await FakeServer.start());
  tearDown(() => server.close());

  CheckgateClient client(
    Loader loader, {
    http.Client? httpClient,
  }) =>
      CheckgateClient(
        serverUrl: server.url,
        sdkKey: 'sk_test',
        reconnectBaseDelay: const Duration(milliseconds: 10),
        httpClient: httpClient,
        bindingsLoader: loader.call,
      );

  group('a failed engine load (#87)', () {
    test('fails connect(), resets the state, and a later connect() retries',
        () async {
      final loader = Loader(failOn: {1, 2});
      final c = client(loader);

      await expectLater(settles(c.connect()), throwsA(isA<ArgumentError>()));
      expect(c.status.state, CheckgateConnectionState.idle);
      expect(c.status.error, isNull);
      expect(c.isReady, isFalse);
      expect(server.streams, 0, reason: 'no stream without an engine');

      // Before the fix this second call returned a future that never
      // completed, because the first left `_connecting` set.
      await expectLater(settles(c.connect()), throwsA(isA<ArgumentError>()));
      expect(loader.calls, 2, reason: 'each connect() tries the load again');

      await settles(c.connect());
      expect(loader.calls, 3);
      expect(c.isReady, isTrue);
      expect(c.status.state, CheckgateConnectionState.streaming);
      expect(c.isEnabled('any', 'u1'), isTrue, reason: 'the loaded engine');
      c.close();
    });

    test('a caller that never awaits gets no uncaught error', () async {
      final c = client(Loader(failOn: {1}));
      c.connect(); // not awaited: must not fail the test zone
      await pumpEventQueue();
      await settles(c.connect());
      expect(c.isReady, isTrue);
      c.close();
    });
  });

  group('concurrent connect() calls all settle', () {
    test('with a loader that fails, then succeeds', () async {
      final loader = Loader(failOn: {1});
      final c = client(loader);

      final first = c.connect();
      final second = c.connect();
      final third = c.connect(); // joins the second attempt

      await expectLater(settles(first), throwsA(isA<ArgumentError>()));
      await settles(Future.wait([second, third]));
      expect(loader.calls, 2, reason: 'the third call joined the second');
      expect(server.streams, 1);
      expect(c.isReady, isTrue);
      c.close();
    });

    test('callers joining an attempt the server rejects all fail', () async {
      server.streamStatus = 401;
      final c = client(Loader());
      final attempts = [c.connect(), c.connect(), c.connect()];
      for (final f in attempts) {
        await expectLater(settles(f), throwsA(isA<CheckgateAuthException>()));
      }
      expect(server.streams, 1);
      c.close();
    });

    test('callers joining an attempt that close() ends all fail', () async {
      final c = client(Loader());
      // Never reaches the stream: close() runs before the loop starts.
      final attempts = [c.connect(), c.connect()];
      c.close();
      for (final f in attempts) {
        await expectLater(settles(f), throwsA(isA<StateError>()));
      }
      expect(c.status.state, CheckgateConnectionState.closed);
    });
  });
}
