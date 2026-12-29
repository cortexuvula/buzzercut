"""Tests for GUI components."""

import os
import sys
from unittest.mock import MagicMock, call, patch

import pytest

from buzzer_cut.gui.clip_list import ClipListModel

# Skip widget-creating tests on headless Linux CI (xvfb can crash with
# certain Qt widgets like QKeySequenceEdit).
_needs_display = pytest.mark.skipif(
    sys.platform == "linux" and not os.environ.get("DISPLAY"),
    reason="No display available (headless Linux CI)",
)


def test_clip_list_model_empty():
    """Model starts empty."""
    model = ClipListModel()
    assert model.rowCount() == 0


def test_clip_list_model_add_clip():
    """Adding a clip increases row count."""
    model = ClipListModel()
    model.add_clip("/tmp/test.mp4", 25.0, 35.0)
    assert model.rowCount() == 1


def test_clip_list_model_clip_data():
    """Model returns correct data for a clip."""
    model = ClipListModel()
    model.add_clip("/tmp/test.mp4", 25.0, 35.0)
    index = model.index(0, 0)
    assert "test" in model.data(index)


def test_clip_list_model_clip_at():
    """clip_at returns the correct ClipEntry."""
    model = ClipListModel()
    model.add_clip("/tmp/test.mp4", 25.0, 35.0)
    entry = model.clip_at(0)
    assert entry is not None
    assert entry.path == "/tmp/test.mp4"
    assert entry.start_time == 25.0
    assert model.clip_at(99) is None


@_needs_display
def test_settings_dialog_reads_settings(qtbot):
    """SettingsDialog populates fields from the passed Settings."""
    from buzzer_cut.gui.settings_dialog import SettingsDialog
    from buzzer_cut.settings import Settings

    settings = Settings(config_path=None)
    settings.buffer_before = 12.0
    settings.buffer_after = 3.0
    settings.clip_key = "X"
    dialog = SettingsDialog(settings)
    qtbot.addWidget(dialog)
    assert dialog._spin_before.value() == 12.0
    assert dialog._spin_after.value() == 3.0
    assert dialog._key_clip.keySequence().toString() == "X"


@_needs_display
def test_video_widget_init(qtbot):
    """VideoWidget stores player reference."""
    from PySide6.QtWidgets import QWidget

    from buzzer_cut.gui.video_widget import VideoWidget

    player = MagicMock()
    parent = QWidget()
    qtbot.addWidget(parent)
    widget = VideoWidget(player, parent=parent)
    assert widget._player is player
    assert widget._mpv_initialized is False


@_needs_display
def test_main_window_initial_screen_shows_name_and_tagline(
    qtbot, tmp_path, monkeypatch
):
    """Main window starts with the product name, tagline, and title."""
    from PySide6.QtWidgets import QLabel

    from buzzer_cut.clipper import Clipper
    from buzzer_cut.gui.main_window import MainWindow
    from buzzer_cut.settings import Settings

    player = MagicMock()
    window = MainWindow(
        player, Clipper(), Settings(config_path=tmp_path / "config.json")
    )
    qtbot.addWidget(window)
    labels = [label.text() for label in window.findChildren(QLabel)]
    assert any(
        "BuzzerCut" in text and "Watch the game. Keep the moments." in text
        for text in labels
    )
    assert window.windowTitle() == "BuzzerCut"

    video = tmp_path / "game.mp4"
    video.write_bytes(b"")
    monkeypatch.setattr(
        "buzzer_cut.gui.main_window.QFileDialog.getOpenFileName",
        lambda *_args, **_kwargs: (str(video), "Video Files (*.mp4)"),
    )
    window._open_file()
    assert window.windowTitle() == "BuzzerCut — game.mp4"


@_needs_display
def test_video_widget_initialize_gl_creates_mpv_for_player_load(qtbot, tmp_path):
    """Tests that initializeGL wires mpv into the real Player for load after init."""
    from PySide6.QtWidgets import QWidget

    from buzzer_cut.gui import video_widget as video_widget_module
    from buzzer_cut.gui.video_widget import VideoWidget
    from buzzer_cut.player import Player

    mpv_instance = MagicMock()
    mpv_instance.property_observer.side_effect = lambda _name: (lambda fn: fn)
    render_ctx_instance = MagicMock()
    player = Player()
    parent = QWidget()
    qtbot.addWidget(parent)
    widget = VideoWidget(player, parent=parent)
    widget.winId = lambda: 4242

    with patch.object(
        video_widget_module.mpv, "MPV", return_value=mpv_instance
    ) as mpv_cls, patch.object(
        video_widget_module.mpv,
        "MpvRenderContext",
        create=True,
        return_value=render_ctx_instance,
    ) as ctx_cls:
        widget.initializeGL()

    mpv_cls.assert_called_once_with(
        input_default_bindings=False,
        input_vo_keyboard=False,
        osc=False,
        vo="libmpv",
        wid=4242,
    )
    ctx_cls.assert_called_once()
    ctx_args, ctx_kwargs = ctx_cls.call_args
    assert ctx_args[0] is mpv_instance
    assert ctx_args[1] == "opengl"
    assert callable(ctx_kwargs["opengl_init_params"]["get_proc_address"])
    assert render_ctx_instance.update_cb == widget._on_mpv_update
    assert mpv_instance.property_observer.call_args_list == [
        call("duration"),
        call("time-pos"),
    ]
    assert player._mpv is mpv_instance
    assert player._render_ctx is render_ctx_instance
    assert widget._render_ctx is render_ctx_instance

    video = tmp_path / "game.mp4"
    video.write_bytes(b"")
    player.load(video)
    mpv_instance.play.assert_called_once_with(str(video))
    assert mpv_instance.pause == "yes"
    assert player.paused is True
