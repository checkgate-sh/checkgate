"""The process's Checkgate client, created in the process that uses it.

``get_client()`` creates (and connects) it on first use, so a client is never
created in a gunicorn or uWSGI master that forks workers later, and a worker
never uses one it inherited. ``start()`` does the same eagerly: call it once
the worker is up (gunicorn ``post_worker_init``, uWSGI ``@postfork``).
``stop()`` closes it (gunicorn ``worker_exit``; ``atexit`` otherwise).
"""

import atexit
import os
import threading
from typing import Optional

from django.conf import settings

from checkgate import CheckgateClient, CheckgateTimeoutError

_lock = threading.Lock()
_client: Optional[CheckgateClient] = None
_pid: Optional[int] = None


def get_client() -> CheckgateClient:
    """This process's client, created on first use (after any fork)."""
    global _client, _pid
    client = _client
    if client is None or _pid != os.getpid():
        with _lock:
            if _client is None or _pid != os.getpid():
                _client = CheckgateClient(settings.CHECKGATE_URL, settings.CHECKGATE_SDK_KEY)
                _pid = os.getpid()
                try:
                    # Blocks up to 5 s for the first flag set; after that,
                    # evaluations fall back to defaults until it arrives.
                    _client.connect(timeout=5)
                except CheckgateTimeoutError:
                    pass
                atexit.register(_client.close)
            client = _client
    return client


def start() -> CheckgateClient:
    """Creates and connects this process's client now rather than on the
    first request."""
    return get_client()


def stop() -> bool:
    """Closes this process's client, if it has one. Returns whether it did."""
    global _client
    with _lock:
        client = _client if _pid == os.getpid() else None
        _client = None
    if client is None:
        return False
    client.close()
    return True
