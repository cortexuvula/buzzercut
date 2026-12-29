"""Tests for the player wrapper."""

from unittest.mock import MagicMock

from buzzer_cut.player import Player


def test_player_initial_state():
    """Player starts with no file loaded."""
    p = Player.__new__(Player)
    p._mpv = MagicMock()
    p._duration = 0.0
    p._current_pos = 0.0
    p._paused = True
    assert p.duration == 0.0
    assert p.current_pos == 0.0
    assert p.paused is True


def test_player_toggle_pause():
    """toggle_pause flips the paused state."""
    p = Player.__new__(Player)
    p._mpv = MagicMock()
    p._paused = True
    p.toggle_pause()
    assert p._paused is False
    assert p._mpv.pause == "no"
    p.toggle_pause()
    assert p._paused is True
    assert p._mpv.pause == "yes"


def test_player_seek():
    """Seek calls mpv.command with the correct offset."""
    p = Player.__new__(Player)
    p._mpv = MagicMock()
    p.seek(10.0)
    p._mpv.command.assert_called_with("seek", 10.0, "relative")


def test_player_noop_when_mpv_none():
    """toggle_pause and seek are safe when mpv is not created."""
    p = Player()
    p._mpv = None
    p.toggle_pause()  # should not raise
    p.seek(5.0)  # should not raise


def test_player_init_with_wid():
    """init_with_wid stores the wid for lazy mpv creation."""
    p = Player()
    p.init_with_wid(42)
    assert p._wid == 42
    assert p._mpv is None


def test_player_load_before_init_is_noop(tmp_path):
    """load() before mpv init is a safe no-op."""
    p = Player()
    path = tmp_path / "game.mp4"
    path.write_bytes(b"")
    p.load(path)
    assert p._mpv is None
    assert p._paused is True


def test_player_load_after_init_plays_and_pauses(tmp_path):
    """load() after mpv init starts playback paused."""
    p = Player()
    p._mpv = MagicMock()
    p._paused = False
    path = tmp_path / "game.mp4"
    path.write_bytes(b"")
    p.load(path)
    p._mpv.play.assert_called_once_with(str(path))
    assert p._mpv.pause == "yes"
    assert p._paused is True
