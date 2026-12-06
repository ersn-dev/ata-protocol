"""Stage the original service into a session root and one port into its target workspace.

    python3 tools/http-drafts/stage.py original <root>
    python3 tools/http-drafts/stage.py port <k|p1|p2|p3|p4|p5|p6> <out>

The original goes to `<root>/drafts/app.py` (the manifest's `x-original-files`); a port goes to
`<out>/drafts-port/app.py` next to `k.py`, which the faulty ports import.
"""

import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PORTS = ("k", "p1", "p2", "p3", "p4", "p5", "p6")


def stage_original(root):
    os.makedirs(os.path.join(root, "drafts"), exist_ok=True)
    shutil.copyfile(os.path.join(HERE, "original", "drafts_app.py"), os.path.join(root, "drafts", "app.py"))


def stage_port(port, out):
    if port not in PORTS:
        raise ValueError(f"unknown port {port!r}; expected one of {', '.join(PORTS)}")
    directory = os.path.join(out, "drafts-port")
    os.makedirs(directory, exist_ok=True)
    shutil.copyfile(os.path.join(HERE, "ports", f"{port}.py"), os.path.join(directory, "app.py"))
    shutil.copyfile(os.path.join(HERE, "ports", "k.py"), os.path.join(directory, "k.py"))


def main(argv):
    if len(argv) == 2 and argv[0] == "original":
        stage_original(argv[1])
    elif len(argv) == 3 and argv[0] == "port":
        stage_port(argv[1], argv[2])
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
