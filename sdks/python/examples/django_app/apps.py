"""Django: one Checkgate client per process, created after any fork.

Add ``"django_app"`` (this package) to ``INSTALLED_APPS``, set
``CHECKGATE_URL`` / ``CHECKGATE_SDK_KEY`` in settings, include
``django_app.urls``, and use ``django_app.flags.get_client()`` in views (see
``views.py``).

``ready()`` deliberately does not create the client. With gunicorn
``--preload`` (or uWSGI's default ``lazy-apps = false``) it runs once in the
master before the workers fork, and a client created there raises
``CheckgateForkError`` in every worker. ``flags.get_client()`` creates it on
first use in the worker instead, which works with or without preloading;
``gunicorn_django.conf.py`` connects it as soon as each worker is up
(``post_worker_init``) and closes it on a graceful shutdown (``worker_exit``).
For uWSGI, call ``flags.start()`` from a ``@uwsgidecorators.postfork``
function. ``manage.py runserver`` creates it in the serving process on the
first request.
"""

from django.apps import AppConfig


class CheckgateConfig(AppConfig):
    name = "django_app"
