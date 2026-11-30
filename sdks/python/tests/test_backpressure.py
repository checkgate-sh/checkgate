"""The stream's backlog budget (``max_stream_backlog_bytes``, #74): a server
that sends events faster than the client applies them cannot make the
client's memory grow without limit. The client drops that stream and
reconnects, and never applies an event out of order."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Callable

import pytest
from fake_server import ENV_ID, FakeServer, flag, wait_until

from checkgate import CheckgateClient
from checkgate import _client as client_module
from checkgate._transport import StreamRequest

Make = Callable[..., CheckgateClient]

MiB = 1024 * 1024


@pytest.fixture
def streams(monkeypatch: pytest.MonkeyPatch) -> list[StreamRequest]:
    """Every StreamRequest the clients create, in order."""
    created: list[StreamRequest] = []

    class Recorded(StreamRequest):
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            super().__init__(*args, **kwargs)
            created.append(self)

    monkeypatch.setattr(client_module, "StreamRequest", Recorded)
    return created


def slow_revision_log(c: CheckgateClient, key: str, delay: float) -> list[float]:
    """A deliberately slow consumer: a change listener (it runs on the sync
    thread) that sleeps, and records the revision applied for `key` at each
    notification."""
    seen: list[float] = []

    def on_change(changed: str) -> None:
        if changed == key:
            seen.append(c._revisions[key].revision)
            time.sleep(delay)

    c.on_change(on_change)
    return seen


def test_option_validation() -> None:
    for bad in (0, MiB - 1, -1, 1.5 * MiB, True, "64MiB", None):
        with pytest.raises(ValueError):
            CheckgateClient("http://x", max_stream_backlog_bytes=bad)  # type: ignore[arg-type]
    assert CheckgateClient("http://x").max_stream_backlog_bytes == 64 * MiB
    assert CheckgateClient("http://x", max_stream_backlog_bytes=MiB).max_stream_backlog_bytes == MiB


def test_flood_is_bounded_and_resyncs_in_order(server: FakeServer, make_client: Make,
                                                streams: list[StreamRequest]) -> None:
    budget = 4 * MiB
    server.upsert(flag("big"))
    server.upsert(flag("other"))
    # The idle watchdog off: a consumer this slow outlasts the test server's
    # 100 ms heartbeat interval, which is not what this test is about.
    c = make_client(server.url, max_stream_backlog_bytes=budget, stream_idle_timeout_ms=0)
    c.connect(timeout=5)
    seen = slow_revision_log(c, "big", 0.5)

    # 300 events of 256 KiB (75 MiB) as fast as the socket takes them,
    # against a consumer that applies 2 a second: slower than the stream may
    # wait for room in its budget (BACKLOG_WAIT_S).
    server.flood_bytes, server.flood_events, server.flood_streams = 256 * 1024, 300, 1
    server.sever_all()  # the next stream floods after its replay
    assert wait_until(lambda: c.get_health()["reconnect_count"] >= 2, 15)

    # The flooded stream was dropped once over its budget, and the client
    # reconnected and caught up with the server's final state.
    assert server.counters["flood_events"] < 300
    assert wait_until(lambda: c.get_health()["last_applied_revision"] == server.revision, 15)
    final = server.flags["big"][1]
    assert c._revisions["big"].revision == final and c.is_enabled("other", "u")
    assert len(streams) >= 3 and all(s.backlog_peak <= budget for s in streams)
    assert any(s.overflowed for s in streams)
    flooded = next(s for s in streams if s.overflowed)
    assert flooded.backlog_peak > budget // 2  # the budget was actually reached

    h = c.get_health()
    assert h["state"] == "streaming" and h["ready"]
    assert h["last_error"] is not None and h["last_error"]["kind"] == "network"
    assert "max_stream_backlog_bytes" in h["last_error"]["message"]
    # Never out of order: each notification saw a newer revision.
    assert seen and all(a < b for a, b in zip(seen, seen[1:])), seen
    assert seen[-1] == final
    # Nothing is left charged to a stream that has been dropped.
    assert wait_until(lambda: all(s.backlog() == 0 for s in streams if s is not c._stream), 5)


def test_events_of_a_replaced_stream_are_not_applied(server: FakeServer, make_client: Make,
                                                     streams: list[StreamRequest]) -> None:
    server.upsert(flag("a"))
    c = make_client(server.url)
    c.connect(timeout=5)
    old = c._stream
    server.sever_all()
    assert wait_until(lambda: len(streams) == 2 and c.get_status()["state"] == "streaming", 5)
    # An event the old connection still had in flight arrives now: it is not applied,
    # even though it is newer than anything held.
    stale = {"type": "UPSERT", "env_id": ENV_ID, "flag": flag("a", enabled=False), "revision": 99}
    done = threading.Event()
    c._soon(lambda: c._on_stream(old, "event", "update", json.dumps(stale), 0))
    c._soon(done.set)
    assert done.wait(2)
    assert c.is_enabled("a", "u") is True and c._revisions["a"].revision == 1


def test_a_single_event_over_the_budget_is_accepted(server: FakeServer, make_client: Make,
                                                    streams: list[StreamRequest]) -> None:
    # 2 MiB of description against a 1 MiB budget: with nothing else pending it
    # is applied, so one large flag cannot make every reconnect fail.
    server.upsert(flag("huge", description="y" * (2 * MiB)))
    c = make_client(server.url, max_stream_backlog_bytes=MiB)
    c.connect(timeout=5)
    assert c.is_enabled("huge", "u")
    assert len(streams) == 1 and not streams[0].overflowed


def test_close_during_a_flood(server: FakeServer, make_client: Make, streams: list[StreamRequest]) -> None:
    server.upsert(flag("big"))
    c = make_client(server.url, max_stream_backlog_bytes=2 * MiB, stream_idle_timeout_ms=0)
    c.connect(timeout=5)
    slow_revision_log(c, "big", 0.05)
    server.flood_bytes, server.flood_events, server.flood_streams = 128 * 1024, 2000, 100
    server.sever_all()
    assert wait_until(lambda: len(streams) >= 2 and streams[-1].backlog() > 0, 5)
    started = time.monotonic()
    c.close()
    assert time.monotonic() - started < 3
    assert c.get_status()["state"] == "closed"
    assert wait_until(lambda: server.open_streams() == 0, 3)
    assert wait_until(lambda: not c._workers, 3)
    count = len(streams)
    time.sleep(0.3)
    assert len(streams) == count  # no reconnect after close()


RSS_SCRIPT = r"""
import json, resource, sys, time
sys.path.insert(0, sys.argv[1])
from fake_server import FakeServer, flag, wait_until
from checkgate import CheckgateClient
from checkgate import _client as client_module
from checkgate._transport import StreamRequest

MiB = 1024 * 1024
budget = int(sys.argv[2])
created = []

class Recorded(StreamRequest):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        created.append(self)

client_module.StreamRequest = Recorded


def peak_rss() -> int:
    r = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return r if sys.platform == "darwin" else r * 1024  # bytes on macOS, KiB on Linux


server = FakeServer()  # no heartbeats: no idle timeout for the slow consumer to trip
url = server.start()
server.upsert(flag("big"))
c = CheckgateClient(url, "sk_test", reconnect_delay_ms=20, max_reconnect_delay_ms=200,
                    max_stream_backlog_bytes=budget)
c.connect(timeout=10)


def slow(key):
    time.sleep(0.5)  # slower than BACKLOG_WAIT_S: the stream overflows


c.on_change(slow)
# Warm up the code paths a 1 MiB event takes, then measure from there.
server.flood_bytes, server.flood_events, server.flood_streams = MiB, 2, 1
server.sever_all()
wait_until(lambda: c.get_health()["last_applied_revision"] == server.revision, 10)
time.sleep(0.2)
before = peak_rss()
# Up to 400 MiB of 1 MiB events, much faster than the consumer (2 a second).
server.flood_bytes, server.flood_events, server.flood_streams = MiB, 400, 2
server.sever_all()
ok = wait_until(lambda: server.flood_streams == 0 and server.open_streams() == 1
                and c.get_health()["last_applied_revision"] == server.revision
                and c.get_health()["state"] == "streaming", 60)
after = peak_rss()
h = c.get_health()
print(json.dumps({
    "converged": ok,
    "rss_before": before,
    "rss_after": after,
    "growth": after - before,
    "budget": budget,
    "backlog_peaks": [s.backlog_peak for s in created],
    "overflowed": sum(1 for s in created if s.overflowed),
    "flood_events_sent": server.counters["flood_events"],
    "reconnect_count": h["reconnect_count"],
    "last_error": h["last_error"],
}))
c.close()
server.stop()
"""


@pytest.mark.skipif(sys.platform == "win32", reason="resource (ru_maxrss) is POSIX-only")
def test_peak_rss_growth_stays_within_budget_plus_32_mib(tmp_path: Path) -> None:
    budget = 16 * MiB
    script = tmp_path / "rss.py"
    script.write_text(RSS_SCRIPT, encoding="utf-8")
    # A fresh interpreter, so ru_maxrss (the process's peak) is not some
    # other test's.
    out = subprocess.run([sys.executable, str(script), str(Path(__file__).parent), str(budget)],
                         capture_output=True, text=True, timeout=120, env={**os.environ, "PYTHONUNBUFFERED": "1"})
    assert out.returncode == 0, out.stderr
    result = json.loads(out.stdout.strip().splitlines()[-1])
    print(f"\npeak RSS growth {result['growth'] / MiB:.1f} MiB (limit {(budget + 32 * MiB) / MiB:.0f} MiB); "
          f"backlog peaks {[round(p / MiB, 1) for p in result['backlog_peaks']]} MiB; "
          f"{result['flood_events_sent']} flood events sent, {result['overflowed']} streams dropped")
    assert result["converged"], result
    assert result["overflowed"] >= 1, result
    assert all(peak <= budget for peak in result["backlog_peaks"]), result
    assert result["growth"] <= budget + 32 * MiB, result
