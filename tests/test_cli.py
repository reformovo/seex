"""Verify the Seex launcher and read-only JSON CLI."""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import sqlite3
import time
import typing

import pytest
import seex
from seex import cli


def test_cli_app_replaces_process_with_seex_app(
    tmp_path: pathlib.Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project_path = tmp_path / "project"
    monkeypatch.setattr(shutil, "which", lambda _: "/Applications/Seex.app/Contents/MacOS/seex-app")

    class ExecCalled(Exception):
        pass

    def execv(path: str, arguments: list[str]) -> typing.NoReturn:
        assert path.endswith("seex-app")
        assert arguments == [path, os.fspath(project_path)]
        raise ExecCalled

    monkeypatch.setattr(os, "execv", execv)
    with pytest.raises(ExecCalled):
        cli.main(["app", os.fspath(project_path)])


def test_cli_app_reports_missing_binary(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(shutil, "which", lambda _: None)
    assert cli.main(["app"]) == 1
    assert "seex-app was not found on PATH" in capsys.readouterr().err


def test_read_discovers_projects_and_filters_metrics_not_runs(
    tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]
) -> None:
    config = tmp_path / ".seex/config.toml"
    config.parent.mkdir()
    config.write_text('schema_version = 1\ncatalog_path = "store/catalog.sqlite"\ndata_path = "facts"\n')
    step = 2**53 + 1
    with seex.init(dir=tmp_path, project="train", id="a", name="基线") as run:
        run.log({"eval/loss": 0, "other": 10}, step=step)
        run.log({"eval/loss": 2}, step=step)
        run.log({"eval/loss": 1}, step=step - 1)
    failed = seex.init(dir=tmp_path, project="train", id="b")
    failed.log({"other": 10})
    failed.finish(exit_code=1)
    seex.init(dir=tmp_path, project="other", id="c").finish()

    read = ["read", str(tmp_path)]
    assert cli.main(read) == 0
    assert json.loads(capsys.readouterr().out) == {
        "projects": [{"id": "train", "name": "train"}, {"id": "other", "name": "other"}]
    }
    assert cli.main([*read, "train", "eval/loss"]) == 0
    output = capsys.readouterr()
    assert output.err == ""
    assert json.loads(output.out) == {
        "project": "train",
        "runs": [
            {"id": "b", "name": "b", "status": "failed", "metrics": {}},
            {
                "id": "a",
                "name": "基线",
                "status": "finished",
                "metrics": {"eval/loss": {"count": 3, "endStep": str(step), "min": 0, "max": 2}},
            },
        ],
    }
    assert cli.main([*read, "absent"]) == 1
    output = capsys.readouterr()
    assert not output.out and "absent" in output.err


def test_read_running_summaries_are_valid_json(tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]) -> None:
    settings = seex.Settings(catalog_path=tmp_path / ".seex/catalog.sqlite", data_path=tmp_path / ".seex/data")
    run = seex.init(dir=tmp_path, project="train", settings=settings)
    points = ["points", str(tmp_path), "train", run.run_id, "loss", "score", "low"]
    try:
        run.log({"loss": -1, "score": float("nan"), "low": float("-inf")})
        run.log({"loss": float("inf")})
        deadline = time.monotonic() + 5
        while run.diagnostics().pending_reports:
            assert time.monotonic() < deadline, "timed out waiting for persistence"
            time.sleep(0.01)

        assert cli.main(["read", str(tmp_path), "train"]) == 0
        (row,) = json.loads(capsys.readouterr().out)["runs"]
        assert row["status"] == "running"
        assert row["metrics"] == {
            "low": {"count": 1, "endStep": "0", "min": None, "max": None},
            "loss": {"count": 2, "endStep": "1", "min": -1, "max": None},
            "score": {"count": 1, "endStep": "0", "min": None, "max": None},
        }
        assert cli.main(points) == 0
        live = json.loads(capsys.readouterr().out)
        assert live["run"]["status"] == "running"
        for key, tag in {"loss": "Infinity", "score": "NaN", "low": "-Infinity"}.items():
            point = live["series"][key][-1]
            assert point["value"] is None and point["nonFinite"] == tag
    finally:
        run.finish()
    assert cli.main(["read", str(tmp_path), "train", "loss"]) == 0
    (finished,) = json.loads(capsys.readouterr().out)["runs"]
    assert finished["metrics"]["loss"] == {"count": 2, "endStep": "1", "min": -1, "max": 0}
    assert cli.main(points) == 0
    assert json.loads(capsys.readouterr().out)["series"] == live["series"]


def test_points_preserve_all_observations_and_scope(tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]) -> None:
    config = tmp_path / ".seex/config.toml"
    config.parent.mkdir()
    config.write_text('schema_version = 1\ncatalog_path = "store/catalog.sqlite"\ndata_path = "facts"\n')
    key, step = "验证/score's %", 2**63 - 1
    with seex.init(dir=tmp_path, project="train", id="a", name="基线") as run:
        run.log({key: 0, "--loss": 4, "--": 5}, step=step)
        run.log({key: -2}, step=step)
        for i in range(1025):
            run.log({key: i}, step=i)
    with seex.init(dir=tmp_path, project="other", id="b") as run:
        run.log({key: 123})

    args = ["--", str(tmp_path), "train", "a", key, "--loss", "missing", key, "--"]
    assert cli.main(["points", *args]) == 0
    data = json.loads(capsys.readouterr().out)
    assert data["project"] == "train" and data["run"] == {"id": "a", "name": "基线", "status": "finished"}
    series = data["series"]
    assert set(series) == {key, "--loss", "--", "missing"} and series["missing"] == []
    assert series["--loss"][0]["value"] == 4
    assert series["--"][0]["value"] == 5
    assert [(p["step"], p["value"]) for p in series[key][:-2]] == [(str(i), i) for i in range(1025)]
    assert sorted((p["step"], p["value"]) for p in series[key][-2:]) == [(str(step), -2), (str(step), 0)]
    assert all(isinstance(series[key][0][k], int) for k in ("timestampMs", "ingestedAtMs"))

    assert cli.main(["points", "--start-step", "1024", "--end-step", str(step), *args]) == 0
    assert json.loads(capsys.readouterr().out)["series"] == {
        key: [series[key][1024]],
        "--loss": [],
        "--": [],
        "missing": [],
    }
    assert cli.main(["points", "--start-step", str(step), *args]) == 0
    assert len(json.loads(capsys.readouterr().out)["series"][key]) == 2
    for run_id in ("b", "absent"):
        assert cli.main(["points", str(tmp_path), "train", run_id, key]) == 1
        output = capsys.readouterr()
        assert not output.out and "Run not found" in output.err


@pytest.mark.parametrize(
    "tail",
    [
        [],
        [""],
        ["loss", "--start-step", "5", "--end-step", "5"],
        ["loss", "--end-step", str(-(2**63))],
        ["loss", "--start-step", str(2**63)],
    ],
)
def test_points_requires_keys_and_valid_bounds(tail: list[str], capsys: pytest.CaptureFixture[str]) -> None:
    with pytest.raises(SystemExit) as raised:
        cli.main(["points", "runs", "train", "baseline", *tail])
    assert raised.value.code == 2
    assert not capsys.readouterr().out


def test_cli_preserves_literal_separator_and_rejects_old_versions(
    tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]
) -> None:
    store = tmp_path / ".seex"
    catalog = store / "catalog.sqlite"
    settings = seex.Settings(catalog_path=catalog, data_path=store / "data")
    with seex.init(dir=tmp_path, project="train", id="--", settings=settings) as run:
        run.log({"--": 1, "other": 2}, step=-(2**63))
    read = ["read", "--", str(tmp_path), "train", "--"]
    points = ["points", "--", str(tmp_path), "train", "--", "--"]
    assert cli.main(read) == 0
    assert set(json.loads(capsys.readouterr().out)["runs"][0]["metrics"]) == {"--"}
    assert cli.main(points) == 0
    assert json.loads(capsys.readouterr().out)["series"]["--"][0]["step"] == str(-(2**63))

    with sqlite3.connect(catalog) as conn:
        conn.execute("UPDATE seex_storage_metadata SET value = 4 WHERE key = 'format_version'")
    conn.close()
    for args in (read, points):
        assert cli.main(args) == 1
        output = capsys.readouterr()
        assert not output.out and "format version 4; expected 5" in output.err


def test_read_never_creates_or_substitutes_a_missing_store(
    tmp_path: pathlib.Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    home = tmp_path / "home"
    config = home / ".seex/config.toml"
    config.parent.mkdir(parents=True)
    config.write_text('schema_version = 1\ncatalog_path = "global.sqlite"\ndata_path = "data"\n')
    seex.init(dir=home, project="private").finish()
    assert cli.main(["read", str(home)]) == 0
    assert "private" in capsys.readouterr().out

    monkeypatch.setenv("HOME", str(home))
    store = tmp_path / ".seex"
    store.mkdir()
    for root in (tmp_path, tmp_path / "absent", "s3://bucket/runs"):
        assert cli.main(["read", str(root)]) == 1
        output = capsys.readouterr()
        assert not output.out and output.err.startswith("seex read:")
    # Even broken user settings cannot override a source without a project config.
    config.write_text("invalid TOML")
    assert cli.main(["points", str(tmp_path), "train", "a", "loss"]) == 1
    output = capsys.readouterr()
    assert not output.out and "catalog not found" in output.err
    assert not list(store.iterdir())
    assert not (tmp_path / "absent").exists()


@pytest.mark.parametrize("command", ["projects", "runs", "metrics", "autoresearch"])
def test_removed_read_commands_return_usage_error(
    command: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with pytest.raises(SystemExit) as raised:
        cli.main([command])
    assert raised.value.code == 2
    assert "usage" in capsys.readouterr().err.lower()
