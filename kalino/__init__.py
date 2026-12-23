"""Kalino: talk to your computer, see what it is about to do, stop it any time."""
import os

__version__ = "0.2.0"
# ONNX Runtime's own builds report to Microsoft (a device id, the program's path) unless told not to before they load.
os.environ.setdefault("ORT_DISABLE_TELEMETRY", "1")
