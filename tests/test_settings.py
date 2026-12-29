"""Verify the public Settings object."""

from __future__ import annotations

import pathlib

import pytest
import seex


def test_settings_expose_local_storage_fields(tmp_path: pathlib.Path) -> None:
    settings = seex.Settings(
        catalog_backend="sqlite",
        catalog_path=tmp_path / "catalog.sqlite",
        data_path=tmp_path / "data",
    )

    assert settings.catalog_backend == "sqlite"
    assert settings.catalog_path == tmp_path / "catalog.sqlite"
    assert settings.data_path == tmp_path / "data"
    assert settings.metric_queue_capacity == 65536
    assert not hasattr(settings, "s3_endpoint")


@pytest.mark.parametrize("capacity", [0, 1_048_577])
def test_settings_reject_invalid_queue_capacity(capacity: int) -> None:
    with pytest.raises(ValueError, match="metric_queue_capacity"):
        seex.Settings(metric_queue_capacity=capacity)


@pytest.mark.parametrize("backend", ["duckdb", "postgres"])
def test_settings_reject_non_sqlite_catalogs(backend: str) -> None:
    with pytest.raises(ValueError, match="catalog_backend must be 'sqlite'"):
        seex.Settings(catalog_backend=backend)  # type: ignore[reportArgumentType]


@pytest.mark.parametrize(
    "settings",
    [
        seex.Settings(data_path="s3://bucket/seex"),
        seex.Settings(data_path="http://bucket/seex"),
        seex.Settings(catalog_path="s3://bucket/catalog.ducklake"),
    ],
)
def test_init_rejects_remote_storage_paths(tmp_path: pathlib.Path, settings: seex.Settings) -> None:
    with pytest.raises(seex.InvalidConfigurationError, match="configuration is invalid"):
        seex.init(dir=tmp_path, settings=settings)
    assert not list(tmp_path.iterdir())


@pytest.mark.parametrize("root", ["s3://bucket/runs", pathlib.Path("s3://bucket/runs")])
def test_init_rejects_remote_root_before_creating_a_store(
    tmp_path: pathlib.Path, monkeypatch: pytest.MonkeyPatch, root: str | pathlib.Path
) -> None:
    monkeypatch.chdir(tmp_path)
    with pytest.raises(seex.InvalidConfigurationError, match="configuration is invalid"):
        seex.init(dir=root)
    assert not list(tmp_path.iterdir())
