"""gunicorn settings for the Flask example, with or without ``--preload``.

    cd sdks/python/examples
    gunicorn -c gunicorn_flask.conf.py 'flask_app:create_app()'

``get_flags()`` creates the client lazily, in the worker that first uses it,
so preloading is safe; ``worker_exit`` closes it on a graceful shutdown.
"""

preload_app = True
workers = 4


def worker_exit(server, worker):
    from flask_app import close_flags

    if close_flags(worker.wsgi):
        server.log.info("Checkgate client closed (pid: %s)", worker.pid)
