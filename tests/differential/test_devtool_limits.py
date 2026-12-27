"""The harness must not let one engine process take the machine down."""

import sys

import pytest

import devtool


def _engine(tmp_path, megabytes):
    """Stands in for the engine: maps `megabytes` and reports success."""
    script = tmp_path / "engine"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json\n"
        f"block = bytearray({megabytes} * 1024 * 1024)\n"
        "print(json.dumps({'mapped': len(block)}))\n"
    )
    script.chmod(0o755)
    return script


def test_an_engine_within_the_limit_runs(tmp_path, monkeypatch):
    monkeypatch.setattr(devtool, "_MEMORY_LIMIT_MB", 1024)
    assert devtool._run(_engine(tmp_path, 16), [])["mapped"] == 16 * 1024 * 1024


def test_an_engine_that_asks_for_too_much_fails_at_once(tmp_path, monkeypatch):
    # Zeroed pages that are never written cost nothing, so a harness without
    # the limit would pass this without using the memory either.
    monkeypatch.setattr(devtool, "_MEMORY_LIMIT_MB", 1024)
    with pytest.raises(devtool.DevtoolCrash):
        devtool._run(_engine(tmp_path, 8192), [])


def test_the_limit_can_be_lifted(tmp_path, monkeypatch):
    monkeypatch.setattr(devtool, "_MEMORY_LIMIT_MB", 0)
    assert devtool._run(_engine(tmp_path, 16), [])["mapped"] == 16 * 1024 * 1024
