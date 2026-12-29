"""Verify the SQLite catalog and DuckLake-managed local data."""

from __future__ import annotations

import pathlib
import sqlite3
import time

import pytest
import seex


def test_local_storage_accepts_custom_catalog_and_data_paths(tmp_path: pathlib.Path) -> None:
    root_path = tmp_path / "seex"
    data_path = tmp_path / "custom-data"
    catalog_path = tmp_path / "catalog" / "custom-catalog.db"
    settings = seex.Settings(
        data_path=data_path,
        catalog_backend="sqlite",
        catalog_path=catalog_path,
    )
    run = seex.init(
        project="project-1",
        dir=root_path,
        id="run-1",
        name="baseline",
        settings=settings,
    )
    run.log({"train/loss": 0.25, "eval/accuracy": 0.8}, step=0)
    run.log({"train/loss": 0.125}, step=1)
    run.log({"train/loss": 0.0625}, step=1)
    run.finish()
    diagnostics = run.diagnostics()

    assert run.status == "finished"
    assert diagnostics.last_flush_status == "succeeded"
    assert any(
        (data_path / "main" / "metric_points" / "run_id=run-1" / "metric_key_encoded=train%252Floss").glob("*.parquet")
    )
    assert catalog_path.is_file()
    assert data_path.is_dir()


@pytest.mark.parametrize("exit_code, expected_status", [(0, "finished"), (1, "failed")])
def test_short_run_metrics_flush_from_inline_to_parquet(
    tmp_path: pathlib.Path, exit_code: int, expected_status: str
) -> None:
    root_path = tmp_path / "seex"
    data_path = tmp_path / "data"
    settings = seex.Settings(data_path=data_path)
    run = seex.init(
        project="project-1",
        dir=root_path,
        id="run-1",
        name="baseline",
        settings=settings,
    )
    for step in range(16):
        run.log({"train/loss": float(step)}, step=step)

    _wait_for_drain(run)
    assert not list((data_path / "main" / "metric_points").rglob("*.parquet"))

    run.finish(exit_code)
    partition_path = data_path / "main" / "metric_points" / "run_id=run-1" / "metric_key_encoded=train%252Floss"

    assert run.status == expected_status
    assert any(partition_path.glob("*.parquet"))


def test_sqlite_catalog_file_contains_ducklake_and_seex_state(
    tmp_path: pathlib.Path,
) -> None:
    root_path = tmp_path / "seex"
    catalog_path = root_path / ".seex" / "catalog.sqlite"
    settings = seex.Settings(catalog_backend="sqlite")
    run = seex.init(
        project="project-1",
        dir=root_path,
        id="run-1",
        name="baseline",
        settings=settings,
    )
    run.log({"train/loss": 0.25}, step=0)
    _wait_for_drain(run)

    tables_before_flush = _sqlite_table_names(catalog_path)
    inline_tables = [table for table in tables_before_flush if table.startswith("ducklake_inlined_data_")]
    assert "ducklake_metadata" in tables_before_flush
    assert "ducklake_table" in tables_before_flush
    assert "seex_projects" in tables_before_flush
    assert "seex_runs" in tables_before_flush
    assert "seex_metric_aggregates" in tables_before_flush
    assert inline_tables
    assert _sqlite_table_count(catalog_path, "seex_projects") == 1
    assert _sqlite_table_count(catalog_path, "seex_runs") == 1
    assert sum(_sqlite_table_count(catalog_path, table) for table in inline_tables) >= 1

    run.finish()

    assert _sqlite_table_count(catalog_path, "seex_metric_aggregates") == 1
    assert _sqlite_table_count(catalog_path, "ducklake_data_file") >= 1


def _wait_for_drain(run: seex.Run) -> None:
    deadline = time.monotonic() + 5.0
    while run.diagnostics().pending_reports != 0:
        if time.monotonic() >= deadline:
            raise AssertionError("timed out waiting for metric persistence")
        time.sleep(0.01)


def _sqlite_table_names(catalog_path: pathlib.Path) -> set[str]:
    with sqlite3.connect(catalog_path) as connection:
        rows = connection.execute("SELECT name FROM sqlite_master WHERE type = 'table'").fetchall()
    return {str(row[0]) for row in rows}


def _sqlite_table_count(catalog_path: pathlib.Path, table_name: str) -> int:
    if not table_name.replace("_", "").isalnum():
        raise ValueError(f"invalid SQLite table name: {table_name}")
    with sqlite3.connect(catalog_path) as connection:
        count = connection.execute(f'SELECT count(*) FROM "{table_name}"').fetchone()
    if count is None:
        raise AssertionError(f"missing SQLite count for {table_name}")
    return int(count[0])
