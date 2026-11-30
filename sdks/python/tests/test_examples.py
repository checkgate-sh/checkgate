"""The examples and tools compile, and the Django and Flask examples serve
flags under real ``gunicorn -w 2 --preload`` (#86): a client in each worker,
none in the master, closed on a graceful shutdown.

The gunicorn tests need gunicorn, Django and Flask; they are skipped when
those are not installed, unless CHECKGATE_REQUIRE_EXAMPLES=1 (CI) makes a
missing one a failure. gunicorn does not run on Windows."""

from __future__ import annotations

import os
import py_compile
import re
import signal
import socket
import subprocess
import sys
import time
from collections import Counter
from importlib.metadata import version
from importlib.util import find_spec
from pathlib import Path
from typing import Iterator

import pytest
from fake_server import FakeServer, flag, wait_until

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT / "examples"
FILES = sorted(EXAMPLES.rglob("*.py")) + sorted((ROOT / "tool").glob("*.py"))


@pytest.mark.parametrize("path", FILES, ids=[str(p.relative_to(ROOT)) for p in FILES])
def test_compiles(path: Path) -> None:
    py_compile.compile(str(path), doraise=True, cfile=None, optimize=-1, quiet=0)


def test_no_gunicorn_conf_is_loaded_implicitly() -> None:
    # gunicorn loads ./gunicorn.conf.py from the working directory without
    # being asked; one framework's settings there break the other's command.
    assert not (EXAMPLES / "gunicorn.conf.py").exists()


def require(*modules: str) -> None:
    if sys.platform == "win32":
        pytest.skip("gunicorn does not run on Windows")
    missing = [m for m in modules if find_spec(m) is None]
    if missing:
        if os.environ.get("CHECKGATE_REQUIRE_EXAMPLES") == "1":
            pytest.fail(f"CHECKGATE_REQUIRE_EXAMPLES=1 but not installed: {', '.join(missing)}")
        pytest.skip(f"not installed: {', '.join(missing)}")


@pytest.fixture
def flag_server() -> Iterator[FakeServer]:
    s = FakeServer(heartbeat_ms=1000)
    s.url = s.start()
    s.upsert(flag("new-checkout"))
    s.upsert(flag("new-homepage"))
    yield s
    s.stop()


DJANGO_SETTINGS = """
import os

SECRET_KEY = "test-only"
DEBUG = False
ALLOWED_HOSTS = ["127.0.0.1", "localhost"]
INSTALLED_APPS = [
    "django.contrib.contenttypes",
    "django.contrib.auth",
    "django.contrib.sessions",
    "django_app",
]
MIDDLEWARE = [
    "django.contrib.sessions.middleware.SessionMiddleware",
    "django.contrib.auth.middleware.AuthenticationMiddleware",
]
ROOT_URLCONF = "django_app.urls"
DATABASES = {"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": ":memory:"}}
USE_TZ = True
CHECKGATE_URL = os.environ["CHECKGATE_URL"]
CHECKGATE_SDK_KEY = os.environ["CHECKGATE_SDK_KEY"]
"""


class Gunicorn:
    """One gunicorn master started from examples/, its log in a file."""

    def __init__(self, args: list[str], env: dict[str, str], log: Path) -> None:
        self.log_path = log
        self._log = open(log, "w", encoding="utf-8")
        # The access log names the worker (%(p)s: its pid) behind each request.
        options = ["-w", "2", "--preload", "-b", "127.0.0.1:0", "--access-logfile", "-",
                   "--access-logformat", "access pid=%(p)s %(r)s %(s)s", "--log-level", "info"]
        if tuple(int(x) for x in re.findall(r"\d+", version("gunicorn"))[:2]) >= (25, 1):
            options.append("--no-control-socket")  # else one in $HOME, shared by every test run
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "gunicorn", *options, *args],
            cwd=EXAMPLES, env=env, stdout=self._log, stderr=subprocess.STDOUT)

    def text(self) -> str:
        return self.log_path.read_text(encoding="utf-8", errors="replace")

    def wait_booted(self) -> tuple[int, set[int]]:
        def booted() -> bool:
            return bool(re.search(r"Listening at: http://127\.0\.0\.1:\d+", self.text())) and \
                len(re.findall(r"Booting worker with pid: \d+", self.text())) >= 2

        if not wait_until(lambda: booted() or self.proc.poll() is not None, 30, 0.05) or not booted():
            pytest.fail(f"gunicorn did not boot (exit {self.proc.poll()}):\n{self.text()}")
        port = int(re.search(r"Listening at: http://127\.0\.0\.1:(\d+)", self.text()).group(1))  # type: ignore[union-attr]
        workers = {int(p) for p in re.findall(r"Booting worker with pid: (\d+)", self.text())}
        return port, workers

    def served_by(self) -> Counter[tuple[int, str, int]]:
        """(worker pid, request line, status) of each request served so far."""
        return Counter((int(pid), line, int(status))
                       for pid, line, status in re.findall(r"access pid=<(\d+)> (.+?) (\d{3})", self.text()))

    def stop(self) -> int:
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)  # graceful: workers finish and exit
        try:
            return self.proc.wait(30)
        finally:
            self._log.close()

    def kill(self) -> None:
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait(10)
        self._log.close()


def get(port: int, path: str, sock: socket.socket | None = None) -> tuple[int, str]:
    s = sock or socket.create_connection(("127.0.0.1", port), timeout=10)
    with s:
        s.sendall(f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n".encode())
        chunks = []
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    head, _, body = b"".join(chunks).partition(b"\r\n\r\n")
    return int(head.split()[1]), body.decode("utf-8", errors="replace")


def serve_in_both_workers(g: Gunicorn, port: int, workers: set[int], path: str, expected: str) -> None:
    """Requests `path` until each worker has answered it, and checks every
    answer is the flag's server-side value (not the default, not an error)."""
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        # Hold one worker on an idle connection (a sync worker reads its
        # request before accepting another), so the request goes to the other.
        held = socket.create_connection(("127.0.0.1", port), timeout=10)
        time.sleep(0.2)
        status, body = get(port, path)
        assert status == 200 and expected in body, (status, body, g.text())
        status, body = get(port, path, held)
        assert status == 200 and expected in body, (status, body, g.text())
        served = {pid for (pid, line, code) in wait_for_access(g, 2) if path in line and code == 200}
        if served >= workers:
            return
    pytest.fail(f"not every worker served {path}:\n{g.text()}")


def wait_for_access(g: Gunicorn, at_least: int) -> Counter[tuple[int, str, int]]:
    wait_until(lambda: sum(g.served_by().values()) >= at_least, 5)
    return g.served_by()


def run_example(tmp_path: Path, flag_server: FakeServer, args: list[str], extra_env: dict[str, str],
                path: str, expected: str, closes_on_exit: bool) -> None:
    env = {**os.environ, "CHECKGATE_URL": flag_server.url, "CHECKGATE_SDK_KEY": flag_server.sdk_key,
           "PYTHONPATH": os.pathsep.join([str(tmp_path), os.environ.get("PYTHONPATH", "")]), **extra_env}
    g = Gunicorn(args, env, tmp_path / "gunicorn.log")
    try:
        port, workers = g.wait_booted()
        assert g.proc.pid not in workers and len(workers) == 2
        serve_in_both_workers(g, port, workers, path, expected)
        # One stream per worker, none from the master.
        assert wait_until(lambda: flag_server.open_streams() == 2, 10), g.text()
        time.sleep(0.3)
        assert flag_server.counters["streams_opened"] == 2, g.text()
        assert "CheckgateForkError" not in g.text() and "Traceback" not in g.text(), g.text()

        assert g.stop() == 0, g.text()
        log = g.text()
        if closes_on_exit:
            closed = {int(p) for p in re.findall(r"Checkgate client closed \(pid: (\d+)\)", log)}
            assert closed == workers, log
        assert "Traceback" not in log, log
        assert wait_until(lambda: flag_server.open_streams() == 0, 5)
    finally:
        g.kill()


def test_django_example_under_gunicorn_preload(tmp_path: Path, flag_server: FakeServer) -> None:
    require("gunicorn", "django")
    (tmp_path / "cg_example_settings.py").write_text(DJANGO_SETTINGS, encoding="utf-8")
    run_example(tmp_path, flag_server,
                ["-c", "gunicorn_django.conf.py", "django.core.wsgi:get_wsgi_application()"],
                {"DJANGO_SETTINGS_MODULE": "cg_example_settings"},
                "/checkout", '"checkout": "v2"', closes_on_exit=True)


def test_flask_example_documented_command_boots_from_examples(tmp_path: Path, flag_server: FakeServer) -> None:
    # The command as documented in flask_app.py, run from examples/.
    require("gunicorn", "flask")
    run_example(tmp_path, flag_server, ["flask_app:create_app()"], {}, "/?user=u1", '"homepage":"new"',
                closes_on_exit=False)


def test_flask_example_with_its_gunicorn_config(tmp_path: Path, flag_server: FakeServer) -> None:
    require("gunicorn", "flask")
    run_example(tmp_path, flag_server, ["-c", "gunicorn_flask.conf.py", "flask_app:create_app()"], {},
                "/?user=u1", '"homepage":"new"', closes_on_exit=True)
