"""Validate a stable release tag and render the matching changelog section."""

from pathlib import Path
import re
import sys
import tomllib

if len(sys.argv) != 2 or not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", sys.argv[1]):
    raise SystemExit("Expected a stable tag of the form vMAJOR.MINOR.PATCH")

root = Path(__file__).resolve().parent.parent
version = sys.argv[1][1:]
package = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]
if package["version"] != version:
    raise SystemExit(f"Tag {sys.argv[1]} does not match Cargo version {package['version']}")
lock = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))
if [entry["version"] for entry in lock["package"] if entry["name"] == package["name"]] != [version]:
    raise SystemExit("Cargo.lock does not match the release version")
text = (root / "CHANGELOG.md").read_text(encoding="utf-8")
matches = re.findall(r"^## \[" + re.escape(version) + r"\][^\n]*\n(.*?)(?=^## |\Z)", text, re.M | re.S)
if len(matches) != 1 or not matches[0].strip():
    raise SystemExit("Expected one populated changelog section for the release")
print(matches[0].strip())
