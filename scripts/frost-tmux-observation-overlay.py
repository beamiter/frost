#!/usr/bin/env python3
"""Instrument the locked alternate-screen probe without changing its checks."""

import argparse
from pathlib import Path

REPLACEMENTS = [
    [
        "def relay(outer, argv, env, exercise):",
        "def relay(outer, argv, env, exercise, observation=None):"
    ],
    [
        "    reaped = False\n    deadline = time.monotonic() + 25",
        "    reaped = False\n    deadline = time.monotonic() + 25\n    reply_bytes = 0"
    ],
    [
        "                write_all(fd, reply)\n            exercise(fd, data)",
        "                write_all(fd, reply)\n                reply_bytes += len(reply)\n            exercise(fd, data)"
    ],
    [
        "    finally:\n        os.close(fd)\n        if not reaped:",
        "    finally:\n        if observation is not None:\n            observation.update(\n                duration_ms=round((time.monotonic() - deadline + 25) * 1000),\n                app_bytes=len(data), reply_bytes=reply_bytes,\n                child_reaped=reaped, switches=switches(data),\n                ready_marker=MARKER.encode() in data,\n                inner_done=b\"INNER-DONE\" in data,\n            )\n        os.close(fd)\n        if not reaped:"
    ],
    [
        "def mux(outer, program, root, env):",
        "def mux(outer, program, root, env, observations):"
    ],
    [
        "        for attach in range(2):\n            step = 0",
        "        for attach in range(2):\n            observation = dict(attach=attach, stage=0)\n            observations.append(observation)\n            step = 0"
    ],
    [
        "                    if current[-1] != \"1\" or MARKER not in view():",
        "                    observation[\"last_pane_alternate\"] = current[-1]\n                    if current[-1] != \"1\" or MARKER not in view():"
    ],
    [
        "                    step = 1\n                if attach and step == 1 and b\"INNER-DONE\" in data:\n                    if state().split()[-1] != \"0\" or \"INNER-PRIMARY\" not in view():",
        "                    step = observation[\"stage\"] = 1\n                if attach and step == 1 and b\"INNER-DONE\" in data:\n                    alternate = state().split()[-1]\n                    observation[\"last_pane_alternate\"] = alternate\n                    if alternate != \"0\" or \"INNER-PRIMARY\" not in view():"
    ],
    [
        "                    step = 2\n\n            modes = relay(outer, [*ctl, \"attach-session\", \"-t\", \"family\"], env, drive)",
        "                    step = observation[\"stage\"] = 2\n\n            modes = relay(outer, [*ctl, \"attach-session\", \"-t\", \"family\"], env, drive, observation)"
    ],
    [
        "                        mux(outer, program, root, env)",
        "                        mux(outer, program, root, env, entry.setdefault(\"tmux_observation\", []))"
    ]
]

def transform(text):
    for before, after in REPLACEMENTS:
        if text.count(before) != 1:
            raise ValueError(f"unexpected locked probe structure: {before!r}")
        text = text.replace(before, after, 1)
    compile(text, "in_window.py", "exec")
    return text

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    result = transform(args.source.read_text(encoding="utf-8"))
    with args.output.open("x", encoding="utf-8") as output:
        output.write(result)

if __name__ == "__main__":
    main()
