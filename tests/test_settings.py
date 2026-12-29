"""Tests for settings module."""

from buzzer_cut.settings import Settings


def test_default_settings():
    """Settings have sensible defaults."""
    s = Settings()
    assert s.buffer_before == 5.0
    assert s.buffer_after == 5.0
    assert s.clip_key == "C"


def test_settings_save_load(tmp_path):
    """Settings persist to JSON."""
    config = tmp_path / "config.json"
    s = Settings(config_path=config)
    s.buffer_before = 10.0
    s.save()

    s2 = Settings(config_path=config)
    s2.load()
    assert s2.buffer_before == 10.0


def test_settings_load_missing_file(tmp_path):
    """Loading from missing file uses defaults."""
    config = tmp_path / "missing.json"
    s = Settings(config_path=config)
    s.load()
    assert s.buffer_before == 5.0


def test_settings_loads_legacy_config_without_mixing(tmp_path):
    """Legacy settings are read when the new config is absent."""
    legacy = tmp_path / "legacy" / "config.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text(
        '{"buffer_before": 7.5, "buffer_after": 2.0, "clip_key": "K"}'
    )
    config = tmp_path / "buzzer-cut" / "config.json"
    s = Settings(config_path=config, legacy_path=legacy)
    s.load()
    assert s.buffer_before == 7.5
    assert s.buffer_after == 2.0
    assert s.clip_key == "K"
    assert not config.exists()
    assert legacy.exists()


def test_settings_new_config_wins_over_legacy(tmp_path):
    """Once the new BuzzerCut config exists, it is preferred over legacy."""
    legacy = tmp_path / "legacy" / "config.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text('{"buffer_before": 9.0}')
    config = tmp_path / "buzzer-cut" / "config.json"
    config.parent.mkdir(parents=True)
    config.write_text('{"buffer_before": 3.0}')
    s = Settings(config_path=config, legacy_path=legacy)
    s.load()
    assert s.buffer_before == 3.0


def test_default_legacy_path_under_isolated_home(tmp_path, monkeypatch):
    """Default Settings() resolves the real legacy path under an isolated HOME."""
    monkeypatch.setenv("HOME", str(tmp_path))
    legacy = tmp_path / ".config" / "jorja-clipper" / "config.json"
    legacy.parent.mkdir(parents=True)
    legacy.write_text('{"buffer_before": 8.0, "clip_key": "B"}')
    s = Settings()
    assert s.config_path == tmp_path / ".config" / "buzzer-cut" / "config.json"
    assert s.legacy_path == legacy
    s.load()
    assert s.buffer_before == 8.0
    assert s.clip_key == "B"
    assert not s.config_path.exists()
    assert legacy.exists()
