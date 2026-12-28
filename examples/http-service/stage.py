"""Stage the original service into a session root and one target into its target workspace.

    python3 examples/http-service/stage.py original <root>
    python3 examples/http-service/stage.py target <k|p1|p2|p3|p4|p5|p6> <out>

The original goes to `<root>/drafts/app.py` (the manifest's `original_files`); a target goes to
`<out>/drafts-target/app.py` next to `k.py`, which the faulty targets import.
"""

import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TARGETS = ("k", "p1", "p2", "p3", "p4", "p5", "p6")


def stage_original(root):
    os.makedirs(os.path.join(root, "drafts"), exist_ok=True)
    shutil.copyfile(os.path.join(HERE, "original", "drafts_app.py"), os.path.join(root, "drafts", "app.py"))


def stage_target(target, out):
    if target not in TARGETS:
        raise ValueError(f"unknown target {target!r}; expected one of {', '.join(TARGETS)}")
    directory = os.path.join(out, "drafts-target")
    os.makedirs(directory, exist_ok=True)
    shutil.copyfile(os.path.join(HERE, "targets", f"{target}.py"), os.path.join(directory, "app.py"))
    shutil.copyfile(os.path.join(HERE, "targets", "k.py"), os.path.join(directory, "k.py"))


def main(argv):
    if len(argv) == 2 and argv[0] == "original":
        stage_original(argv[1])
    elif len(argv) == 3 and argv[0] == "target":
        stage_target(argv[1], argv[2])
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
