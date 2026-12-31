"""Worker entry point: `python -m openmix_worker --port 8765`.

The Electron main process spawns this and passes a free port. Binding is pinned
to 127.0.0.1: the service reads the user's music files, so it must never be
reachable from the network.
"""

from __future__ import annotations

import argparse


def main() -> None:
    parser = argparse.ArgumentParser(prog="openmix_worker", description="OpenMix analysis worker")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--log-level", default="warning")
    args = parser.parse_args()

    if args.host not in ("127.0.0.1", "localhost", "::1"):
        raise SystemExit("refusing to bind the analysis worker to a non-loopback address")

    import uvicorn  # noqa: PLC0415 - imported here so --help works without uvicorn

    from .api import app

    uvicorn.run(app, host=args.host, port=args.port, log_level=args.log_level)


if __name__ == "__main__":
    main()
