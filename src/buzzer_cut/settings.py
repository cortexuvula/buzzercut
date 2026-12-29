"""Application settings with JSON persistence."""

import json
from pathlib import Path
from typing import Optional

APP_CONFIG_DIR = "buzzer-cut"
LEGACY_CONFIG_DIR = "jorja-clipper"


class Settings:
    """Manages application configuration."""

    def __init__(
        self,
        config_path: Optional[Path] = None,
        legacy_path: Optional[Path] = None,
    ):
        if config_path is None:
            default = Path.home() / ".config" / APP_CONFIG_DIR / "config.json"
            if legacy_path is None:
                legacy_path = (
                    Path.home() / ".config" / LEGACY_CONFIG_DIR / "config.json"
                )
        else:
            default = config_path
        self.config_path = default
        # Read-only fallback for settings saved under the legacy app-managed path.
        # The legacy file is never modified or copied here; the next save
        # writes to the new BuzzerCut path.
        self.legacy_path = legacy_path
        self.buffer_before: float = 5.0
        self.buffer_after: float = 5.0
        self.clip_key: str = "C"
        self.output_dir: str = ""  # empty = clips/ next to video

    def save(self) -> None:
        """Save settings to JSON file."""
        self.config_path.parent.mkdir(parents=True, exist_ok=True)
        data = {
            "buffer_before": self.buffer_before,
            "buffer_after": self.buffer_after,
            "clip_key": self.clip_key,
            "output_dir": self.output_dir,
        }
        self.config_path.write_text(json.dumps(data, indent=2))

    def load(self) -> None:
        """Load settings from JSON file, using defaults for missing keys."""
        source = self.config_path
        if not source.exists():
            if self.legacy_path is not None and self.legacy_path.exists():
                source = self.legacy_path
            else:
                return
        try:
            data = json.loads(source.read_text())
            self.buffer_before = data.get("buffer_before", self.buffer_before)
            self.buffer_after = data.get("buffer_after", self.buffer_after)
            self.clip_key = data.get("clip_key", self.clip_key)
            self.output_dir = data.get("output_dir", self.output_dir)
        except (json.JSONDecodeError, KeyError):
            pass  # Use defaults on corrupt file
