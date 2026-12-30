"""Read local training data or launch the Seex desktop application."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import shutil
import sys
from collections.abc import Sequence

from seex import _seex

_APP_BINARY = "seex-app"


def _literal(value: str) -> str:
    return "--" if value == "\0" else value


def _step(text: str) -> int:
    step = int(text)
    if not -(2**63) <= step < 2**63:
        raise argparse.ArgumentTypeError("Step must be a signed 64-bit integer")
    return step


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="seex")
    resources = parser.add_subparsers(dest="resource", required=True)
    app = resources.add_parser("app", help="launch the Seex desktop application")
    app.add_argument("project_path", nargs="?", type=pathlib.Path)
    read = resources.add_parser(
        "read",
        help="read local projects or Run summaries as JSON",
        description="List projects or read every Run in one project as JSON, newest first. "
        "Metric filters keep Runs with missing data. No Viewer required.",
        epilog="count includes repeated Steps. endStep is the greatest Step as a string. "
        "min and max span the whole series, not just endStep. Non-finite extrema are null "
        "but finished or failed Runs may already store them as zero. Use seex points for raw observations.",
    )
    read.add_argument(
        "root",
        type=_literal,
        metavar="ROOT",
        help="local directory containing .seex/; put -- before ROOT for IDs or keys starting with -",
    )
    read.add_argument("project", type=_literal, metavar="PROJECT", nargs="?", help="project ID; omit to list projects")
    read.add_argument("metrics", type=_literal, metavar="METRIC", nargs="*", help="exact keys to include; default: all")
    points = resources.add_parser(
        "points",
        help="read unsampled observations from one Run as JSON",
        description="Read every committed observation for the selected metrics, ordered by Step. "
        "Equal Steps are retained in unspecified order. No sampling or interpolation.",
        epilog="Discover IDs and keys with seex read. Use -- before ROOT for literal arguments starting with -. "
        "Steps are decimal strings. Non-finite values are null with a nonFinite tag. "
        "An empty array means no observations in range. Omit bounds to read the entire series into memory.",
        allow_abbrev=False,
    )
    points.add_argument("root", type=_literal, metavar="ROOT", help="local directory containing .seex/")
    points.add_argument("project", type=_literal, metavar="PROJECT", help="project ID")
    points.add_argument("run", type=_literal, metavar="RUN", help="Run ID in this project")
    points.add_argument("metrics", type=_literal, metavar="METRIC", nargs="+", help="one or more exact metric keys")
    points.add_argument("--start-step", type=_step, metavar="N", help="include Steps >= N")
    points.add_argument("--end-step", type=_step, metavar="N", help="include Steps < N; must exceed start or -2^63")
    return parser


def _launch_app(project_path: pathlib.Path | None) -> int:
    binary = shutil.which(_APP_BINARY)
    if binary is None:
        print(
            "seex-app was not found on PATH; install the Seex desktop app and ensure its binary is available on PATH",
            file=sys.stderr,
        )
        return 1
    arguments = [binary]
    if project_path is not None:
        arguments.append(os.fspath(project_path))
    try:
        os.execv(binary, arguments)
    except OSError as error:
        print(f"failed to launch seex-app: {error}", file=sys.stderr)
        return 1
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """Run the selected Seex command."""
    parser = _build_parser()
    tokens = list(sys.argv[1:] if argv is None else argv)
    # Python 3.11 argparse strips a '--' from *each* positional. Protect literal
    # ones after the separator with a sentinel that cannot occur in OS arguments.
    if tokens and tokens[0] in ("read", "points") and "--" in tokens:
        start = tokens.index("--") + 1
        tokens[start:] = ["\0" if s == "--" else s for s in tokens[start:]]
    args = parser.parse_args(tokens)
    if args.resource == "app":
        return _launch_app(args.project_path)
    try:
        if args.resource == "points":
            start, end = args.start_step, args.end_step
            if end is not None and end <= (start if start is not None else -(2**63)):
                parser.error("--end-step must be greater than the first included Step")
            if not all(args.metrics):
                parser.error("metric keys must be nonempty")
            data = _seex._points(args.root, args.project, args.run, args.metrics, start, end)
        else:
            data = _seex._read(args.root, args.project, set(args.metrics))
        print(json.dumps(data, allow_nan=False, separators=(",", ":")))
    except (_seex.SeexError, OSError, ValueError) as error:
        print(f"seex {args.resource}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
