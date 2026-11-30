"""Offline snapshot persistence (#77): debounced, encoded and written outside
the client lock, never older over newer, flushed by close()."""

from __future__ import annotations

import json
import math
import statistics
import threading
import time
from pathlib import Path
from typing import Any, Callable, Optional

import pytest
from fake_server import ENV_ID, FakeServer, flag, frame, wait_until

from checkgate import CheckgateClient, CheckgateTimeoutError, FileStorage, MemoryStorage

Make = Callable[..., CheckgateClient]


class RecordingStorage(MemoryStorage):
    """A MemoryStorage that records each write: (monotonic time, payload)."""

    def __init__(self, inner: Any = None) -> None:
        super().__init__()
        self.inner = inner
        self.writes: list[tuple[float, str]] = []
        self.fail = False

    def set_item(self, key: str, value: str) -> None:
        if self.fail:
            raise OSError("disk full")
        if self.inner is not None:
            self.inner.set_item(key, value)
        super().set_item(key, value)
        self.writes.append((time.monotonic(), value))


class TimedLock:
    """Stands in for the client's state lock: records how long each
    acquisition is held, and by which thread."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._since = 0.0
        self.owner: Optional[int] = None
        self.holds: list[float] = []

    def acquire(self, blocking: bool = True, timeout: float = -1) -> bool:
        ok = self._lock.acquire(blocking, timeout)
        if ok:
            self._since = time.perf_counter()
            self.owner = threading.get_ident()
        return ok

    def release(self) -> None:
        self.holds.append(time.perf_counter() - self._since)
        self.owner = None
        self._lock.release()

    def locked(self) -> bool:
        return self._lock.locked()

    def __enter__(self) -> bool:
        return self.acquire()

    def __exit__(self, *exc: object) -> None:
        self.release()


def p99(values: list[float]) -> float:
    return statistics.quantiles(values, n=100, method="inclusive")[98] if len(values) > 1 else values[0]


def updates(start_rev: int, count: int, key: str = "a") -> str:
    """`count` UPSERTs of `key`, one frame string, each a new version."""
    return "".join(
        frame("update", {"type": "UPSERT", "env_id": ENV_ID, "revision": start_rev + i,
                         "flag": flag(key, flag_type="string", default_value=f"v{start_rev + i}")})
        for i in range(count))


def test_option_validation() -> None:
    for bad in (0, -1, math.inf, True, "500"):
        with pytest.raises(ValueError):
            CheckgateClient("http://x", persist_interval_ms=bad)  # type: ignore[arg-type]
    assert CheckgateClient("http://x").persist_interval_ms == 500


def test_a_burst_of_1000_deltas_is_written_at_most_once_per_interval(server: FakeServer, make_client: Make) -> None:
    storage = RecordingStorage()
    server.upsert(flag("a"))
    c = make_client(server.url, storage=storage)
    c.connect(timeout=5)
    assert wait_until(lambda: len(storage.writes) == 1)  # the bootstrap
    time.sleep(c.persist_interval_ms / 1000.0)  # the next write may go at once
    storage.writes.clear()
    applied: list[float] = []
    c.on_change(lambda key: applied.append(time.monotonic()))

    server.send(updates(100, 1000))  # 1,000 deltas, as fast as they can be applied
    assert wait_until(lambda: len(applied) == 1000, 10)
    burst = applied[-1] - applied[0]
    # The last write of the burst is not lost: it lands one interval later at most.
    assert wait_until(lambda: storage.writes and json.loads(storage.writes[-1][1])["a"]["default_value"] == "v1099",
                      5)
    time.sleep(2 * c.persist_interval_ms / 1000.0)  # nothing else is coming
    interval = c.persist_interval_ms / 1000.0
    duration = max(1.0, burst)  # "1,000 deltas within 1 s"
    allowed = 1 + math.ceil(duration / interval)
    print(f"\n1000 deltas applied in {burst * 1000:.0f} ms: {len(storage.writes)} writes "
          f"(at most {allowed} allowed at a {c.persist_interval_ms:.0f} ms interval)")
    assert 1 <= len(storage.writes) <= allowed
    gaps = [b[0] - a[0] for a, b in zip(storage.writes, storage.writes[1:])]
    assert all(g >= interval * 0.9 for g in gaps), gaps
    assert c.get_health()["offline_cache"]["last_persist_at_ms"] is not None


def test_close_flushes_the_newest_snapshot_and_it_survives_a_restart(server: FakeServer, make_client: Make,
                                                                     tmp_path: Path) -> None:
    storage = RecordingStorage(FileStorage(tmp_path / "cache"))
    server.upsert(flag("a"))
    # An interval far longer than the test: only the leading write and close() write.
    c = make_client(server.url, storage=storage, persist_interval_ms=60_000)
    c.connect(timeout=5)
    assert wait_until(lambda: len(storage.writes) == 1)
    applied: list[str] = []
    c.on_change(applied.append)
    server.send(updates(100, 200))
    assert wait_until(lambda: len(applied) == 200, 10)
    assert len(storage.writes) == 1  # debounced: still the bootstrap snapshot
    c.close()
    assert len(storage.writes) == 2
    assert json.loads(storage.writes[-1][1])["a"]["default_value"] == "v299"

    server.stream_mode = server.snapshot_mode = "refuse"
    second = make_client(server.url, storage=FileStorage(tmp_path / "cache"))
    with pytest.raises(CheckgateTimeoutError):
        second.connect(timeout=0.5)
    assert second.get_value("a", "u") == "v299"
    assert second.get_health()["source"] == "offline_cache"


def test_close_without_changes_writes_nothing(server: FakeServer, make_client: Make) -> None:
    storage = RecordingStorage()
    server.upsert(flag("a"))
    c = make_client(server.url, storage=storage)
    c.connect(timeout=5)
    assert wait_until(lambda: len(storage.writes) == 1)
    time.sleep(0.1)
    c.close()
    assert len(storage.writes) == 1


def test_an_older_snapshot_never_overwrites_a_newer_one(server: FakeServer, make_client: Make) -> None:
    storage = RecordingStorage()
    server.upsert(flag("a"))
    c = make_client(server.url, storage=storage)
    c.connect(timeout=5)
    assert wait_until(lambda: len(storage.writes) == 1)
    with c._lock:
        older = c._take_snapshot_now()
        c._flag_cache["a"] = flag("a", flag_type="string", default_value="newer")
        newer = c._take_snapshot_now()
    c._write_snapshot(*newer)
    c._write_snapshot(*older)  # e.g. the sync thread's write, finishing after close()'s
    assert len(storage.writes) == 2
    assert json.loads(storage.writes[-1][1])["a"]["default_value"] == "newer"


def test_a_failed_write_keeps_the_flags_and_is_retried(server: FakeServer, make_client: Make) -> None:
    storage = RecordingStorage()
    storage.fail = True
    server.upsert(flag("a"))
    c = make_client(server.url, storage=storage, persist_interval_ms=50)
    c.connect(timeout=5)
    server.upsert(flag("a", flag_type="string", default_value="x"))
    assert wait_until(lambda: c.get_value("a", "u") == "x")
    time.sleep(0.2)
    assert storage.writes == [] and c.get_health()["offline_cache"]["last_persist_at_ms"] is None
    assert c.get_value("a", "u") == "x" and c.is_ready()
    storage.fail = False
    c.close()  # still owed: written now
    assert len(storage.writes) == 1 and json.loads(storage.writes[0][1])["a"]["default_value"] == "x"


def test_lock_hold_and_evaluation_latency_while_persisting_10000_flags(make_client: Make, tmp_path: Path,
                                                                       monkeypatch: pytest.MonkeyPatch) -> None:
    server = FakeServer()
    server.url = server.start()
    try:
        for i in range(10_000):
            server.upsert(flag(f"f{i}", description=f"flag {i}",
                               rules=[{"attribute": "plan", "operator": "equals", "values": ["pro"]}]),
                          broadcast=False)
        storage = RecordingStorage(FileStorage(tmp_path / "cache"))  # real files, fsync included
        c = make_client(server.url, storage=storage, persist_interval_ms=100)
        lock = TimedLock()
        c._lock = lock  # type: ignore[assignment]
        # Each write must run without the lock held by its own thread.
        write = c._write_snapshot
        encode_times: list[float] = []
        writes_under_lock: list[int] = []

        def checked_write(*args: Any, **kwargs: Any) -> None:
            if lock.owner == threading.get_ident():
                writes_under_lock.append(1)
            started = time.perf_counter()
            write(*args, **kwargs)
            encode_times.append(time.perf_counter() - started)

        monkeypatch.setattr(c, "_write_snapshot", checked_write)
        c.connect(timeout=60)
        assert wait_until(lambda: len(storage.writes) >= 1, 10)

        lock.holds.clear()
        storage.writes.clear()
        stop = threading.Event()
        evals: list[float] = []
        status: list[float] = []

        def evaluate() -> None:
            i = 0
            while not stop.is_set():
                key = f"f{i % 10_000}"
                started = time.perf_counter()
                c.is_enabled(key, "u", {"plan": "pro"})
                evals.append(time.perf_counter() - started)
                i += 1

        def poll_status() -> None:
            while not stop.is_set():
                started = time.perf_counter()
                c.get_status()
                status.append(time.perf_counter() - started)
                time.sleep(0.001)

        def keep_dirty() -> None:
            # The whole 10,000-flag set is due for a write every interval.
            while not stop.is_set():
                c._soon(c._persist_cache)
                time.sleep(0.01)

        threads = [threading.Thread(target=f) for f in (evaluate, poll_status, keep_dirty)]
        for t in threads:
            t.start()
        time.sleep(2.0)
        stop.set()
        for t in threads:
            t.join()

        holds = list(lock.holds)
        written = len(storage.writes)
        print(f"\n10,000 flags, {written} snapshot writes in 2 s "
              f"(encode + write {statistics.median(encode_times[-written:]) * 1000:.1f} ms median, outside the lock): "
              f"lock hold p50 {statistics.median(holds) * 1e6:.0f} us, p99 {p99(holds) * 1e6:.0f} us, "
              f"max {max(holds) * 1e6:.0f} us over {len(holds)} holds; "
              f"evaluation p50 {statistics.median(evals) * 1e6:.1f} us, p99 {p99(evals) * 1e6:.1f} us, "
              f"max {max(evals) * 1000:.1f} ms over {len(evals)} evaluations; "
              f"get_status p99 {p99(status) * 1e6:.0f} us")
        assert written >= 5, written
        assert len(json.loads(storage.writes[-1][1])) == 10_000
        assert not writes_under_lock
        assert p99(holds) <= 0.001
        assert p99(evals) <= 0.001
    finally:
        server.stop()
