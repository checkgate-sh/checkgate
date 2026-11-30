"""gunicorn settings for the Django example, with or without ``--preload``.

    # mysite: your project, with "django_app" in INSTALLED_APPS
    gunicorn -c gunicorn_django.conf.py mysite.wsgi

The client is created in each worker after the fork, never in the master:
``AppConfig.ready()`` does not create it (with ``--preload`` it runs in the
master), ``post_worker_init`` connects it once the worker has loaded the app,
and ``worker_exit`` closes it on a graceful shutdown.

The file name is not ``gunicorn.conf.py`` on purpose: gunicorn loads
``./gunicorn.conf.py`` automatically, and this one imports Django, which would
break every other app started from this directory (see gunicorn_flask.conf.py).
"""

preload_app = True
workers = 4


def post_worker_init(worker):
    # In the worker, after the fork and after Django is set up (also without
    # --preload, where post_fork would run before the app is loaded).
    from django_app import flags

    flags.start()


def worker_exit(server, worker):
    from django_app import flags

    if flags.stop():
        server.log.info("Checkgate client closed (pid: %s)", worker.pid)
