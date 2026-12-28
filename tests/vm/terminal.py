"""Runs a command on a pseudo-terminal of its own, inside the VM. The argument is JSON: `argv`, and
`steps`, each a regex to wait for and what to do then, after a `pause` in seconds: `send` text, send a
`signal` to the command, or `close` the terminal. With `stall` the terminal takes no output from then on.
`term` is its type, a common one by default. Prints JSON: the exit `status`, or null for a closed terminal,
and the `output` without its styles."""

import json
import os
import re
import signal
import sys
import termios
import time

import pexpect

job = json.loads(sys.argv[1])
child = pexpect.spawn(
    job["argv"][0],
    job["argv"][1:],
    encoding="utf-8",
    timeout=120,
    dimensions=(50, 250),
    # The test driver's shell has none that can draw.
    env={**os.environ, "TERM": job.get("term", "xterm-256color")},
)
output = ""
status = None
try:
    for step in job["steps"]:
        child.expect(step["wait"])
        output += child.before + child.after
        time.sleep(step.get("pause", 0))
        if step.get("stall"):
            stalled = os.open(os.ptsname(child.child_fd), os.O_RDWR | os.O_NOCTTY)
            termios.tcflow(stalled, termios.TCOOFF)
            os.close(stalled)
        if "send" in step:
            child.send(step["send"])
        elif "signal" in step:
            child.kill(getattr(signal, step["signal"]))
        elif step.get("close"):
            child.close(force=False)
            break
    else:
        child.expect(pexpect.EOF)
        output += child.before
        child.close()
        status = child.exitstatus if child.signalstatus is None else -child.signalstatus
except (pexpect.TIMEOUT, pexpect.EOF) as error:
    output += f"{child.before}\n[{type(error).__name__} at {step}]"
output = re.sub(r"\x1b\[[0-9;]*m", "", output)
print(json.dumps({"status": status, "output": output}))
