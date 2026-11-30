from django.urls import path

from . import views

urlpatterns = [
    path("checkout", views.checkout),
    path("health/flags", views.flag_health),
]
