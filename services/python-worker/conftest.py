"""Makes `openmix_worker` importable when the package is not pip-installed.

pytest puts this directory on sys.path because it holds the root conftest, so the
tests exercise the same code the worker process runs.
"""
