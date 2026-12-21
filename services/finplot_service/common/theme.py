# services/panel_ui_service/common/theme.py
"""Theme color definitions for Panel Material Design."""
from __future__ import annotations


def panel_theme_colors() -> dict:
    """
    Theme colors for Panel Material Design dark theme.
    Returns a dictionary of color values matching the Panel dark theme.
    """
    return {
        "bg": "#0E1117",
        "text": "#D9D9D9",
        "grid": "#2A2A2A",
        "up": "#2AAE67",
        "down": "#D64B4B",
        "accent": "#26A69A",
    }


# Compatibility alias for any code still referencing the old name
def streamlit_theme_colors(st_module=None) -> dict:
    """Compatibility alias - returns Panel theme colors."""
    return panel_theme_colors()