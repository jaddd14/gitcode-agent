"""Reject Linux artifacts that require a newer glibc than the documented floor."""

import os
import re
import subprocess
import sys

BASELINE = (2, 34)

if len(sys.argv) != 2:
    raise SystemExit("usage: check-linux-abi.py PATH_TO_GITCODE")

output = subprocess.check_output(
    ["readelf", "--wide", "--version-info", "--", sys.argv[1]],
    env={**os.environ, "LC_ALL": "C"},
    text=True,
)
requirements = set(re.findall(r"Name:\s+GLIBC_(\S+)", output))
if not requirements:
    raise SystemExit("Missing glibc version requirements in the Linux executable")
for value in sorted(requirements):
    if not re.fullmatch(r"\d+\.\d+(?:\.\d+)?", value):
        raise SystemExit(f"Unexpected glibc ABI requirement: GLIBC_{value}")

required = max(tuple(map(int, value.split("."))) for value in requirements)
version = ".".join(map(str, required))
if required > BASELINE:
    limit = ".".join(map(str, BASELINE))
    raise SystemExit(f"Requires glibc {version}, above the supported baseline {limit}")
print(f"Maximum glibc requirement: {version}")
