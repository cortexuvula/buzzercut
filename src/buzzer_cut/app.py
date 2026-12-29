"""Main application entry point."""

import sys
from pathlib import Path

from PySide6.QtWidgets import QApplication

from buzzer_cut.clipper import Clipper
from buzzer_cut.gui.main_window import MainWindow
from buzzer_cut.player import Player
from buzzer_cut.settings import Settings


def main():
    """Launch BuzzerCut."""
    app = QApplication(sys.argv)
    app.setApplicationName("BuzzerCut")

    settings = Settings()
    settings.load()

    player = Player()
    clipper = Clipper(
        buffer_before=settings.buffer_before,
        buffer_after=settings.buffer_after,
    )
    window = MainWindow(player, clipper, settings)
    window.show()

    # If a video file was passed as argument, load it
    if len(sys.argv) > 1:
        video_path = Path(sys.argv[1])
        if video_path.exists():
            player.load(video_path)
            window._current_video = video_path
            window._status.setText(f"Loaded: {video_path.name}")
            window.setWindowTitle(f"BuzzerCut — {video_path.name}")

    sys.exit(app.exec())


if __name__ == "__main__":
    main()
