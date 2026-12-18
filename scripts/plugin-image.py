"""Extend the app icon's background to fit Jellyfin's 16:9 plugin cards."""
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

svg = "http://www.w3.org/2000/svg"
ET.register_namespace("", svg)
source = Path(__file__).resolve().parents[1] / "macos" / "AppIcon.svg"
tree = ET.parse(source, parser=ET.XMLParser(target=ET.TreeBuilder(insert_comments=True)))
root = tree.getroot()
root.attrib.update(width="1600", height="900", viewBox="-288 62 1600 900")
tile = root.find(f"{{{svg}}}rect[@fill='url(#tile)']")
tile.attrib.update(x="-288", y="62", width="1600", height="900", rx="0")
tree.write(sys.argv[1], encoding="utf-8")
