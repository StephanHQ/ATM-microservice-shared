"""Draws the two diagrams of the README from diagrams.html, because the GitHub app on phones doesn't show Mermaid.

    python3 docs/images/diagrams.py

Needs Playwright and Chrome. Writes idea_to_edge.png and microservices.png next to this file, twice as sharp as
shown, so the README shows them with width="520".
"""
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent

with sync_playwright() as playwright:
    browser = playwright.chromium.launch(channel="chrome", headless=True)
    page = browser.new_page(viewport={"width": 600, "height": 1200}, device_scale_factor=2)
    page.goto((HERE / "diagrams.html").as_uri())
    page.wait_for_function("window.drawn === true")
    for name in ("idea_to_edge", "microservices"):
        page.locator(f"#{name}").screenshot(path=str(HERE / f"{name}.png"))
        print(HERE / f"{name}.png")
    browser.close()
